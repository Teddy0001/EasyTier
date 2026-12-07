use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

use async_trait::async_trait;

use super::super::{HolePunchTunnelSink, port_mapping::UdpPortMappingLease};

use crate::{
    config::P2pPolicyFlags,
    connectivity::{
        protocol::ClientProtocolUpgrader,
        transport::{ConnectedTransport, ConnectedUdpSession},
    },
    foundation::task::ExternalTaskSignal,
    peers::PeerConnectionOrigin,
    socket::{
        ListenerConnectionCounter, SocketContext,
        udp::{
            UdpBindOptions, UdpHolePunchObserverRegistry, UdpSession, VirtualUdpSocket,
            VirtualUdpSocketFactory,
        },
    },
    tunnel::Tunnel,
};

#[async_trait]
pub trait UdpPunchAcceptor: Send {
    async fn accept(&mut self) -> anyhow::Result<UdpPunchSocket>;
}

/// The session layer of a punch listener, exposed so the connector can *connect*
/// from the same socket a peer punches.
///
/// Upstream P2WLAN's `UdpTransport` binds one socket per attempt and runs one
/// inbound reader on it; that reader serves both `accept()` and the caller's
/// `connect()` (ported `run_inbound_socket` + `send_probe_...`). Here the
/// listener's [`UdpSessionLayer`] is that single reader. Connecting *through it*
/// — instead of a fresh layer on an array socket — is what makes the handshake
/// land on the mapping a strict-filter NAT actually admits: the listener's
/// mapping points at the peer (created by the warm), so only a handshake sent
/// from the listener socket is accepted back.
#[async_trait]
pub trait UdpPunchConnectorLayer: Send + Sync {
    async fn connect(&self, remote: SocketAddr) -> anyhow::Result<UdpPunchSocket>;

    /// Fan out concurrent connects over a peer port window on the listener's
    /// own socket and return the first success.
    ///
    /// Under strict address+port-dependent filtering the peer's advertised port
    /// is a prediction its own measurement may have drifted past, so a single
    /// target cannot form the reciprocal mapping. A serial sweep is unusable
    /// (each attempt costs up to the 3s session timeout); this runs them
    /// concurrently. Default falls back to a serial sweep for connector
    /// implementations that only support one target.
    async fn connect_window(
        &self,
        targets: Vec<SocketAddr>,
    ) -> Option<anyhow::Result<UdpPunchSocket>> {
        for target in targets {
            if let Ok(socket) = self.connect(target).await {
                return Some(Ok(socket));
            }
        }
        None
    }

    /// Like [`Self::connect_window`] with an explicit per-attempt timeout, so a
    /// caller retrying across window shapes converges quickly.
    async fn connect_window_with_timeout(
        &self,
        targets: Vec<SocketAddr>,
        _timeout: std::time::Duration,
    ) -> Option<anyhow::Result<UdpPunchSocket>> {
        self.connect_window(targets).await
    }
}
pub struct UdpPunchSocket {
    session: UdpSession,
    requested_remote_addr: SocketAddr,
    lifetime_guard: Box<dyn Send + Sync>,
}

impl UdpPunchSocket {
    pub fn new<G>(session: UdpSession, requested_remote_addr: SocketAddr, lifetime_guard: G) -> Self
    where
        G: Send + Sync + 'static,
    {
        Self {
            session,
            requested_remote_addr,
            lifetime_guard: Box::new(lifetime_guard),
        }
    }

    pub(crate) fn into_connected(self) -> (ConnectedUdpSession, url::Url) {
        (
            ConnectedUdpSession::new(self.session, self.lifetime_guard),
            udp_url(self.requested_remote_addr),
        )
    }
}

impl std::fmt::Debug for UdpPunchSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UdpPunchSocket")
            .field("session", &self.session)
            .field("requested_remote_addr", &self.requested_remote_addr)
            .finish_non_exhaustive()
    }
}

fn udp_url(addr: SocketAddr) -> url::Url {
    let mut url = url::Url::parse("udp://0.0.0.0").expect("static UDP URL should be valid");
    url.set_ip_host(addr.ip())
        .expect("socket IP should be a valid URL host");
    url.set_port(Some(addr.port()))
        .expect("UDP URL should accept a port");
    url
}

pub struct UdpPunchListener<S> {
    pub socket: Arc<S>,
    pub hole_punch_observers: UdpHolePunchObserverRegistry,
    pub mapped_addr: SocketAddr,
    pub conn_counter: Arc<dyn ListenerConnectionCounter>,
    pub acceptor: Box<dyn UdpPunchAcceptor>,
    /// The listener's session layer as a connector, so the sweep can complete a
    /// handshake from the same socket a peer punches (strict-filter alignment).
    pub connector: Arc<dyn UdpPunchConnectorLayer>,
    pub(crate) port_mapping_lease: Option<Box<dyn UdpPortMappingLease>>,
}

pub struct UdpResolvedPublicAddr {
    pub mapped_addr: SocketAddr,
    pub(crate) port_mapping_lease: Option<Box<dyn UdpPortMappingLease>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectPunchListener {
    pub force_new: bool,
    pub prefer_port_mapping: bool,
    pub transaction_id: Option<u32>,
    /// The requester's own observed public endpoint. When set, the responder
    /// sends one datagram from the selected listener to it before answering,
    /// which binds the listener's NAT mapping to the requester. Required for
    /// punch success under strict address+port-dependent filtering.
    pub requester_mapped_addr: Option<SocketAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectPunchListenerResponse {
    pub listener_mapped_addr: SocketAddr,
    pub transaction_id: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPunchPacketCone {
    pub listener_mapped_addr: SocketAddr,
    pub dest_addr: SocketAddr,
    pub transaction_id: u32,
    pub packet_count_per_batch: u32,
    pub packet_batch_count: u32,
    pub packet_interval_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPunchPacketHardSym {
    pub listener_mapped_addr: SocketAddr,
    pub public_ips: Vec<Ipv4Addr>,
    pub transaction_id: u32,
    pub port_index: u32,
    pub round: u32,
    /// Rendezvous lead: both endpoints wait this long before scanning so their
    /// send windows overlap. 0 means start immediately (legacy behavior).
    pub start_delay_ms: u32,
    /// Optional ranked prediction window (P2WLAN port model). Non-empty means
    /// the responder scans this exact window (the `Predictable` / fixed-step
    /// strategy) instead of the blind full-pool sweep.
    pub predicted_ports: Vec<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPunchPacketHardSymResponse {
    pub next_port_index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPunchPacketEasySym {
    pub listener_mapped_addr: SocketAddr,
    pub public_ips: Vec<Ipv4Addr>,
    pub transaction_id: u32,
    pub base_port_num: u32,
    pub max_port_num: u32,
    pub is_incremental: bool,
    /// Model-predicted candidate ports (ranked). Empty = legacy base+window.
    pub predicted_ports: Vec<u16>,
    /// A6: the requester's observed allocation stride. `None` = legacy peer
    /// that did not advertise one; the learner then derives it from bases.
    pub advertised_step: Option<i16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPunchPacketBothEasySym {
    pub udp_socket_count: u32,
    pub public_ip: Ipv4Addr,
    pub transaction_id: u32,
    pub dst_port_num: u32,
    pub wait_time_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPunchPacketBothEasySymResponse {
    pub is_busy: bool,
    pub base_mapped_addr: Option<SocketAddr>,
}

/// Hard↔Hard coordination exchange: an opaque, versioned token plus an optional
/// server-clock rendezvous deadline.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExchangeHardHardPlan {
    pub token: String,
    pub epoch_ms: Option<u64>,
}

/// The peer's reciprocal coordination token (empty when it declines).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExchangeHardHardPlanResponse {
    pub token: String,
    /// Echo of the requester's server-clock rendezvous deadline, so the
    /// initiator can verify it is within tolerance (ported
    /// `response_deadline_matches`). Absent on legacy peers.
    pub epoch_ms: Option<u64>,
    /// B2: the responder's own offered candidates (Host + server-reflexive),
    /// ordered by pair priority. The initiator records these as the session's
    /// `remote_prediction` so cleanup can account for the peer targets a
    /// retiring sweep actually covered (ported P2WLAN `agreement.rs`
    /// `remote_prediction`). Empty on legacy peers.
    pub candidates: Vec<std::net::SocketAddr>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum UdpHolePunchSignalError {
    #[error("invalid service key")]
    InvalidServiceKey,
    #[error("timeout")]
    Timeout,
    #[error("remote rejected: {0}")]
    RemoteRejected(String),
    #[error("transport: {0}")]
    Transport(String),
}

pub fn should_blacklist_signal_error(error: &UdpHolePunchSignalError) -> bool {
    matches!(error, UdpHolePunchSignalError::InvalidServiceKey)
}

#[async_trait]
pub trait UdpHolePunchSignaling: Send + Sync {
    /// Ensure this endpoint has created and published its own punch listener,
    /// then return that listener's advertised endpoint.
    ///
    /// The hard-hard crossing needs the peer to warm toward *our* listener, so
    /// it must exist before we ask the peer where it listens. The listener is
    /// otherwise only created when the peer calls us, so one side could ask
    /// first and advertise a throwaway STUN port, leaving the peer's warm pinned
    /// to a mapping we never punch from (intermittent strict timeouts).
    ///
    /// Default `None` keeps signaling transports without a local server working
    /// unchanged.
    async fn ensure_local_punch_listener(&self) -> Option<SocketAddr> {
        None
    }

    async fn select_punch_listener(
        &self,
        dst_peer_id: crate::config::PeerId,
        request: SelectPunchListener,
    ) -> Result<SelectPunchListenerResponse, UdpHolePunchSignalError>;

    async fn send_punch_packet_cone(
        &self,
        dst_peer_id: crate::config::PeerId,
        request: SendPunchPacketCone,
    ) -> Result<(), UdpHolePunchSignalError>;

    async fn send_punch_packet_hard_sym(
        &self,
        dst_peer_id: crate::config::PeerId,
        request: SendPunchPacketHardSym,
    ) -> Result<SendPunchPacketHardSymResponse, UdpHolePunchSignalError>;

    async fn send_punch_packet_easy_sym(
        &self,
        dst_peer_id: crate::config::PeerId,
        request: SendPunchPacketEasySym,
    ) -> Result<(), UdpHolePunchSignalError>;

    async fn send_punch_packet_both_easy_sym(
        &self,
        dst_peer_id: crate::config::PeerId,
        request: SendPunchPacketBothEasySym,
    ) -> Result<SendPunchPacketBothEasySymResponse, UdpHolePunchSignalError>;

    async fn exchange_hard_hard_plan(
        &self,
        dst_peer_id: crate::config::PeerId,
        request: ExchangeHardHardPlan,
    ) -> Result<ExchangeHardHardPlanResponse, UdpHolePunchSignalError>;
}

#[async_trait]
pub trait UdpHolePunchInbound: Send + Sync {
    async fn select_punch_listener(
        &self,
        request: SelectPunchListener,
    ) -> Result<SelectPunchListenerResponse, UdpHolePunchSignalError>;

    async fn send_punch_packet_cone(
        &self,
        request: SendPunchPacketCone,
    ) -> Result<(), UdpHolePunchSignalError>;

    async fn send_punch_packet_hard_sym(
        &self,
        request: SendPunchPacketHardSym,
    ) -> Result<SendPunchPacketHardSymResponse, UdpHolePunchSignalError>;

    async fn send_punch_packet_easy_sym(
        &self,
        request: SendPunchPacketEasySym,
    ) -> Result<(), UdpHolePunchSignalError>;

    async fn send_punch_packet_both_easy_sym(
        &self,
        request: SendPunchPacketBothEasySym,
    ) -> Result<SendPunchPacketBothEasySymResponse, UdpHolePunchSignalError>;

    async fn exchange_hard_hard_plan(
        &self,
        request: ExchangeHardHardPlan,
    ) -> Result<ExchangeHardHardPlanResponse, UdpHolePunchSignalError>;
}

#[async_trait]
pub trait UdpHolePunchTransportSink: Send + Sync {
    async fn add_client_transport(
        &self,
        connected: ConnectedUdpSession,
        requested_url: url::Url,
    ) -> anyhow::Result<()>;

    async fn add_server_transport(
        &self,
        connected: ConnectedUdpSession,
        requested_url: url::Url,
    ) -> anyhow::Result<()>;
}

pub struct ProtocolUdpHolePunchTransportSink<TcpSocket, T> {
    protocol: Arc<dyn ClientProtocolUpgrader<TcpSocket>>,
    tunnel_sink: Arc<T>,
}

impl<TcpSocket: 'static, T> ProtocolUdpHolePunchTransportSink<TcpSocket, T> {
    pub fn new(protocol: Arc<dyn ClientProtocolUpgrader<TcpSocket>>, tunnel_sink: Arc<T>) -> Self {
        Self {
            protocol,
            tunnel_sink,
        }
    }

    async fn upgrade(
        &self,
        connected: ConnectedUdpSession,
        requested_url: url::Url,
    ) -> anyhow::Result<Box<dyn Tunnel>> {
        self.protocol
            .upgrade_client(ConnectedTransport::Udp(connected), requested_url)
            .await
    }
}

#[async_trait]
impl<TcpSocket, T> UdpHolePunchTransportSink for ProtocolUdpHolePunchTransportSink<TcpSocket, T>
where
    TcpSocket: 'static,
    T: HolePunchTunnelSink,
{
    async fn add_client_transport(
        &self,
        connected: ConnectedUdpSession,
        requested_url: url::Url,
    ) -> anyhow::Result<()> {
        let tunnel = self.upgrade(connected, requested_url).await?;
        self.tunnel_sink
            .add_client_tunnel(tunnel, PeerConnectionOrigin::UdpHolePunch)
            .await
    }

    async fn add_server_transport(
        &self,
        connected: ConnectedUdpSession,
        requested_url: url::Url,
    ) -> anyhow::Result<()> {
        let tunnel = self.upgrade(connected, requested_url).await?;
        // A UDP punch listener accepts a session that the *peer* initiated with
        // `connect()`, so this side must send the first handshake packet. It
        // cannot wait: the peer is also an acceptor on its own listener and has
        // no reason to send one, which deadlocks both sides in
        // "waiting for handshake request". Run the client handshake here and
        // only the *origin* is recorded as a server-side admission.
        self.tunnel_sink
            .add_client_tunnel(tunnel, PeerConnectionOrigin::UdpHolePunch)
            .await
    }
}

#[async_trait]
pub trait UdpHolePunchPeerSource: Send + Sync {
    fn local_peer_id(&self) -> crate::config::PeerId;
    fn p2p_policy_flags(&self) -> P2pPolicyFlags;

    async fn candidates(&self) -> Vec<super::UdpPunchCandidate>;

    fn p2p_demand_notify(&self) -> Arc<ExternalTaskSignal>;

    fn is_local_virtual_ip(&self, ip: &IpAddr) -> bool;

    async fn is_easytier_managed_ipv6(&self, ip: &Ipv6Addr) -> bool;
}

#[async_trait]
pub trait UdpHolePunchRuntime: Send + Sync + 'static {
    type Socket: VirtualUdpSocket + 'static;

    fn socket_context(&self) -> SocketContext {
        SocketContext::default()
    }

    async fn bind_udp(&self, options: UdpBindOptions) -> anyhow::Result<Arc<Self::Socket>>;

    async fn bind_direct_connect_udp(&self) -> anyhow::Result<Arc<Self::Socket>> {
        UdpHolePunchRuntime::bind_udp(
            self,
            UdpBindOptions::direct_connect().with_context(
                self.socket_context()
                    .with_ip_version(crate::socket::IpVersion::V4),
            ),
        )
        .await
    }

    async fn resolve_udp_public_addr(
        &self,
        socket: Arc<Self::Socket>,
    ) -> anyhow::Result<UdpResolvedPublicAddr>;

    async fn create_listener(
        &self,
        prefer_port_mapping: bool,
    ) -> anyhow::Result<UdpPunchListener<Self::Socket>>;

    async fn create_port_bound_listener(
        &self,
        port: u16,
    ) -> anyhow::Result<UdpPunchListener<Self::Socket>>;

    async fn connect_with_socket(
        &self,
        socket: Arc<Self::Socket>,
        remote: SocketAddr,
    ) -> anyhow::Result<UdpPunchSocket>;

    /// Remember the endpoint of the local punch listener peers will target,
    /// together with its socket.
    ///
    /// The connector must warm *this* listener, not one it creates itself: the
    /// RPC server hands this endpoint to peers via `select_punch_listener`, so
    /// it is the only mapping a peer will punch. Warming anything else leaves
    /// the real listener pinned to the STUN server and strict
    /// address+port-dependent filtering drops every probe.
    ///
    /// The address and the socket are published *together* on purpose: two
    /// concurrent `select_punch_listener` calls would otherwise interleave a
    /// stale address with a newer socket, and the warm would hit a listener the
    /// peer was never told about (observed as a strict-filtering timeout with
    /// the advertised port owned by a different socket).
    async fn set_primary_punch_listener(&self, _addr: SocketAddr, _socket: Arc<Self::Socket>) {}

    /// The endpoint recorded by [`Self::set_primary_punch_listener`], if any.
    fn primary_punch_listener(&self) -> Option<SocketAddr> {
        None
    }

    /// The socket of the listener at [`Self::primary_punch_listener`], if any.
    ///
    /// Needed so the sweep can send *from* the mapping a peer is targeting.
    /// Default `None` keeps runtimes that do not track a primary listener
    /// working unchanged.
    async fn primary_punch_listener_socket(&self) -> Option<Arc<Self::Socket>> {
        None
    }

    /// The published listener endpoint and socket as one consistent pair.
    ///
    /// The connector uses the address to tell the peer where to warm and the
    /// socket to warm from. Reading the two separately lets a republish (a
    /// concurrent `select_punch_listener`) interleave them, so the peer warms
    /// toward one mapping while we punch from another and no reciprocal pair
    /// forms. Default derives the pair from the two accessors for runtimes that
    /// override only those.
    async fn primary_punch_listener_pair(&self) -> Option<(SocketAddr, Arc<Self::Socket>)> {
        let addr = self.primary_punch_listener()?;
        let socket = self.primary_punch_listener_socket().await?;
        Some((addr, socket))
    }

    /// Connect a session from the primary punch listener's own session layer.
    ///
    /// Under strict address+port-dependent filtering the listener's mapping
    /// points at the peer (created by the warm), so only a handshake *sent from
    /// the listener socket* is admitted back. The array sockets carry no session
    /// layer and their handshakes are dropped; connecting through the listener's
    /// layer (which already owns that socket's inbound reader, ported from
    /// P2WLAN `run_inbound_socket`) is what lets the reciprocal pair complete.
    ///
    /// Default `None` keeps runtimes without a published listener working via the
    /// caller's own socket path.
    async fn connect_via_primary_listener(
        &self,
        _remote: SocketAddr,
    ) -> Option<anyhow::Result<UdpPunchSocket>> {
        None
    }

    /// Fan out connects over a peer port window from the primary punch
    /// listener's session layer, returning the first success.
    ///
    /// The peer's advertised port is a prediction its own measurement may have
    /// drifted past (shared per-host allocator + post-measurement noise), so a
    /// single target cannot form the reciprocal mapping strict address+port
    /// filtering requires; a serial sweep costs the 3s session timeout per
    /// target. Default falls back to a serial sweep over
    /// [`Self::connect_via_primary_listener`].
    async fn connect_window_via_primary_listener(
        &self,
        targets: &[SocketAddr],
    ) -> Option<anyhow::Result<UdpPunchSocket>> {
        for target in targets {
            if let Some(Ok(socket)) = self.connect_via_primary_listener(*target).await {
                return Some(Ok(socket));
            }
        }
        None
    }

    /// Like [`Self::connect_window_via_primary_listener`] with an explicit
    /// per-attempt timeout, so a caller retrying across window shapes converges
    /// quickly.
    async fn connect_window_via_primary_listener_with_timeout(
        &self,
        targets: &[SocketAddr],
        _timeout: std::time::Duration,
    ) -> Option<anyhow::Result<UdpPunchSocket>> {
        self.connect_window_via_primary_listener(targets).await
    }

    /// Publish the listener's session layer as a connector, alongside its
    /// endpoint and socket, so [`Self::connect_via_primary_listener`] can use it.
    /// Default no-op keeps runtimes without a published listener unchanged.
    async fn set_primary_punch_connector(&self, _connector: Arc<dyn UdpPunchConnectorLayer>) {}
}

#[async_trait]
impl<T> VirtualUdpSocketFactory for T
where
    T: UdpHolePunchRuntime + Send + Sync + 'static,
{
    type Socket = T::Socket;

    async fn bind_udp(&self, options: UdpBindOptions) -> anyhow::Result<Arc<Self::Socket>> {
        UdpHolePunchRuntime::bind_udp(self, options).await
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    use super::*;
    use crate::socket::udp::UdpSessionKind;

    struct MockSocket {
        local_addr: SocketAddr,
    }

    #[async_trait]
    impl VirtualUdpSocket for MockSocket {
        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(self.local_addr)
        }

        async fn send_to(&self, data: &[u8], _addr: SocketAddr) -> io::Result<usize> {
            Ok(data.len())
        }

        async fn recv_from(&self, _buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
            std::future::pending().await
        }
    }

    struct DropSignal(Arc<AtomicBool>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    #[derive(Default)]
    struct MockProtocol {
        upgrades: AtomicUsize,
    }

    #[async_trait]
    impl ClientProtocolUpgrader<()> for MockProtocol {
        fn supports_scheme(&self, scheme: &str) -> bool {
            scheme == "udp"
        }

        async fn upgrade_client(
            &self,
            connected: ConnectedTransport<()>,
            requested_url: url::Url,
        ) -> anyhow::Result<Box<dyn Tunnel>> {
            self.upgrades.fetch_add(1, Ordering::Relaxed);
            let ConnectedTransport::Udp(connected) = connected else {
                anyhow::bail!("expected UDP transport");
            };
            Ok(crate::connectivity::protocol::raw::upgrade_connected_udp(
                connected,
                requested_url,
            )?)
        }
    }

    #[derive(Default)]
    struct MockTunnelSink {
        clients: AtomicUsize,
        servers: AtomicUsize,
    }

    #[async_trait]
    impl HolePunchTunnelSink for MockTunnelSink {
        async fn add_client_tunnel(
            &self,
            _tunnel: Box<dyn Tunnel>,
            origin: PeerConnectionOrigin,
        ) -> anyhow::Result<()> {
            assert_eq!(origin, PeerConnectionOrigin::UdpHolePunch);
            self.clients.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        async fn add_server_tunnel(
            &self,
            _tunnel: Box<dyn Tunnel>,
            origin: PeerConnectionOrigin,
        ) -> anyhow::Result<()> {
            assert_eq!(origin, PeerConnectionOrigin::UdpHolePunch);
            self.servers.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    fn punched_socket(local_port: u16, remote_port: u16) -> UdpPunchSocket {
        let remote_addr = SocketAddr::from(([203, 0, 113, 1], remote_port));
        let session = UdpSession::identity_standalone(
            Arc::new(MockSocket {
                local_addr: SocketAddr::from(([127, 0, 0, 1], local_port)),
            }),
            remote_addr,
            UdpSessionKind::EasyTierMux,
        )
        .unwrap();
        UdpPunchSocket::new(session, remote_addr, ())
    }

    #[tokio::test]
    async fn protocol_sink_upgrades_before_role_specific_admission() {
        let protocol = Arc::new(MockProtocol::default());
        let tunnel_sink = Arc::new(MockTunnelSink::default());
        let sink =
            ProtocolUdpHolePunchTransportSink::<(), _>::new(protocol.clone(), tunnel_sink.clone());

        let (client, client_url) = punched_socket(1000, 2000).into_connected();
        sink.add_client_transport(client, client_url).await.unwrap();
        let (server, server_url) = punched_socket(1001, 2001).into_connected();
        sink.add_server_transport(server, server_url).await.unwrap();

        // Both entry points upgrade the transport, but *both* admit through the
        // client path: a UDP punch listener accepts a session the peer opened
        // with `connect()`, so this side must send the first handshake packet.
        // Admitting it as a server would make both ends wait for a handshake
        // that neither sends (the deadlock that blocked symmetric pairs before
        // P5). The origin still records that this arrived via hole punching.
        assert_eq!(protocol.upgrades.load(Ordering::Relaxed), 2);
        assert_eq!(tunnel_sink.clients.load(Ordering::Relaxed), 2);
        assert_eq!(tunnel_sink.servers.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn punched_socket_preserves_requested_and_resolved_addresses() {
        let local_addr = SocketAddr::from(([127, 0, 0, 1], 1000));
        let requested_remote_addr = SocketAddr::from(([198, 51, 100, 1], 2000));
        let resolved_remote_addr = SocketAddr::from(([203, 0, 113, 1], 3000));
        let session = UdpSession::identity_standalone(
            Arc::new(MockSocket { local_addr }),
            resolved_remote_addr,
            UdpSessionKind::EasyTierMux,
        )
        .unwrap();
        let guard_dropped = Arc::new(AtomicBool::new(false));
        let socket = UdpPunchSocket::new(
            session,
            requested_remote_addr,
            DropSignal(guard_dropped.clone()),
        );

        let (connected, requested_url) = socket.into_connected();
        let tunnel =
            crate::connectivity::protocol::raw::upgrade_connected_udp(connected, requested_url)
                .unwrap();
        let info = tunnel.info().unwrap();
        let local_url: url::Url = info.local_addr.unwrap().into();
        let remote_url: url::Url = info.remote_addr.unwrap().into();
        let resolved_url: url::Url = info.resolved_remote_addr.unwrap().into();

        assert_eq!(local_url.host_str(), Some("127.0.0.1"));
        assert_eq!(local_url.port(), Some(local_addr.port()));
        assert_eq!(remote_url.host_str(), Some("198.51.100.1"));
        assert_eq!(remote_url.port(), Some(requested_remote_addr.port()));
        assert_eq!(resolved_url.host_str(), Some("203.0.113.1"));
        assert_eq!(resolved_url.port(), Some(resolved_remote_addr.port()));
        assert!(!guard_dropped.load(Ordering::Relaxed));
        drop(tunnel);
        assert!(guard_dropped.load(Ordering::Relaxed));
    }
}
