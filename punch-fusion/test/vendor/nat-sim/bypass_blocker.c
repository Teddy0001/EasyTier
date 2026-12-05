/* === PATCH 4/5: loopback bypass blockers (our addition) ===
 *
 * Upstream udp_egress_shim.c only intercepts IPv4 loopback UDP so that it can
 * emulate NAT. Two things still bypass the simulated NATs on a single host:
 *
 *  1. TCP. EasyTier discovers peers over the rendezvous (TCP) and can then
 *     dial the peer's listening port directly over loopback TCP. That yields
 *     false-positive "P2P" with tunnel_proto=tcp and no hole punching at all.
 *
 *  2. UDP to a peer's *private* listener port. EasyTier's direct-connect path
 *     gets `GetIpListResponse { public_ipv4, listeners: [udp://0.0.0.0:22020] }`
 *     from the rendezvous and tries 127.0.0.1:22020 directly. In the real
 *     world that private port is unreachable and the attempt fails, falling
 *     back to hole punching; on one host it is reachable and short-circuits
 *     the whole point of the test.
 *
 * This library blocks both, leaving only:
 *   - UDP to public mapping ports (the simulated NATs) -> hole punching
 *   - TCP to the rendezvous port                      -> discovery
 *
 * Configuration (all optional):
 *   P2WLAN_NAT_SIM_BLOCK_TCP=1                 enable TCP blocking
 *   P2WLAN_NAT_SIM_BLOCK_TCP_PORTS=22010-22020  TCP ports to refuse
 *   P2WLAN_NAT_SIM_BLOCK_UDP_PORTS=22010-22020  UDP ports to drop (send fails)
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <unistd.h>

static int cfg_ready = 0;
static int block_tcp = 0;
static int block_udp_priv = 0;
static int tcp_lo = 22010, tcp_hi = 22020;
static int udp_lo = 22010, udp_hi = 22020;

static void parse_range(const char *text, int *lo, int *hi) {
    int a = 0, b = 0;
    if (!text || !*text) return;
    if (sscanf(text, "%d-%d", &a, &b) == 2 && a > 0 && b >= a) {
        *lo = a;
        *hi = b;
    }
}

static void load_config(void) {
    if (cfg_ready) return;
    const char *f = getenv("P2WLAN_NAT_SIM_BLOCK_TCP");
    block_tcp = (f && *f && strcmp(f, "0") != 0) ? 1 : 0;
    const char *u = getenv("P2WLAN_NAT_SIM_BLOCK_UDP_PORTS");
    block_udp_priv = (u && *u) ? 1 : 0;
    parse_range(getenv("P2WLAN_NAT_SIM_BLOCK_TCP_PORTS"), &tcp_lo, &tcp_hi);
    parse_range(u, &udp_lo, &udp_hi);
    cfg_ready = 1;
}

static int loopback_port_in(const struct sockaddr *addr, socklen_t len,
                            int lo, int hi) {
    if (!addr || len < sizeof(struct sockaddr_in)) return 0;
    if (addr->sa_family != AF_INET) return 0;
    const struct sockaddr_in *in = (const struct sockaddr_in *)addr;
    if ((ntohl(in->sin_addr.s_addr) >> 24) != 127) return 0;
    int port = ntohs(in->sin_port);
    return port >= lo && port <= hi;
}

static int socket_type(int fd) {
    int kind = 0;
    socklen_t kl = sizeof(kind);
    if (getsockopt(fd, SOL_SOCKET, SO_TYPE, &kind, &kl) != 0) return -1;
    return kind;
}

typedef int (*connect_fn)(int, const struct sockaddr *, socklen_t);
typedef ssize_t (*sendto_fn)(int, const void *, size_t, int,
                             const struct sockaddr *, socklen_t);

int connect(int fd, const struct sockaddr *addr, socklen_t len) {
    static connect_fn real_connect = NULL;
    if (!real_connect) real_connect = (connect_fn)dlsym(RTLD_NEXT, "connect");
    load_config();
    if (block_tcp && socket_type(fd) == SOCK_STREAM &&
        loopback_port_in(addr, len, tcp_lo, tcp_hi)) {
        errno = ECONNREFUSED;
        return -1;
    }
    return real_connect(fd, addr, len);
}

ssize_t sendto(int fd, const void *buf, size_t n, int flags,
               const struct sockaddr *addr, socklen_t len) {
    static sendto_fn real_sendto = NULL;
    if (!real_sendto) real_sendto = (sendto_fn)dlsym(RTLD_NEXT, "sendto");
    load_config();
    /* Drop UDP aimed at a peer's private listener so the direct-connect fast
     * path cannot bypass the simulated NATs. Report success so the caller
     * keeps its normal retry/scheduling behaviour (it simply never answers). */
    if (block_udp_priv && socket_type(fd) == SOCK_DGRAM &&
        loopback_port_in(addr, len, udp_lo, udp_hi)) {
        return (ssize_t)n;
    }
    return real_sendto(fd, buf, n, flags, addr, len);
}
