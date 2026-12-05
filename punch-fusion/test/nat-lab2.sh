#!/usr/bin/env bash
# ============================================================================
# EasyTier NAT 环境验板 v2 · 每侧独立 NAT 命名空间（真隔离）
#
# 拓扑（每侧一个独立 NAT 命名空间，独立 conntrack、独立公网 IP）：
#
#   cli-A ──veth── natA ══veth══ srv ══veth══ natB ──veth── cli-B
#   (10.211.11.2)  (100.70.1.1/100.72.1.1)      (100.71.1.1/100.72.1.2)  (10.212.12.2)
#                    ↑ MASQUERADE 在这里          ↑ MASQUERADE 在这里
#
#   关键：natA / natB 是**两个独立的 netns**，各自有独立 conntrack 表。
#   这正是"两个不同运营商 NAT"的准确模型。
#
# 用法（root）：
#   ./nat-lab2.sh verify <cone|symmetric>     # 验证 NAT 类型
#   ./nat-lab2.sh p2p <A> <B> [轮数]           # 双端 EasyTier 实测
#   ./nat-lab2.sh matrix [轮数]
#   ./nat-lab2.sh cleanup
# ============================================================================
set -uo pipefail
LAB=/tmp/opencode/nat-lab2
ET_DIR="${ET_DIR:-/home/zxf/gitlabREPO/0_personnal_repos/EasyTier/target/release}"
ET_CORE="$ET_DIR/easytier-core"; ET_CLI="$ET_DIR/easytier-cli"
PUNCH="${PUNCH_INTENSITY:-aggressive}"
NET_NAME="${NET_NAME:-natlab2}"
NET_SECRET="${NET_SECRET:-natlab2-secret-0123456789}"
C_G=$'\e[32m'; C_R=$'\e[31m'; C_C=$'\e[36m'; C_Y=$'\e[33m'; C_0=$'\e[0m'
log(){ echo "${C_C}[nat-lab]${C_0} $*"; }
ok(){  echo "${C_G}[  OK  ]${C_0} $*"; }
bad(){ echo "${C_R}[ FAIL ]${C_0} $*"; }
warn(){ echo "${C_Y}[ warn ]${C_0} $*"; }

cleanup(){
  for n in cli-a cli-b nat-a nat-b srv; do ip netns del "$n" >/dev/null 2>&1 || true; done
  rm -f /var/run/netns/* 2>/dev/null || true
  pkill -f "easytier-core.*$NET_NAME" >/dev/null 2>&1 || true
  rm -rf "$LAB"; }

# 建一条 veth，两端分别放进两个 ns，并配地址
veth() { # $1=ns1 $2=ns2 $3=ip1/prefix $4=ip2/prefix
  local n1=$1 n2=$2 a1=$3 a2=$4
  local v="v$(printf '%04x%04x' $RANDOM $RANDOM)"
  ip link add "$v" type veth peer name "${v}p"
  ip link set "$v"  netns "$n1"; ip link set "${v}p" netns "$n2"
  ip netns exec "$n1" ip addr add "$a1" dev "$v";   ip netns exec "$n1" ip link set "$v" up
  ip netns exec "$n2" ip addr add "$a2" dev "${v}p"; ip netns exec "$n2" ip link set "${v}p" up
}

make_nat() { # $1=名字 $2=类型
  local name=$1 kind=$2
  ip netns add "$name"
  ip netns exec "$name" ip link set lo up
  ip netns exec "$name" sysctl -q -w net.ipv4.ip_forward=1
  ip netns exec "$name" iptables -P FORWARD ACCEPT
  : # NAT 规则在 setup 里按真实出口设备统一添加
}

# 完整装配：srv + nat-a + nat-b + cli-a + cli-b
setup(){
  local A=$1 B=$2
  cleanup; sleep 0.3; cleanup; mkdir -p "$LAB"
  for n in srv nat-a nat-b cli-a cli-b; do
    ip netns add "$n"
    ip netns exec "$n" ip link set lo up
  done
  # NAT 公网侧固定设备名 wan（MASQUERADE -o wan）
  ip netns exec nat-a ip link add wan type dummy; ip netns exec nat-a ip link set wan up
  ip netns exec nat-b ip link add wan type dummy; ip netns exec nat-b ip link set wan up
  make_nat nat-a "$A"; make_nat nat-b "$B"

  # srv ↔ natA: 公网段 100.70.0.0/24
  veth srv nat-a 100.70.0.2/24 100.70.0.1/24
  ip netns exec srv ip addr add 100.70.0.3/24 dev $(ip netns exec srv ip -o -4 addr show | awk '/100.70.0.2/{print $2}')
  # srv ↔ natB: 同一公网段（可互达），但 natB 是独立命名空间 = 独立 conntrack
  veth srv nat-b 100.70.1.2/24 100.70.1.1/24
  ip netns exec srv ip addr add 100.70.1.3/24 dev $(ip netns exec srv ip -o -4 addr show | awk '/100.70.1.2/{print $2}')
  # 让 MASQUERADE 指向真实出口 veth（veth 函数生成的名字不可预测，回读它）
  local wa wb
  wa=$(ip netns exec nat-a ip -o link show | awk -F': ' '$2 !~ /^(lo|wan)/ {print $2}' | cut -d@ -f1 | head -1)
  wb=$(ip netns exec nat-b ip -o link show | awk -F': ' '$2 !~ /^(lo|wan)/ {print $2}' | cut -d@ -f1 | head -1)
  echo "  出口设备: nat-a=$wa  nat-b=$wb"
  for n in nat-a nat-b; do
    local dev extra=""
    if [ "$n" = nat-a ]; then dev=$wa; [ "$A" = symmetric ] || [ "$A" = easysym ] && extra="--random-fully"
    else dev=$wb; [ "$B" = symmetric ] || [ "$B" = easysym ] && extra="--random-fully"; fi
    ip netns exec "$n" iptables -t nat -D POSTROUTING -o wan -j MASQUERADE 2>/dev/null || true
    ip netns exec "$n" iptables -t nat -D POSTROUTING -o wan -j MASQUERADE --random-fully 2>/dev/null || true
    ip netns exec "$n" iptables -t nat -A POSTROUTING -o "$dev" -j MASQUERADE $extra
    ip netns exec "$n" ip link del wan 2>/dev/null || true
  done

  # cli-A ↔ natA: 内网段 10.211.11.0/24
  veth nat-a cli-a 10.211.11.1/24 10.211.11.2/24
  ip netns exec cli-a ip route add default via 10.211.11.1
  # cli-B ↔ natB: 内网段 10.212.12.0/24
  veth nat-b cli-b 10.212.12.1/24 10.212.12.2/24
  ip netns exec cli-b ip route add default via 10.212.12.1

  # srv 回程路由
  ip netns exec srv sysctl -q -w net.ipv4.ip_forward=1
  ip netns exec srv iptables -P FORWARD ACCEPT
  ip netns exec srv ip route add 10.211.11.0/24 via 100.70.0.1 2>/dev/null || true
  ip netns exec srv ip route add 10.212.12.0/24 via 100.70.1.1 2>/dev/null || true
  # srv 要允许两段之间转发（真实公网也是这样）
  ip netns exec srv iptables -P FORWARD ACCEPT
  ip netns exec srv sysctl -q -w net.ipv4.ip_forward=1
}

# 验证：从 cli-a 同一 socket 打 srv 的两个不同 IP
cmd_verify(){
  local kind=${1:-cone}
  setup "$kind" "$kind"
  # srv 加第二个公网 IP
  ip netns exec srv ip addr add 100.70.1.3/24 dev $(ip netns exec srv ip -o link show | awk -F': ' '/v[0-9a-f]+/ {print $2}' | head -1 | cut -d@ -f1)
  echo "=== NAT=$kind（独立命名空间）==="
  for p in 9001 9002; do
    ip netns exec srv python3 - "$p" <<'PY' > "$LAB/r$p.txt" 2>&1 &
import socket,sys
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(("0.0.0.0",int(sys.argv[1]))); s.settimeout(10)
try: d,a=s.recvfrom(64); print(f"port={a[1]} from={a[0]}")
except Exception: print("TIMEOUT")
PY
  done
  sleep 1.5
  # 同一 socket 打两个不同目的 IP
  ip netns exec cli-a python3 - <<'PY'
import socket
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s.bind(("10.211.11.2",5000))
for dst in ("100.70.0.2","100.70.1.2"): s.sendto(b"x",(dst,9001))
s2=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); s2.bind(("10.211.11.2",5001))
for dst in ("100.70.0.2","100.70.1.2"): s2.sendto(b"y",(dst,9002))
PY
  sleep 2
  local p1 p2
  p1=$(grep -o 'port=[0-9]*' "$LAB/r9001.txt" 2>/dev/null|cut -d= -f2)
  p2=$(grep -o 'port=[0-9]*' "$LAB/r9002.txt" 2>/dev/null|cut -d= -f2)
  echo "  9001: ${p1:-超时}   9002: ${p2:-超时}"
  cleanup
}

cmd_p2p(){
  local A=${1:-cone} B=${2:-symmetric} R=${3:-5}
  setup "$A" "$B"
  # 本地 STUN：监听两侧公网地址
  # STUN：每侧一个服务器，带 alt 端口以支持 CHANGE-REQUEST 判型
  ip netns exec srv python3 /home/zxf/gitlabREPO/0_personnal_repos/EasyTier/punch-fusion/test/stun-server.py 100.70.0.2 3478 100.70.0.3 3478 > "$LAB/stun-a.log" 2>&1 &
  ip netns exec srv python3 /home/zxf/gitlabREPO/0_personnal_repos/EasyTier/punch-fusion/test/stun-server.py 100.70.1.2 3478 100.70.1.3 3478 > "$LAB/stun-b.log" 2>&1 &
  sleep 1
  log "A=$A  B=$B  (punch=$PUNCH, 独立 NAT 命名空间)"
  # 会合节点跑在 srv
  ip netns exec srv "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name rendezvous -l udp://100.70.0.2:11010 -l udp://100.70.1.2:11010 --no-tun \
    > "$LAB/rendezvous.log" 2>&1 &
  sleep 2
  ip netns exec cli-a "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-a -p udp://100.70.0.2:11010 -l udp://0.0.0.0:22010 \
    --stun-servers 100.70.0.2:3478 100.70.0.3:3478 --stun-servers-v6 \
    --punch-intensity "$PUNCH" --no-tun --ipv4 10.126.126.1 --disable-upnp > "$LAB/a.log" 2>&1 &
  sleep 3
  ip netns exec cli-b "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-b -p udp://100.70.1.2:11010 -l udp://0.0.0.0:22020 \
    --stun-servers 100.70.1.2:3478 100.70.1.3:3478 --stun-servers-v6 \
    --punch-intensity "$PUNCH" --no-tun --ipv4 10.126.126.2 --disable-upnp > "$LAB/b.log" 2>&1 &
  local hit=0
  for i in $(seq 1 "$R"); do
    sleep 8
    local row; row=$(ip netns exec cli-a "$ET_CLI" peer 2>/dev/null | grep -E "10\.126\.126\.2" | head -1)
    if echo "$row" | grep -q "p2p"; then hit=$((hit+1)); ok "轮 $i: P2P ✅ $(echo "$row"|awk -F'|' '{print $5}')ms"
    elif echo "$row" | grep -qi relay; then warn "轮 $i: relay"
    else warn "轮 $i: 未连通"; fi
  done
  echo "══ A=$A ↔ B=$B  P2P $hit/$R ══"
}

cmd_matrix(){
  local N=${1:-5}
  for pair in "cone cone" "cone symmetric" "symmetric symmetric" "easysym easysym"; do
    set -- $pair
    echo; log "════════ $1 ↔ $2 ════════"
    cmd_p2p "$1" "$2" "$N"
    cleanup
  done
}

case "${1:-}" in
  verify)  cmd_verify "${2:-cone}" ;;
  p2p)     cmd_p2p "${2:-cone}" "${3:-symmetric}" "${4:-5}" ;;
  matrix)  cmd_matrix "${2:-5}" ;;
  cleanup) cleanup; ok "cleaned" ;;
  *) sed -n '2,25p' "$0" ;;
esac
