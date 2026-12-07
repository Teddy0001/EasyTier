use std::{
    collections::HashMap,
    fmt::Debug,
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use dashmap::DashMap;
use tokio::task::JoinSet;
use tracing::{Instrument, Level, instrument};

use crate::{
    foundation::task::reap_joinset_background,
    packet::{HOLE_PUNCH_PACKET_BODY_LEN, hole_punch_packet_tid, new_hole_punch_packet},
    socket::{
        IpVersion, SocketContext,
        udp::{UdpBindOptions, VirtualUdpSocket, VirtualUdpSocketFactory},
    },
};

pub struct PunchedUdpSocket<S> {
    pub socket: Arc<S>,
    pub tid: u32,
    pub remote_addr: SocketAddr,
}

impl<S> Debug for PunchedUdpSocket<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PunchedUdpSocket")
            .field("tid", &self.tid)
            .field("remote_addr", &self.remote_addr)
            .finish_non_exhaustive()
    }
}

pub struct UdpSocketArray<R>
where
    R: VirtualUdpSocketFactory,
{
    sockets: Arc<DashMap<SocketAddr, Arc<R::Socket>>>,
    /// Stable index for each socket, so a wave can address a socket by index and
    /// the same index keeps pointing at the same socket across waves. Upstream
    /// P2WLAN's `UdpTransport` identifies members by `socket_index`; iterating a
    /// map instead made `send_from_index` depend on traversal order.
    by_index: Arc<DashMap<usize, Arc<R::Socket>>>,
    index_of: Arc<DashMap<SocketAddr, usize>>,
    next_index: Arc<std::sync::atomic::AtomicUsize>,
    max_socket_count: usize,
    socket_factory: Arc<R>,
    socket_context: SocketContext,
    tasks: Arc<Mutex<JoinSet<()>>>,

    tid_to_socket: Arc<DashMap<u32, Vec<PunchedUdpSocket<R::Socket>>>>,
}

/// Bounded per-inbound-source ACK fan-out, ported from P2WLAN's triggered
/// check (`admit_triggered_check` / `send_probe_from_socket`).
///
/// Symmetric NAT allocates one mapping per (socket, destination). When a peer
/// punch reaches a sweep socket, its mapping already points at that peer's
/// source, so answering from the *same* socket is the only reply the peer's
/// strict destination filter admits. Upstream bounds these replies so a burst
/// of candidate packets cannot turn into an unbounded echo:
///   * at most [`TRIGGERED_CHECK_MAX_PER_SOURCE`] replies per source, and
///   * at most [`TRIGGERED_CHECK_MAX_TOTAL`] per socket lifetime.
const TRIGGERED_CHECK_MAX_PER_SOURCE: u32 = 3;
const TRIGGERED_CHECK_MAX_TOTAL: u32 = 64;

/// Per-socket bookkeeping for the triggered-check replies.
#[derive(Default)]
struct TriggeredCheckState {
    total: u32,
    per_source: HashMap<SocketAddr, u32>,
}

impl TriggeredCheckState {
    /// Reserve one reply for `source`; `false` when either bound is reached.
    fn try_reserve(&mut self, source: SocketAddr) -> bool {
        if self.total >= TRIGGERED_CHECK_MAX_TOTAL {
            return false;
        }
        let entry = self.per_source.entry(source).or_insert(0);
        if *entry >= TRIGGERED_CHECK_MAX_PER_SOURCE {
            return false;
        }
        *entry += 1;
        self.total += 1;
        true
    }
}

impl<R> UdpSocketArray<R>
where
    R: VirtualUdpSocketFactory,
{
    pub fn new_with_context(
        max_socket_count: usize,
        socket_factory: Arc<R>,
        socket_context: SocketContext,
    ) -> Self {
        let tasks = Arc::new(Mutex::new(JoinSet::new()));
        tokio::spawn(reap_joinset_background(
            Arc::downgrade(&tasks),
            "UdpSocketArray",
        ));

        Self {
            sockets: Arc::new(DashMap::new()),
            by_index: Arc::new(DashMap::new()),
            index_of: Arc::new(DashMap::new()),
            next_index: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_socket_count,
            socket_factory,
            socket_context,
            tasks,

            tid_to_socket: Arc::new(DashMap::new()),
        }
    }

    pub fn started(&self) -> bool {
        !self.sockets.is_empty()
    }

    /// How many sockets the array currently holds.
    ///
    /// The birthday plan sizes itself from the *attached* socket count, not the
    /// configured maximum: upstream downgrades the window (256/128/64) when
    /// fewer sockets could be bound, instead of planning a wave it cannot send.
    pub fn socket_count(&self) -> usize {
        self.sockets.len()
    }

    /// Register a socket the window may *send from* only, without spawning the
    /// array's receive loop.
    ///
    /// Needed for the primed punch listener: its fd is already owned by the
    /// session-layer accept loop that turns an inbound mux-connect into a
    /// transport. A second reader here would race that loop and silently
    /// discard the connect (measured: the advertised listener received packets
    /// but produced zero connections). Sending from the same fd still opens the
    /// NAT mapping toward the peer, which is all the strict crossing needs.
    pub async fn add_send_only_socket(&self, socket: Arc<R::Socket>) -> anyhow::Result<()> {
        let local_addr = socket.local_addr()?;
        self.insert_indexed(local_addr, socket);
        Ok(())
    }

    /// Insert a socket and assign it the next stable index.
    fn insert_indexed(&self, local_addr: SocketAddr, socket: Arc<R::Socket>) {
        let index = self
            .next_index
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.index_of.insert(local_addr, index);
        self.by_index.insert(index, socket.clone());
        self.sockets.insert(local_addr, socket);
    }

    pub async fn add_new_socket(&self, socket: Arc<R::Socket>) -> anyhow::Result<()> {
        let socket_map = self.sockets.clone();
        let local_addr = socket.local_addr()?;
        let tid_to_socket = self.tid_to_socket.clone();
        self.insert_indexed(local_addr, socket.clone());
        let by_index = self.by_index.clone();
        let index_of = self.index_of.clone();
        self.tasks.lock().unwrap().spawn(
            async move {
                let socket_map_guard = RemoveSocketOnDrop {
                    sockets: socket_map,
                    by_index,
                    index_of,
                    local_addr,
                };
                let mut buf = [0u8; super::udp_packet_len(HOLE_PUNCH_PACKET_BODY_LEN)];
                let mut triggered = TriggeredCheckState::default();
                tracing::trace!(?local_addr, "udp socket added");
                loop {
                    let Ok((len, addr)) = socket.recv_from(&mut buf).await else {
                        break;
                    };

                    tracing::debug!(?len, ?addr, "got raw packet");

                    let packet = &buf[..len];
                    let Some(tid) = hole_punch_packet_tid(packet, HOLE_PUNCH_PACKET_BODY_LEN)
                    else {
                        continue;
                    };

                    tracing::debug!(?addr, ?tid, "got udp hole punch packet");

                    if let Some(mut punched) = tid_to_socket.get_mut(&tid) {
                        tracing::info!(?addr, ?tid, "got hole punching packet with interest tid");
                        // Stop receiving and remove the candidate before handing it off.
                        // The consumer may immediately reuse the socket or rebind its port.
                        drop(socket_map_guard);
                        tracing::debug!(?local_addr, "udp socket recv loop end");
                        punched.push(PunchedUdpSocket {
                            socket,
                            tid,
                            remote_addr: addr,
                        });
                        return;
                    }

                    // Triggered check (P2WLAN `admit_triggered_check` /
                    // `send_probe_from_socket`): a peer punch arrived on a socket
                    // whose mapping now points at that peer. Answer from the *same*
                    // socket so the peer's strict destination filter, which only
                    // admits a source equal to the mapping destination, accepts it
                    // and both NATs end up with a reciprocal pair. Without this the
                    // sweep socket never replies and no pair can ever form (measured
                    // in nat-sim: `reciprocal_mapping_pairs=0`, all probes dropped).
                    //
                    // Bounded so a candidate burst cannot echo forever.
                    if triggered.try_reserve(addr) {
                        let ack =
                            new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN).into_bytes();
                        if let Err(err) = socket.send_to(&ack, addr).await {
                            tracing::trace!(?addr, ?tid, ?err, "triggered-check reply failed");
                        } else {
                            tracing::debug!(
                                ?addr,
                                ?tid,
                                ?local_addr,
                                "sent triggered-check reply from the receiving socket"
                            );
                        }
                    }
                }
                tracing::debug!(?local_addr, "udp socket recv loop end");
            }
            .instrument(tracing::info_span!("udp array socket recv loop")),
        );
        Ok(())
    }

    #[instrument(err)]
    pub async fn start(&self) -> anyhow::Result<()> {
        tracing::info!("starting udp socket array");

        while self.sockets.len() < self.max_socket_count {
            let socket = self
                .socket_factory
                .bind_udp(
                    UdpBindOptions::hole_punch_candidate()
                        .with_context(self.socket_context.clone().with_ip_version(IpVersion::V4)),
                )
                .await?;
            self.add_new_socket(socket).await?;
        }

        Ok(())
    }

    #[instrument(err)]
    pub async fn send_with_all(&self, data: &[u8], addr: SocketAddr) -> anyhow::Result<()> {
        tracing::info!(?addr, "sending hole punching packet");

        let sockets = self
            .sockets
            .iter()
            .map(|s| s.value().clone())
            .collect::<Vec<_>>();

        for socket in sockets.iter() {
            for _ in 0..3 {
                socket.send_to(data, addr).await?;
            }
        }

        Ok(())
    }

    /// Send one datagram from exactly one socket, chosen by index.
    ///
    /// The birthday window needs this: upstream assigns each candidate to a
    /// single socket (`hard_hard_birthday_wave_assignments`) so K candidates
    /// cost K datagrams, not K*S. `send_with_all` would multiply every
    /// candidate by the whole array and blow the sweep deadline.
    pub async fn send_from_index(
        &self,
        index: usize,
        data: &[u8],
        addr: SocketAddr,
    ) -> anyhow::Result<bool> {
        // Address the socket by its stable index, not by map traversal order.
        // Upstream assigns each candidate to one `socket_index`; iterating the
        // map made the same index resolve to different sockets across waves.
        let Some(socket) = self.by_index.get(&index).map(|s| s.value().clone()) else {
            return Ok(false);
        };
        tracing::debug!(?addr, index, "birthday send");
        socket.send_to(data, addr).await?;
        Ok(true)
    }

    #[instrument(ret(level = Level::DEBUG))]
    pub fn try_fetch_punched_socket(&self, tid: u32) -> Option<PunchedUdpSocket<R::Socket>> {
        tracing::debug!(?tid, "try fetch punched socket");
        self.tid_to_socket.get_mut(&tid)?.value_mut().pop()
    }

    pub fn add_interest_tid(&self, tid: u32) {
        self.tid_to_socket.entry(tid).or_default();
    }

    pub fn add_intreast_tid(&self, tid: u32) {
        self.add_interest_tid(tid);
    }

    pub fn remove_interest_tid(&self, tid: u32) {
        self.tid_to_socket.remove(&tid);
    }

    pub fn remove_intreast_tid(&self, tid: u32) {
        self.remove_interest_tid(tid);
    }
}

impl<R> Debug for UdpSocketArray<R>
where
    R: VirtualUdpSocketFactory,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UdpSocketArray")
            .field("sockets", &self.sockets.len())
            .field("max_socket_count", &self.max_socket_count)
            .field("started", &self.started())
            .field("tid_to_socket", &self.tid_to_socket.len())
            .finish()
    }
}

struct RemoveSocketOnDrop<S> {
    sockets: Arc<DashMap<SocketAddr, Arc<S>>>,
    by_index: Arc<DashMap<usize, Arc<S>>>,
    index_of: Arc<DashMap<SocketAddr, usize>>,
    local_addr: SocketAddr,
}

impl<S> Drop for RemoveSocketOnDrop<S> {
    fn drop(&mut self) {
        self.sockets.remove(&self.local_addr);
        if let Some((_, index)) = self.index_of.remove(&self.local_addr) {
            self.by_index.remove(&index);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        io,
        sync::atomic::{AtomicU16, Ordering},
    };

    use async_trait::async_trait;
    use tokio::sync::Mutex as TokioMutex;

    use super::*;
    use crate::{packet::new_hole_punch_packet, socket::NetNamespace};

    impl<R> UdpSocketArray<R>
    where
        R: VirtualUdpSocketFactory,
    {
        fn new(max_socket_count: usize, socket_factory: Arc<R>) -> Self {
            Self::new_with_context(max_socket_count, socket_factory, SocketContext::default())
        }
    }

    struct MockSocket {
        local_addr: SocketAddr,
        incoming: TokioMutex<VecDeque<(Vec<u8>, SocketAddr)>>,
        sent: TokioMutex<Vec<(Vec<u8>, SocketAddr)>>,
    }

    impl MockSocket {
        fn new(local_addr: SocketAddr, incoming: Vec<(Vec<u8>, SocketAddr)>) -> Self {
            Self {
                local_addr,
                incoming: TokioMutex::new(incoming.into()),
                sent: TokioMutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl VirtualUdpSocket for MockSocket {
        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(self.local_addr)
        }

        async fn send_to(&self, data: &[u8], addr: SocketAddr) -> io::Result<usize> {
            self.sent.lock().await.push((data.to_vec(), addr));
            Ok(data.len())
        }

        async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
            let packet = self.incoming.lock().await.pop_front();
            let Some((packet, addr)) = packet else {
                return std::future::pending().await;
            };
            buf[..packet.len()].copy_from_slice(&packet);
            Ok((packet.len(), addr))
        }
    }

    struct MockFactory {
        next_port: AtomicU16,
        bind_options: TokioMutex<Vec<UdpBindOptions>>,
    }

    impl MockFactory {
        fn new() -> Self {
            Self {
                next_port: AtomicU16::new(10000),
                bind_options: TokioMutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl VirtualUdpSocketFactory for MockFactory {
        type Socket = MockSocket;

        async fn bind_udp(&self, options: UdpBindOptions) -> anyhow::Result<Arc<Self::Socket>> {
            self.bind_options.lock().await.push(options);
            let port = self.next_port.fetch_add(1, Ordering::Relaxed);
            Ok(Arc::new(MockSocket::new(
                SocketAddr::from(([127, 0, 0, 1], port)),
                Vec::new(),
            )))
        }
    }

    #[tokio::test]
    async fn fetches_socket_when_interested_tid_is_received() {
        let runtime = Arc::new(MockFactory::new());
        let array = UdpSocketArray::new(0, runtime);
        let tid = 7;
        let remote_addr = SocketAddr::from(([10, 0, 0, 1], 1234));
        let packet = new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN)
            .into_bytes()
            .to_vec();
        let socket = Arc::new(MockSocket::new(
            SocketAddr::from(([127, 0, 0, 1], 20000)),
            vec![(packet, remote_addr)],
        ));

        array.add_interest_tid(tid);
        array.add_new_socket(socket.clone()).await.unwrap();

        for _ in 0..10 {
            if let Some(punched) = array.try_fetch_punched_socket(tid) {
                assert_eq!(punched.tid, tid);
                assert_eq!(punched.remote_addr, remote_addr);
                assert!(Arc::ptr_eq(&punched.socket, &socket));
                assert!(array.sockets.is_empty());
                drop(socket);
                assert_eq!(Arc::strong_count(&punched.socket), 1);
                return;
            }
            tokio::task::yield_now().await;
        }

        panic!("punched socket was not recorded");
    }

    /// A punch on a tid this socket does not own must still be answered from
    /// that same socket (P2WLAN triggered check): the mapping now points at the
    /// peer, so only a reply from this exact socket survives strict filtering.
    #[tokio::test]
    async fn replies_from_the_receiving_socket_for_unowned_punch_tid() {
        let runtime = Arc::new(MockFactory::new());
        let array = UdpSocketArray::new(0, runtime);
        let peer = SocketAddr::from(([10, 0, 0, 9], 5555));
        // A tid we never registered: the loop must not adopt the socket, only
        // answer the peer.
        let packet = new_hole_punch_packet(0xABCD, HOLE_PUNCH_PACKET_BODY_LEN)
            .into_bytes()
            .to_vec();
        let socket = Arc::new(MockSocket::new(
            SocketAddr::from(([127, 0, 0, 1], 20001)),
            vec![(packet, peer)],
        ));

        array.add_new_socket(socket.clone()).await.unwrap();

        for _ in 0..50 {
            let sent = socket.sent.lock().await;
            if !sent.is_empty() {
                let (data, addr) = &sent[0];
                assert_eq!(*addr, peer, "ACK must go back to the peer");
                assert_eq!(
                    hole_punch_packet_tid(data, HOLE_PUNCH_PACKET_BODY_LEN),
                    Some(0xABCD),
                    "ACK must echo the received tid"
                );
                return;
            }
            drop(sent);
            tokio::task::yield_now().await;
        }

        panic!("triggered-check reply was not sent");
    }

    #[test]
    fn triggered_check_state_is_bounded_per_source_and_total() {
        let mut state = TriggeredCheckState::default();
        let source = SocketAddr::from(([10, 0, 0, 1], 1));
        for _ in 0..TRIGGERED_CHECK_MAX_PER_SOURCE {
            assert!(state.try_reserve(source));
        }
        assert!(!state.try_reserve(source), "per-source bound must hold");
        // Other sources may still spend up to the total bound.
        let mut others = 0;
        for port in 2..=1000u16 {
            if state.try_reserve(SocketAddr::from(([10, 0, 0, 1], port))) {
                others += 1;
            }
        }
        assert!(
            others <= TRIGGERED_CHECK_MAX_TOTAL - TRIGGERED_CHECK_MAX_PER_SOURCE,
            "total bound must hold"
        );
    }

    #[tokio::test]
    async fn removing_interest_drops_hits_and_ignores_late_packets() {
        let array = UdpSocketArray::new(0, Arc::new(MockFactory::new()));
        let tid = 7;
        array.add_interest_tid(tid);
        array.remove_interest_tid(tid);
        let socket = Arc::new(MockSocket::new(
            SocketAddr::from(([127, 0, 0, 1], 20000)),
            vec![(
                new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN)
                    .into_bytes()
                    .to_vec(),
                SocketAddr::from(([10, 0, 0, 1], 1234)),
            )],
        ));
        array.add_new_socket(socket).await.unwrap();
        tokio::task::yield_now().await;
        assert!(array.tid_to_socket.is_empty());
        assert_eq!(array.sockets.len(), 1);
    }

    #[tokio::test]
    async fn send_with_all_sends_three_packets_per_socket() {
        let runtime = Arc::new(MockFactory::new());
        let array = UdpSocketArray::new(0, runtime);
        let socket = Arc::new(MockSocket::new(
            SocketAddr::from(([127, 0, 0, 1], 20001)),
            Vec::new(),
        ));
        let remote_addr = SocketAddr::from(([10, 0, 0, 2], 1235));

        array.add_new_socket(socket.clone()).await.unwrap();
        array.send_with_all(b"abc", remote_addr).await.unwrap();

        let sent = socket.sent.lock().await;
        assert_eq!(sent.len(), 3);
        assert!(
            sent.iter()
                .all(|(data, addr)| data == b"abc" && *addr == remote_addr)
        );
    }

    #[tokio::test]
    async fn start_binds_up_to_max_socket_count() {
        let runtime = Arc::new(MockFactory::new());
        let context = SocketContext::default()
            .with_socket_mark(Some(0))
            .with_netns(Some(NetNamespace::new("instance-a")));
        let array = UdpSocketArray::new_with_context(2, runtime.clone(), context.clone());

        array.start().await.unwrap();

        assert!(array.started());
        assert_eq!(array.sockets.len(), 2);

        let bind_options = runtime.bind_options.lock().await;
        assert_eq!(
            bind_options.as_slice(),
            &[
                UdpBindOptions::hole_punch_candidate()
                    .with_context(context.clone().with_ip_version(IpVersion::V4)),
                UdpBindOptions::hole_punch_candidate()
                    .with_context(context.with_ip_version(IpVersion::V4)),
            ]
        );
    }
}
