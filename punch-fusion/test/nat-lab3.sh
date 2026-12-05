#!/usr/bin/env bash
# ============================================================================
# EasyTier NAT 内核级验板（netns + veth + iptables）
#
# 与 nat-sim（用户态）互补：这里用**真实内核栈**（路由/ARP/conntrack），
# 每侧拥有真实的非回环地址，因此可以验证 Host 候选与同 LAN 直连。
#
# 拓扑（默认 = 两个独立 NAT，公网在同一个 L2 段）：
#
#        ┌────────────── srv / 公网段 100.70.0.0/24 (br0) ──────────────┐
#        │  100.70.0.2 (STUN#1)  100.70.0.4 (STUN#2)   100.70.0.2:11010 │
#        └──────┬───────────────────────────────────────────────┬───────┘
#       nat-a 100.70.0.1                                  nat-b 100.70.0.3
#       (MASQUERADE / --random-fully)                     (同上)
#               │                                               │
#       cli-a 10.211.11.2                               cli-b 10.212.12.2
#       ↑ 真实非回环地址 → 产生 Host 候选                 ↑ 同上
#
# 同 LAN 模式（--same-lan）：cli-a 与 cli-b 直接挂在同一个 bridge 上，
# 没有 NAT，用于验证 Host 候选直连（同局域网优化）。
#
# 用法：
#   ./nat-lab3.sh verify <cone|symmetric>        NAT 类型判定
#   ./nat-lab3.sh p2p <A> <B> [秒数]             穿 NAT 打洞
#   ./nat-lab3.sh same-lan [秒数]                 同 LAN 直连（Host 候选）
#   ./nat-lab3.sh matrix [秒数]                   全部 NAT 组合
#   ./nat-lab3.sh candidates <A> <B>              打印候选列表（验证 C2）
#   ./nat-lab3.sh cleanup
# ============================================================================
set -uo pipefail
LAB="${LAB:-/tmp/opencode/nat-lab3}"
# Resolve the repo root from this script's own location so the lab also works
# in CI (where the checkout is not under /home/zxf/...).
_LAB_REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ET_DIR:-$_LAB_REPO/target/release}"
ET_CORE="$ET_DIR/easytier-core"; ET_CLI="$ET_DIR/easytier-cli"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STUN_PY="$HERE/stun-server.py"
PUNCH="${PUNCH_INTENSITY:-aggressive}"
NET_NAME="${NET_NAME:-natlab3}"
NET_SECRET="${NET_SECRET:-natlab3-secret-0123456789}"
CONNECT_TIMEOUT="${CONNECT_TIMEOUT:-120}"
RUST_LOG_LEVEL="${RUST_LOG_LEVEL:-info}"
PUB_NET=100.70.0
SRV_IP="$PUB_NET.2"          # STUN#1 + 会合
SRV_IP2="$PUB_NET.4"         # STUN#2（不同 IP，满足判型 >=2 服务器）
RPC_A=127.0.0.1:16891
RPC_B=127.0.0.1:16892
C_G=$'\e[32m'; C_R=$'\e[31m'; C_C=$'\e[36m'; C_Y=$'\e[33m'; C_0=$'\e[0m'
log(){  echo "${C_C}[nat-lab]${C_0} $*"; }
ok(){   echo "${C_G}[  OK  ]${C_0} $*"; }
bad(){  echo "${C_R}[ FAIL ]${C_0} $*"; }
warn(){ echo "${C_Y}[ warn ]${C_0} $*"; }

kill_by_pattern(){ # 精确匹配，避免 pkill -f 自杀
  local pat=$1
  ps -eo pid=,args= --no-headers | awk -v p="$pat" '$0 ~ p {print $1}' \
    | while read -r pid; do kill "$pid" 2>/dev/null || true; done
}

cleanup(){
  for n in cli-a cli-b nat-a nat-b srv; do ip netns del "$n" >/dev/null 2>&1 || true; done
  for v in br0 br-sa br-sb br-na br-nb br-cli; do ip link del "$v" >/dev/null 2>&1 || true; done
  rm -f /var/run/netns/* 2>/dev/null || true
  kill_by_pattern "easytier-core.*${NET_NAME}"
  kill_by_pattern "stun-server\.py"
  rm -rf "$LAB"
}

veth(){ # ns1 ns2 ip1/prefix ip2/prefix -> 返回 ns2 侧设备名
  local n1=$1 n2=$2 a1=$3 a2=$4
  local v="v$(printf '%04x%04x' $((RANDOM)) $((RANDOM)))"
  ip link add "$v" type veth peer name "${v}p"
  ip link set "$v" netns "$n1"; ip link set "${v}p" netns "$n2"
  ip netns exec "$n1" ip addr add "$a1" dev "$v";    ip netns exec "$n1" ip link set "$v" up
  ip netns exec "$n2" ip addr add "$a2" dev "${v}p"; ip netns exec "$n2" ip link set "${v}p" up
  echo "${v}p"
}

# D9 修复：真实 NAT 不保留源端口。
# 默认 MASQUERADE 在源端口可用时会原样保留（端口 = 本地端口），
# 这与真实运营商 NAT 不符，会掩盖「通告映射已过期」这类问题。
# 这里把每侧的映射端口限定到一个**与本地端口不重叠的区间**：
#   nat-a -> 30000-34999, nat-b -> 40000-44999
# 于是 local_port != mapped_port 恒成立，映射漂移问题得以复现。
NAT_PORT_RANGE_A=30000-34999
NAT_PORT_RANGE_B=40000-44999

nat_rule(){ # ns kind dev
  local ns=$1 kind=$2 dev=$3
  ip netns exec "$ns" sysctl -q -w net.ipv4.ip_forward=1
  ip netns exec "$ns" iptables -P FORWARD ACCEPT
  # 三种 NAT 语义必须区分清楚（这是理解打洞的前提）：
  #
  #   cone     = EIM  + 端口保留
  #              端点无关映射：同一内部客户端的所有出站共享**同一个**公网映射。
  #              注意「共享同一映射」是关键：EasyTier 的 ConeToCone 用两个
  #              socket（监听用的 listener 和发包用的 client socket），只有当
  #              NAT 把它们映射到同一公网端口时，对端按 listener 地址回包才
  #              能被收到。用 `--to-ports` 强制改写会破坏这一点，把 cone 变成
  #              事实上的 APDM，打洞必然失败（早期版本就是这么错的）。
  #              真实家用路由器绝大多数是这一类。
  #
  #   nopat    = EIM  + 端口不保留
  #              EIM 但公网端口与本地端口不同（运营商常见）。仍要求同一内部
  #              客户端映射稳定，所以不做 --to-ports 随机化，只是改写到一个
  #              固定偏移，保证 listener 与 client socket 映射一致。
  #
  #   symmetric/easysym = APDM + 每目的新端口
  #              按 (src, dst) 分配，正是 RFC 4787 的对称 NAT。
  case "$kind" in
    symmetric|easysym)
      local ports
      [ "$ns" = nat-a ] && ports=$NAT_PORT_RANGE_A || ports=$NAT_PORT_RANGE_B
      ip netns exec "$ns" iptables -t nat -A POSTROUTING -p udp -o "$dev" \
        -j MASQUERADE --random-fully --to-ports "$ports" ;;
    nopat)
      # EIM 但端口不保留：conntrack 默认行为已经是「按源端口保持映射」，
      # 这里不加 --to-ports，交给 conntrack 维持一客户端一映射即可。
      ip netns exec "$ns" iptables -t nat -A POSTROUTING -p udp -o "$dev" \
        -j MASQUERADE ;;
    *)
      # cone = 真 EIM：映射只由「内部 IP」决定，同一客户端的所有 socket
      # 复用同一个公网端口（RFC 4787 EIM）。
      #
      # 为什么不用 iptables 的 MASQUERADE：conntrack 的映射键是
      # (src_ip, src_port, dst)，因此同一客户端的 listener 与 client socket
      # 会得到**不同**公网端口，对端按 listener 地址回包就到不了 client
      # socket，打洞必失败——这与真实 cone NAT 行为不符。
      #
      # nftables 的 `snat to <ip>:<port>` 可以按源 IP 固定映射端口，正好
      # 复现 EIM。每侧只用一个端口，因此要确保该端口不与并发流冲突：
      # 我们用两侧互不相同的固定端口（A:30000 / B:40000）。
      local base
      [ "$ns" = nat-a ] && base=30000 || base=40000
      ip netns exec "$ns" nft add table ip eim 2>/dev/null || true
      ip netns exec "$ns" nft flush table ip eim 2>/dev/null || true
      ip netns exec "$ns" nft add chain ip eim post \
        "{ type nat hook postrouting priority 100 ; }" 2>/dev/null || true
      # 注意 nft 语法：`udp ip saddr ...` 是错的，必须写 `ip protocol udp ip saddr ...`
      # 每侧只为自己那边的客户端建 EIM 映射（A: 10.211.11.2, B: 10.212.12.2）
      local cli_ip pub_ip
      if [ "$ns" = nat-a ]; then cli_ip=10.211.11.2; pub_ip="$PUB_NET.1"
      else cli_ip=10.212.12.2; pub_ip="$PUB_NET.3"; fi
      ip netns exec "$ns" nft add rule ip eim post \
        ip protocol udp ip saddr "$cli_ip" oifname "$dev" counter snat to "$pub_ip:$base" \
        || { bad "nft snat 规则添加失败 ($ns)"; return 1; }
      ip netns exec "$ns" nft add rule ip eim post \
        ip protocol udp oifname "$dev" masquerade \
        || { bad "nft masquerade 兜底失败"; return 1; } ;;
  esac
  # TCP（控制面/会合）与 ICMP（连通性自检）走普通 MASQUERADE。
  # 注意：**不要**给「其它协议」加无协议限定的 MASQUERADE，否则它会先于 nft
  # 的 snat 规则命中（iptables/nft 同在 postrouting 链），把 cone 的 EIM 覆盖掉。
  ip netns exec "$ns" iptables -t nat -A POSTROUTING -p tcp -o "$dev" \
    -j MASQUERADE
  ip netns exec "$ns" iptables -t nat -A POSTROUTING -p icmp -o "$dev" \
    -j MASQUERADE
}

base_setup(){
  cleanup; sleep 0.2; cleanup; mkdir -p "$LAB"
  for n in srv nat-a nat-b cli-a cli-b; do
    ip netns add "$n"
    ip netns exec "$n" ip link set lo up
  done
  sysctl -q -w net.ipv4.ip_forward=1
  sysctl -q -w net.bridge.bridge-nf-call-iptables=0 2>/dev/null || true
  sysctl -q -w net.bridge.bridge-nf-call-ip6tables=0 2>/dev/null || true
  # 公网 bridge 在 srv 里
  ip netns exec srv ip link add br0 type bridge
  ip netns exec srv ip addr add "$SRV_IP/24" dev br0
  ip netns exec srv ip addr add "$SRV_IP2/24" dev br0
  ip netns exec srv ip link set br0 up
}

setup_nat(){ # A B
  local A=$1 B=$2
  base_setup

  ip link add br-sa type veth peer name br-na
  ip link set br-sa netns srv; ip link set br-na netns nat-a
  ip netns exec srv ip link set br-sa master br0; ip netns exec srv ip link set br-sa up
  ip netns exec nat-a ip addr add "$PUB_NET.1/24" dev br-na; ip netns exec nat-a ip link set br-na up

  ip link add br-sb type veth peer name br-nb
  ip link set br-sb netns srv; ip link set br-nb netns nat-b
  ip netns exec srv ip link set br-sb master br0; ip netns exec srv ip link set br-sb up
  ip netns exec nat-b ip addr add "$PUB_NET.3/24" dev br-nb; ip netns exec nat-b ip link set br-nb up

  nat_rule nat-a "$A" br-na
  nat_rule nat-b "$B" br-nb

  veth nat-a cli-a 10.211.11.1/24 10.211.11.2/24 >/dev/null
  ip netns exec cli-a ip route add default via 10.211.11.1
  veth nat-b cli-b 10.212.12.1/24 10.212.12.2/24 >/dev/null
  ip netns exec cli-b ip route add default via 10.212.12.1

  for c in cli-a cli-b; do
    ip netns exec "$c" ping -c1 -W2 "$SRV_IP" >/dev/null 2>&1 \
      || { bad "$c → srv 不通"; return 1; }
  done

  # D10：屏蔽 direct-connect 旁路。
  # EasyTier 会通过 OSPF 拿到对端的 interface_ipv4s（如 10.212.12.2）并尝试
  # 直连其 LISTEN 端口（22020）。真实网络里那些是对方私有地址、不可达，会
  # 自然失败并回落到打洞；但同一台主机上两个 netns 之间是可达的，于是直连
  # 抢先成功，打洞根本得不到验证机会。
  # 这里在对端私有网段上丢弃入向 UDP（保留 TCP 以便控制面），迫使流量走
  # 公网映射 + 打洞。
  # 私有网段入向（旧写法，保留）
  ip netns exec cli-a iptables -I INPUT -p udp -s 10.212.12.0/24 -j DROP
  ip netns exec cli-b iptables -I INPUT -p udp -s 10.211.11.0/24 -j DROP
  # D10（补充）：对端 LISTEN 端口 22010/22020 上的一切 UDP 也丢弃。
  # direct-connect 会用对端的 public_ipv4 + LISTEN 端口（100.70.0.x:22010），
  # 目标 IP 落在公网段，因此仅按私有网段过滤拦不住它。真实网络里
  # 100.70.0.x:22010 因为 NAT 没有该映射而不可达，同机会直达。
  ip netns exec cli-a iptables -I OUTPUT -p udp --dport 22020 -j DROP
  ip netns exec cli-b iptables -I OUTPUT -p udp --dport 22010 -j DROP
  ok "NAT 拓扑就绪（A=$A B=$B，direct 旁路已屏蔽）"
}

setup_same_lan(){
  base_setup
  ip netns exec srv ip link add br-lan type bridge
  ip netns exec srv ip addr add 10.211.11.1/24 dev br-lan
  ip netns exec srv ip link set br-lan up
  for pair in "cli-a:vla" "cli-b:vl"; do
    local ns=${pair%%:*} dev=${pair##*:}
    ip link add "$dev" type veth peer name "${dev}s"
    ip link set "${dev}s" netns "$ns"
    ip link set "$dev" netns srv
    ip netns exec srv ip link set "$dev" master br-lan
    ip netns exec srv ip link set "$dev" up
    ip netns exec "$ns" ip link set "${dev}s" up
  done
  ip netns exec cli-a ip addr add 10.211.11.2/24 dev vlas
  ip netns exec cli-b ip addr add 10.211.11.3/24 dev vls
  ip netns exec cli-a ip route add default via 10.211.11.1
  ip netns exec cli-b ip route add default via 10.211.11.1
  # srv 需要在 br-lan 与 br0 之间转发（cli → 会合节点 100.70.0.2）
  ip netns exec srv sysctl -q -w net.ipv4.ip_forward=1
  ip netns exec srv iptables -P FORWARD ACCEPT
  # 会合节点跑在 srv 自身，无需转发；但 STUN 探测要能到 100.70.0.2
  ip netns exec cli-a ping -c1 -W2 100.70.0.2 >/dev/null 2>&1 \
    || { bad "cli-a → srv(100.70.0.2) 不通"; return 1; }
  ip netns exec cli-a ping -c1 -W2 10.211.11.3 >/dev/null 2>&1 \
    && ok "同 LAN 拓扑就绪（cli-a↔cli-b 直通 10.211.11.0/24）" \
    || { bad "同 LAN 不通"; return 1; }
}

start_stun(){
  ip netns exec srv python3 "$STUN_PY" "$SRV_IP" 3478 "$SRV_IP2" 3478 > "$LAB/stun.log" 2>&1 &
  sleep 0.8
}

start_rendezvous(){ # 用 TCP，避免与打洞 UDP 混淆
  RUST_LOG="$RUST_LOG_LEVEL" ip netns exec srv "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name rendezvous -l tcp://0.0.0.0:11010 --no-tun --disable-upnp \
    > "$LAB/rendezvous.log" 2>&1 &
  # 等待端口真正可连，而不是固定 sleep
  local i
  for i in $(seq 1 40); do
    if ip netns exec srv bash -c "echo > /dev/tcp/$SRV_IP/11010" 2>/dev/null; then
      return 0
    fi
    sleep 0.5
  done
  bad "会合节点未就绪（$SRV_IP:11010）"
  return 1
}

# 统一的节点启动参数（修掉 nat-lab3 原有的 4 个缺陷）
# 用数组，避免 $(...) 展开把参数拆散
node_args(){ # name rpc ipv4 port
  local name=$1 rpc=$2 ipv4=$3 port=$4
  ET_ARGS=(
    --network-name "$NET_NAME" --network-secret "$NET_SECRET"
    --instance-name "$name"
    -p "tcp://$SRV_IP:11010"
    -l "udp://0.0.0.0:$port"
    --rpc-portal "$rpc"
    --stun-servers "$SRV_IP:3478" "$SRV_IP2:3478" --stun-servers-v6
    --disable-ipv6 true --bind-device false
    --punch-intensity "$PUNCH" --no-tun --disable-upnp
    --ipv4 "$ipv4"
  )
}

start_nodes_nat(){
  node_args node-a "$RPC_A" 10.126.126.1 22010
  RUST_LOG="$RUST_LOG_LEVEL" ip netns exec cli-a "$ET_CORE" "${ET_ARGS[@]}" > "$LAB/a.log" 2>&1 &
  sleep 3
  node_args node-b "$RPC_B" 10.126.126.2 22020
  RUST_LOG="$RUST_LOG_LEVEL" ip netns exec cli-b "$ET_CORE" "${ET_ARGS[@]}" > "$LAB/b.log" 2>&1 &
}

start_nodes_lan(){
  # 同 LAN：不穿 NAT，验证 Host 候选直连
  RUST_LOG="$RUST_LOG_LEVEL" ip netns exec cli-a "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-a -p tcp://"$SRV_IP":11010 -l udp://0.0.0.0:22010 \
    --rpc-portal "$RPC_A" --disable-ipv6 true --bind-device false \
    --punch-intensity "$PUNCH" --no-tun --disable-upnp --ipv4 10.126.126.1 \
    > "$LAB/a.log" 2>&1 &
  sleep 2
  RUST_LOG="$RUST_LOG_LEVEL" ip netns exec cli-b "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-b -p tcp://"$SRV_IP":11010 -l udp://0.0.0.0:22020 \
    --rpc-portal "$RPC_B" --disable-ipv6 true --bind-device false \
    --punch-intensity "$PUNCH" --no-tun --disable-upnp --ipv4 10.126.126.2 \
    > "$LAB/b.log" 2>&1 &
}

# 判定：必须 cost=p2p 且 tunnel_proto=udp（TCP 不算打洞成功）
peer_is_p2p_udp(){ # rpc
  # 注意：no-tun 模式下对端条目 ipv4 可能为空，不能按 ipv4 过滤。
  # 只认 cost=p2p 且 tunnel_proto=udp，且排除 Local 自己。
  ip netns exec cli-a "$ET_CLI" -p "$1" -o json peer list 2>/dev/null | python3 -c '
import json,sys
try: peers=json.load(sys.stdin)
except Exception: sys.exit(1)
if isinstance(peers,dict): peers=peers.get("peers") or []
for p in peers if isinstance(peers,list) else []:
    cost=str(p.get("cost","")).lower()
    proto=str(p.get("tunnel_proto") or "").lower()
    if cost=="local": continue
    if "p2p" in cost and proto=="udp":
        label = p.get("ipv4") or p.get("id")
        print(label, "p2p/udp"); sys.exit(0)
sys.exit(1)
'
}

peer_is_reachable(){ # rpc，任意 tunnel 类型都算（同 LAN 用）
  # 同样不能按 ipv4 过滤（no-tun 下对端 ipv4 为空）。
  ip netns exec cli-a "$ET_CLI" -p "$1" -o json peer list 2>/dev/null | python3 -c '
import json,sys
try: peers=json.load(sys.stdin)
except Exception: sys.exit(1)
if isinstance(peers,dict): peers=peers.get("peers") or []
for p in peers if isinstance(peers,list) else []:
    cost=str(p.get("cost","")).lower()
    proto=str(p.get("tunnel_proto") or "").lower()
    if cost=="local": continue
    if cost and proto not in ("","-"):
        label = p.get("ipv4") or p.get("id")
        print(label, cost + "/" + proto); sys.exit(0)
sys.exit(1)
'
}

wait_for(){ # 判定函数 rpc 秒数 标签
  local fn=$1 rpc=$2 secs=$3 label=$4
  local waited=0
  while [ "$waited" -lt "$secs" ]; do
    if out=$("$fn" "$rpc" 2>/dev/null); then
      ok "$label 打通（${waited}s）: $out"; return 0
    fi
    sleep 2; waited=$((waited+2))
  done
  bad "$label 未打通（超时 ${secs}s）"; return 1
}

cmd_verify(){
  local kind=${1:-cone}
  setup_nat "$kind" "$kind" || return 1
  start_stun
  for p in 9001 9002; do
    ip netns exec srv python3 - "$p" <<'PY' > "$LAB/r$p.txt" 2>&1 &
import socket,sys
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(("0.0.0.0",int(sys.argv[1]))); s.settimeout(8)
try: d,a=s.recvfrom(64); print(f"port={a[1]}")
except Exception: print("TIMEOUT")
PY
  done
  sleep 1.2
  ip netns exec cli-a python3 - <<'PY'
import socket
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(("10.211.11.2",5000))
s.sendto(b"x",("100.70.0.2",9001)); s.sendto(b"y",("100.70.0.4",9002))
PY
  sleep 2
  local p1 p2
  p1=$(grep -o 'port=[0-9]*' "$LAB/r9001.txt" 2>/dev/null|cut -d= -f2)
  p2=$(grep -o 'port=[0-9]*' "$LAB/r9002.txt" 2>/dev/null|cut -d= -f2)
  echo "=== NAT=$kind ==="
  echo "  目的:9001 源端口=${p1:-超时}   目的:9002 源端口=${p2:-超时}"
  if [ -n "${p1:-}" ] && [ -n "${p2:-}" ]; then
    [ "$p1" = "$p2" ] && ok "EIM 锥形（同端口 $p1）" || ok "APDM 对称（$p1 vs $p2）"
  else warn "有目的未收到"; fi
  cleanup
}

cmd_p2p(){
  local A=${1:-cone} B=${2:-symmetric} R=${3:-$CONNECT_TIMEOUT}
  setup_nat "$A" "$B" || return 1
  start_stun
  start_rendezvous
  log "A=$A  B=$B  punch=$PUNCH"
  start_nodes_nat
  wait_for peer_is_p2p_udp "$RPC_A" "$R" "A=$A ↔ B=$B"
  local rc=$?
  echo "  日志: $LAB/"
  return $rc
}

cmd_same_lan(){
  local R=${1:-$CONNECT_TIMEOUT}
  setup_same_lan || return 1
  start_rendezvous
  log "同 LAN（无 NAT）：验证 Host 候选直连"
  start_nodes_lan
  wait_for peer_is_reachable "$RPC_A" "$R" "同 LAN 直连"
  local rc=$?
  echo "  对端地址:"
  ip netns exec cli-a "$ET_CLI" -p "$RPC_A" -o json peer list 2>/dev/null \
    | python3 -c 'import json,sys
try: d=json.load(sys.stdin)
except Exception: sys.exit(0)
for p in (d if isinstance(d,list) else []):
    if p.get("ipv4"): print(f"    {p[\"ipv4\"]:16} cost={p.get(\"cost\")} proto={p.get(\"tunnel_proto\")}")' 2>/dev/null
  echo "  日志: $LAB/"
  return $rc
}

cmd_candidates(){
  local A=${1:-cone} B=${2:-symmetric}
  setup_nat "$A" "$B" || return 1
  start_stun; start_rendezvous
  log "采集候选（Host / ServerReflexive / Relay）"
  start_nodes_nat
  sleep 20
  echo "=== cli-a 的本地接口（Host 候选来源）==="
  ip netns exec cli-a ip -4 -o addr show | awk '{print "   ", $2, $4}'
  echo "=== cli-a 的 STUN 映射（ServerReflexive）==="
  grep -oE "stun_mapped_addr=[0-9.:]+" "$LAB/a.log" 2>/dev/null | sort -u | head -5 | sed 's/^/    /'
  echo "=== cli-a 对端的候选（从 OSPF route 取）==="
  grep -oE 'ipv4_addr: Some\(10\.126\.126\.[0-9]+\)' "$LAB/a.log" 2>/dev/null | sort -u | head | sed 's/^/    /'
  echo "  日志: $LAB/"
}

cmd_matrix(){
  local R=${1:-$CONNECT_TIMEOUT}
  local pass=0 fail=0 failed=""
  for pair in "cone cone" "cone symmetric" "symmetric symmetric" "easysym easysym"; do
    set -- $pair
    echo; log "════ $1 ↔ $2 ════"
    if cmd_p2p "$1" "$2" "$R"; then pass=$((pass+1)); else fail=$((fail+1)); failed="$failed $1↔$2"; fi
    cleanup
  done
  echo
  log "════ 汇总 ════"
  echo "  通过 $pass / 失败 $fail"
  [ -n "$failed" ] && echo "  失败:$failed"
  [ "$fail" -eq 0 ]
}

case "${1:-}" in
  verify)     cmd_verify "${2:-cone}" ;;
  p2p)        cmd_p2p "${2:-cone}" "${3:-symmetric}" "${4:-$CONNECT_TIMEOUT}" ;;
  same-lan)   cmd_same_lan "${2:-$CONNECT_TIMEOUT}" ;;
  candidates) cmd_candidates "${2:-cone}" "${3:-symmetric}" ;;
  matrix)     cmd_matrix "${2:-$CONNECT_TIMEOUT}" ;;
  cleanup)    cleanup; ok cleaned ;;
  *) sed -n '2,34p' "$0" ;;
esac
