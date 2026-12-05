#!/usr/bin/env bash
# ============================================================================
# EasyTier NAT 环境验板 v3 · 单一「公网 L2 段」拓扑（正确的打洞模型）
#
#                    ┌──────────── 公网 L2 (bridge br0, 100.70.0.0/24) ───────────┐
#   cli-a(10.211.11.2)─nat-a(100.70.0.1)────br0────srv(100.70.0.2)────br0────nat-b(100.70.0.3)──cli-b(10.212.12.2)
#
#   关键点（决定了打洞能否成功）：
#   1. 两侧 NAT 的公网口在**同一个 L2 段**（真实互联网模型，可互相 ARP）；
#   2. **STUN 与会合都用同一个地址 100.70.0.2** ——
#      RFC 打洞要求双端映射朝向同一目的，否则对端回包无法被 conntrack 反解；
#   3. 两个 NAT 是**独立 netns** → 独立 conntrack 表（这才是「两个不同运营商的 NAT」）。
#
# 用法（root）：
#   ./nat-lab3.sh verify <cone|symmetric|prcone>   # 验证 NAT 类型
#   ./nat-lab3.sh p2p <A> <B> [轮数]                # 双端打洞实测
#   ./nat-lab3.sh matrix [轮数]
#   ./nat-lab3.sh cleanup
# ============================================================================
set -uo pipefail
LAB=/tmp/opencode/nat-lab3
ET_DIR="${ET_DIR:-/home/zxf/gitlabREPO/0_personnal_repos/EasyTier/target/release}"
ET_CORE="$ET_DIR/easytier-core"; ET_CLI="$ET_DIR/easytier-cli"
STUN_PY="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/stun-server.py"
PUNCH="${PUNCH_INTENSITY:-aggressive}"
NET_NAME="${NET_NAME:-natlab3}"
NET_SECRET="${NET_SECRET:-natlab3-secret-0123456789}"
PUB_NET=100.70.0
SRV_IP="$PUB_NET.2"
C_G=$'\e[32m'; C_R=$'\e[31m'; C_C=$'\e[36m'; C_Y=$'\e[33m'; C_0=$'\e[0m'
log(){ echo "${C_C}[nat-lab]${C_0} $*"; }
ok(){  echo "${C_G}[  OK  ]${C_0} $*"; }
bad(){ echo "${C_R}[ FAIL ]${C_0} $*"; }
warn(){ echo "${C_Y}[ warn ]${C_0} $*"; }

cleanup(){
  for n in cli-a cli-b nat-a nat-b srv; do ip netns del "$n" >/dev/null 2>&1 || true; done
  for v in br0 br-sa br-sb br-na br-nb pa na pb nb; do ip link del "$v" >/dev/null 2>&1 || true; done
  rm -f /var/run/netns/* 2>/dev/null || true
  pkill -f "easytier-core.*$NET_NAME" >/dev/null 2>&1 || true
  pkill -f "stun-server.py" >/dev/null 2>&1 || true
  rm -rf "$LAB"
}

veth(){ # ns1 ns2 ip1/prefix ip2/prefix
  local n1=$1 n2=$2 a1=$3 a2=$4
  local v="v$(printf '%04x%04x' $RANDOM $RANDOM)"
  ip link add "$v" type veth peer name "${v}p"
  ip link set "$v" netns "$n1"; ip link set "${v}p" netns "$n2"
  ip netns exec "$n1" ip addr add "$a1" dev "$v";    ip netns exec "$n1" ip link set "$v" up
  ip netns exec "$n2" ip addr add "$a2" dev "${v}p"; ip netns exec "$n2" ip link set "${v}p" up
  echo "${v}p"
}

setup(){
  local A=$1 B=$2
  cleanup; sleep 0.3; cleanup; mkdir -p "$LAB"
  for n in srv nat-a nat-b cli-a cli-b; do
    ip netns add "$n"
    ip netns exec "$n" ip link set lo up
  done
  sysctl -q -w net.ipv4.ip_forward=1
  # 关掉 bridge netfilter，避免桥接流量被 iptables 拦掉
  sysctl -q -w net.bridge.bridge-nf-call-iptables=0 2>/dev/null || true
  sysctl -q -w net.bridge.bridge-nf-call-ip6tables=0 2>/dev/null || true

  # ---- 公网 L2：srv 内建 bridge br0 ----
  ip netns exec srv ip link add br0 type bridge
  ip netns exec srv ip addr add "$SRV_IP/24" dev br0
  ip netns exec srv ip link set br0 up

  # srv <-> nat-a（桥接）
  ip link add br-sa type veth peer name br-na
  ip link set br-sa netns srv; ip link set br-na netns nat-a
  ip netns exec srv ip link set br-sa master br0; ip netns exec srv ip link set br-sa up
  ip netns exec nat-a ip addr add "$PUB_NET.1/24" dev br-na; ip netns exec nat-a ip link set br-na up

  # srv <-> nat-b（桥接）
  ip link add br-sb type veth peer name br-nb
  ip link set br-sb netns srv; ip link set br-nb netns nat-b
  ip netns exec srv ip link set br-sb master br0; ip netns exec srv ip link set br-sb up
  ip netns exec nat-b ip addr add "$PUB_NET.3/24" dev br-nb; ip netns exec nat-b ip link set br-nb up

  # ---- 两侧 NAT 规则 ----
  for pair in "nat-a:$A:br-na" "nat-b:$B:br-nb"; do
    local ns=${pair%%:*}; rest=${pair#*:}; kind=${rest%%:*}; dev=${rest##*:}
    ip netns exec "$ns" sysctl -q -w net.ipv4.ip_forward=1
    ip netns exec "$ns" iptables -P FORWARD ACCEPT
    case "$kind" in
      symmetric|easysym)
        ip netns exec "$ns" iptables -t nat -A POSTROUTING -o "$dev" -j MASQUERADE --random-fully ;;
      prcone)
        ip netns exec "$ns" iptables -t nat -A POSTROUTING -o "$dev" -j MASQUERADE
        # 端口受限：仅允许已建连的回程（conntrack ESTABLISHED）
        ip netns exec "$ns" iptables -A FORWARD -d 10.211.11.0/24 -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
        ip netns exec "$ns" iptables -A FORWARD -d 10.212.12.0/24 -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT ;;
      *)
        ip netns exec "$ns" iptables -t nat -A POSTROUTING -o "$dev" -j MASQUERADE ;;
    esac
  done

  # ---- 内网 ----
  veth nat-a cli-a 10.211.11.1/24 10.211.11.2/24 >/dev/null
  ip netns exec cli-a ip route add default via 10.211.11.1
  veth nat-b cli-b 10.212.12.1/24 10.212.12.2/24 >/dev/null
  ip netns exec cli-b ip route add default via 10.212.12.1

  # ---- 连通性自检 ----
  for c in cli-a cli-b; do
    if ! ip netns exec "$c" ping -c1 -W2 "$SRV_IP" >/dev/null 2>&1; then
      bad "$c → srv($SRV_IP) 不通"; return 1
    fi
  done
  ok "拓扑就绪（A=$A B=$B，公网 $SRV_IP/24 on br0）"
}

cmd_verify(){
  local kind=${1:-cone}
  setup "$kind" "$kind" || return 1
  # 起 STUN（两 socket：同 IP 不同端口，CHANGE-REQUEST 用）
  ip netns exec srv python3 "$STUN_PY" "$SRV_IP" 3478 "$SRV_IP" 3479 > "$LAB/stun.log" 2>&1 &
  sleep 1
  for p in 9001 9002; do
    ip netns exec srv python3 - "$p" <<'PY' > "$LAB/r$p.txt" 2>&1 &
import socket,sys
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(("0.0.0.0",int(sys.argv[1]))); s.settimeout(10)
try: d,a=s.recvfrom(64); print(f"port={a[1]}")
except Exception: print("TIMEOUT")
PY
  done
  sleep 1.5
  # 同一 socket 打两个不同目的（SAME ip, different port → 触发 APDM）
  ip netns exec cli-a python3 - <<'PY'
import socket
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(("10.211.11.2",5000))
s.sendto(b"x",("100.70.0.2",9001)); s.sendto(b"y",("100.70.0.2",9002))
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
  local A=${1:-cone} B=${2:-symmetric} R=${3:-6}
  setup "$A" "$B" || { bad "拓扑构建失败"; return 1; }
  # 同一 STUN 地址（关键！）
  ip netns exec srv python3 "$STUN_PY" "$SRV_IP" 3478 "$SRV_IP" 3479 > "$LAB/stun.log" 2>&1 &
  sleep 1
  # 会合节点
  ip netns exec srv "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name rendezvous -l udp://"$SRV_IP":11010 --no-tun --disable-upnp \
    > "$LAB/rendezvous.log" 2>&1 &
  sleep 2
  local stun_args="--stun-servers $SRV_IP:3478 $SRV_IP:3479 --stun-servers-v6"
  ip netns exec cli-a "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-a -p udp://"$SRV_IP":11010 -l udp://0.0.0.0:22010 \
    $stun_args --punch-intensity "$PUNCH" --no-tun --disable-upnp --ipv4 10.126.126.1 \
    > "$LAB/a.log" 2>&1 &
  sleep 3
  ip netns exec cli-b "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-b -p udp://"$SRV_IP":11010 -l udp://0.0.0.0:22020 \
    $stun_args --punch-intensity "$PUNCH" --no-tun --disable-upnp --ipv4 10.126.126.2 \
    > "$LAB/b.log" 2>&1 &

  log "等待发现 + 打洞（$R 轮 × 8s）"
  local hit=0
  for i in $(seq 1 "$R"); do
    sleep 8
    local row; row=$(ip netns exec cli-a "$ET_CLI" peer 2>/dev/null | grep -E "10\.126\.126\.2" | head -1)
    if echo "$row" | grep -q "p2p"; then
      hit=$((hit+1)); ok "轮 $i: P2P 直连 ✅ $(echo "$row"|awk -F'|' '{gsub(/ /,"",$5);print $5}')ms"
    elif echo "$row" | grep -qi relay; then warn "轮 $i: relay"
    else warn "轮 $i: 未连通"; fi
  done
  echo "────────────────────────────────────────"
  echo " 结果: A=$A ↔ B=$B   P2P $hit/$R"
  grep -oE "negotiated|ConeToCone|SymToSym|SymToCone" "$LAB/a.log" 2>/dev/null | sort -u | head -3
}

cmd_matrix(){
  local N=${1:-6}
  for pair in "cone cone" "cone symmetric" "symmetric symmetric" "easysym easysym"; do
    set -- $pair
    echo; log "════════ $1 ↔ $2 ════════"
    cmd_p2p "$1" "$2" "$N"
    cleanup
  done
}

case "${1:-}" in
  verify)  cmd_verify "${2:-cone}" ;;
  p2p)     cmd_p2p "${2:-cone}" "${3:-symmetric}" "${4:-6}" ;;
  matrix)  cmd_matrix "${2:-6}" ;;
  cleanup) cleanup; ok cleaned ;;
  *) sed -n '2,26p' "$0" ;;
esac
