#!/usr/bin/env bash
# ============================================================================
# EasyTier NAT 环境验板 · 可复用回归工具
#
# 拓扑（每侧独立）：
#   cli-A(10.211.11.2) -- natA(10.211.11.1 | 100.64.11.1) -- srv(100.64.11.2)
#   cli-B(10.212.12.2) -- natB(10.212.12.1 | 100.64.12.1) -- srv(100.64.12.2)
#   srv 同时持有 100.64.11.2 与 100.64.12.2（/14 同网段），充当"公网+会合"
#
# 用法（root）：
#   ./nat-lab.sh verify <cone|symmetric>   # 验证该 NAT 类型是否为 EIM/APDM
#   ./nat-lab.sh p2p <A> <B> [轮数]         # 双端 EasyTier 穿 NAT 实测
#   ./nat-lab.sh matrix [轮数]
#   ./nat-lab.sh cleanup
# ============================================================================
set -uo pipefail
LAB=/tmp/opencode/nat-lab
_LAB_REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ET_DIR:-$_LAB_REPO/target/release}"
ET_CORE="${ET_CORE:-$ET_DIR/easytier-core}"
ET_CLI="${ET_CLI:-$ET_DIR/easytier-cli}"
PUNCH="${PUNCH_INTENSITY:-aggressive}"
NET_NAME="${NET_NAME:-natlab}"
NET_SECRET="${NET_SECRET:-natlab-secret-0123456789}"
C_G=$'\e[32m'; C_R=$'\e[31m'; C_C=$'\e[36m'; C_Y=$'\e[33m'; C_0=$'\e[0m'
log(){ echo "${C_C}[nat-lab]${C_0} $*"; }
ok(){  echo "${C_G}[  OK  ]${C_0} $*"; }
bad(){ echo "${C_R}[ FAIL ]${C_0} $*"; }
warn(){ echo "${C_Y}[ warn ]${C_0} $*"; }

cleanup(){
  for n in cli-a cli-b srv; do ip netns del "$n" >/dev/null 2>&1 || true; done
  for v in h0 na nb pa pb; do ip link del "$v" >/dev/null 2>&1 || true; done
  # 清掉本工具加的 NAT/FORWARD 规则
  while iptables -t nat -D POSTROUTING -s 10.211.11.0/24 -o h0 -j MASQUERADE --random-fully 2>/dev/null; do :; done
  while iptables -t nat -D POSTROUTING -s 10.211.11.0/24 -o h0 -j MASQUERADE 2>/dev/null; do :; done
  while iptables -t nat -D POSTROUTING -s 10.212.12.0/24 -o h0 -j MASQUERADE --random-fully 2>/dev/null; do :; done
  while iptables -t nat -D POSTROUTING -s 10.212.12.0/24 -o h0 -j MASQUERADE 2>/dev/null; do :; done
  for s in 10.211.11.0/24 10.212.12.0/24; do
    while iptables -D FORWARD -s $s -o h0 -j ACCEPT 2>/dev/null; do :; done
    while iptables -D FORWARD -d $s -i h0 -j ACCEPT 2>/dev/null; do :; done
  done
  pkill -f "easytier-core.*$NET_NAME" >/dev/null 2>&1 || true
  rm -rf "$LAB"; }

# 每侧 = 一个 cli ns + sess 内的一对 veth，NAT 规则落在宿主/父 ns 上
# 用 unshare 的独立 nat ns 太复杂；改用：cli ns 的出向由「宿主 ns」转发+MASQUERADE
# 但 cli ns 与 srv ns 之间必须经过一个共同的转发者 = 宿主 ns
setup(){
  local A=$1 B=$2
  cleanup; mkdir -p "$LAB"
  ip netns add srv
  ip netns add cli-a
  ip netns add cli-b
  ip netns exec srv ip link set lo up
  ip netns exec cli-a ip link set lo up
  ip netns exec cli-b ip link set lo up
  sysctl -q -w net.ipv4.ip_forward=1
  iptables -P FORWARD ACCEPT

  # --- 公网侧：srv 只连一根 veth 到宿主，宿主持有公网段 ---
  ip link add s0 type veth peer name h0
  ip link set s0 netns srv
  ip addr add 172.31.0.1/16 dev h0; ip link set h0 up
  ip netns exec srv ip addr add 172.31.0.2/16 dev s0
  ip netns exec srv ip link set s0 up
  ip netns exec srv ip route add default via 172.31.0.1

  # --- A 侧 ---
  ip link add pa type veth peer name na
  ip link set pa netns cli-a
  ip netns exec cli-a ip addr add 10.211.11.2/24 dev pa
  ip netns exec cli-a ip link set pa up
  ip netns exec cli-a ip route add default via 10.211.11.1
  ip addr add 10.211.11.1/24 dev na; ip link set na up
  iptables -t nat -A POSTROUTING -s 10.211.11.0/24 -o h0 -j MASQUERADE $EXTRA_A
  iptables -A FORWARD -s 10.211.11.0/24 -o h0 -j ACCEPT
  iptables -A FORWARD -d 10.211.11.0/24 -i h0 -j ACCEPT

  # --- B 侧 ---
  ip link add pb type veth peer name nb
  ip link set pb netns cli-b
  ip netns exec cli-b ip addr add 10.212.12.2/24 dev pb
  ip netns exec cli-b ip link set pb up
  ip netns exec cli-b ip route add default via 10.212.12.1
  ip addr add 10.212.12.1/24 dev nb; ip link set nb up
  iptables -t nat -A POSTROUTING -s 10.212.12.0/24 -o h0 -j MASQUERADE $EXTRA_B
  iptables -A FORWARD -s 10.212.12.0/24 -o h0 -j ACCEPT
  iptables -A FORWARD -d 10.212.12.0/24 -i h0 -j ACCEPT
}

setextra(){ local e=""; [ "$1" = symmetric ] && e="--random-fully"; echo "$e"; }

cmd_verify(){
  local kind=${1:-cone}
  EXTRA_A=$(setextra "$kind"); EXTRA_B=$(setextra "$kind")
  # shellcheck disable=SC2086
  setup a b
  echo "=== NAT=$kind ==="
  # srv 上两个收端，同一公网 IP 不同端口；关键看同一 socket 对两个"目的"的映射
  # 用同一 IP 不同端口即可触发 APDM（conntrack 以 (sip,sport,dip,dport) 为键）
  for p in 9001 9002; do
    ip netns exec srv python3 - "$p" <<'PY' > "$LAB/r$p.txt" 2>&1 &
import socket,sys
p=int(sys.argv[1])
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(("172.31.0.2",p)); s.settimeout(10)
try: d,a=s.recvfrom(64); print(f"port={a[1]}")
except Exception: print("TIMEOUT")
PY
  done
  sleep 1.5
  ip netns exec cli-a python3 - <<'PY'
import socket
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(("10.211.11.2",5000))
for p in (9001,9002): s.sendto(b"x",("172.31.0.2",p))
PY
  sleep 2
  local p1 p2
  p1=$(grep -o 'port=[0-9]*' "$LAB/r9001.txt" 2>/dev/null|cut -d= -f2)
  p2=$(grep -o 'port=[0-9]*' "$LAB/r9002.txt" 2>/dev/null|cut -d= -f2)
  echo "  目的:9001 源端口=${p1:-超时}   目的:9002 源端口=${p2:-超时}"
  if [ -n "${p1:-}" ] && [ -n "${p2:-}" ]; then
    [ "$p1" = "$p2" ] && ok "EIM 锥形（两目的同端口 $p1）" || ok "APDM 对称（$p1 vs $p2 不同端口）"
  else warn "有目的未收到"; fi
  cleanup
}

cmd_p2p(){
  local A=${1:-cone} B=${2:-symmetric} R=${3:-8}
  EXTRA_A=$(setextra "$A"); EXTRA_B=$(setextra "$B")
  setup a b
  log "A=$A  B=$B  (punch=$PUNCH)"
  ip netns exec srv "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name rendezvous -l udp://172.31.0.2:11010 -l tcp://172.31.0.2:11010 --no-tun \
    > "$LAB/rendezvous.log" 2>&1 &
  sleep 2
  ip netns exec cli-a "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-a -p udp://172.31.0.2:11010 -l udp://0.0.0.0:22010 \
    --punch-intensity "$PUNCH" --no-tun --ipv4 10.126.126.1 > "$LAB/a.log" 2>&1 &
  sleep 3
  ip netns exec cli-b "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-b -p udp://172.31.0.2:11010 -l udp://0.0.0.0:22020 \
    --punch-intensity "$PUNCH" --no-tun --ipv4 10.126.126.2 > "$LAB/b.log" 2>&1 &
  local hit=0
  for i in $(seq 1 "$R"); do
    sleep 8
    # 用 easytier-cli 读真实 peer 状态：cost=p2p 且 tunnel=udp 即打洞直连成功
    local row
    row=$(ip netns exec cli-a "$ET_CLI" peer 2>/dev/null | grep -E "10\.126\.126\.2" | head -1)
    if echo "$row" | grep -q "p2p"; then
      hit=$((hit+1)); ok "轮 $i: P2P 直连 ✅  $row"
    elif echo "$row" | grep -qi "relay"; then
      warn "轮 $i: 仅 relay"
    else
      warn "轮 $i: 未连通"
    fi
  done
  echo "══ A=$A ↔ B=$B  P2P 命中 $hit/$R ══  日志: $LAB/"
}

case "${1:-}" in
  verify)  cmd_verify "${2:-cone}" ;;
  p2p)     cmd_p2p "${2:-cone}" "${3:-symmetric}" "${4:-8}" ;;
  cleanup) cleanup ;;
  *) sed -n '2,25p' "$0" ;;
esac
