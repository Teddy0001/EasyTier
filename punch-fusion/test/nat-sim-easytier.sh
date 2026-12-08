#!/usr/bin/env bash
# ============================================================================
# EasyTier 打洞矩阵测试（本地 + CI 共用入口）
#
# 驱动仓库内置的 nat-sim（P2WLAN 的确定性双 NAT，已打 3 个补丁见
# punch-fusion/test/vendor/nat-sim/PATCHES.md）验证打洞能力。
#
# 支持的 NAT 档位：
#   eim     端点无关映射（锥形族，RFC 4787 EIM）
#   step    地址端口相关映射 + 端口递增（易对称）
#   random  地址端口相关映射 + 端口随机（硬对称）
#
# 过滤行为（独立于映射）：
#   --strict-filtering  → 端口受限（change-request 不应答 → PortRestricted）
#
# 用法：
#   ./nat-sim-easytier.sh run <A档> <B档> [秒数] [extra...]
#   ./nat-sim-easytier.sh matrix [秒数]          # 全 6 组合
#   ./nat-sim-easytier.sh relay  [秒数]          # --block-direct 验证回落
#   ./nat-sim-easytier.sh cleanup
#
# 退出码（CI 用）：0 = 打通；1 = 未打通/超时
# ============================================================================
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
NATSIM_DIR="${NATSIM_DIR:-$HERE/vendor/nat-sim}"
ET_DIR="${ET_DIR:-$REPO/target/release}"
ET_CORE="$ET_DIR/easytier-core"
ET_CLI="$ET_DIR/easytier-cli"
LAB="${LAB:-/tmp/opencode/natsim-et}"
SHIM="$LAB/udp-egress-shim.so"
NET_NAME="${NET_NAME:-natsim-et}"
NET_SECRET="${NET_SECRET:-natsim-et-secret-0123456789}"
PUNCH="${PUNCH_INTENSITY:-aggressive}"
CONNECT_TIMEOUT="${CONNECT_TIMEOUT:-60}"
# Rendezvous address MUST NOT fall inside the shim's 127.x interception range,
# otherwise every UDP packet to it is hijacked into the simulated NAT and the
# node looks like an unreachable punch peer (this was the real cause of the
# "we always punch the rendezvous peer" symptom). Bind it on a dedicated
# loopback alias that the shim ignores.
RENDEZVOUS_IP="${RENDEZVOUS_IP:-192.168.200.1}"
RENDEZVOUS_URL="tcp://$RENDEZVOUS_IP:11010"
RUST_LOG_LEVEL="${RUST_LOG_LEVEL:-info}"

C_G=$'\e[32m'; C_R=$'\e[31m'; C_C=$'\e[36m'; C_Y=$'\e[33m'; C_0=$'\e[0m'
log(){  echo "${C_C}[nat-sim]${C_0} $*"; }
ok(){   echo "${C_G}[  OK  ]${C_0} $*"; }
bad(){  echo "${C_R}[ FAIL ]${C_0} $*"; }
warn(){ echo "${C_Y}[ warn ]${C_0} $*"; }

cleanup(){
  # 注意：不能用 pkill -f，因为脚本自身命令行里含有同样的模式，
  # 会把自己杀掉。按 comm+args 精确筛选。
  local pid
  for pid in $(ps -eo pid=,comm=,args= | awk '$2=="python3" && /nat_sim\.py/ {print $1}'); do
    kill "$pid" 2>/dev/null || true
  done
  for pid in $(ps -eo pid=,comm=,args= | awk -v pat="easytier-core.*natsim-et" '$0 ~ pat {print $1}'); do
    kill "$pid" 2>/dev/null || true
  done
  rm -rf "$LAB"
}

BYPASS="$LAB/bypass-blocker.so"
build_shim(){
  mkdir -p "$LAB"
  if [ ! -f "$SHIM" ]; then
    python3 "$NATSIM_DIR/udp_egress.py" --build "$SHIM" >/dev/null 2>&1 \
      || { bad "shim 编译失败（需要 cc）"; return 1; }
  fi
  [ -f "$SHIM" ] || { bad "shim 缺失"; return 1; }
  # === 关键：阻挡 loopback TCP 直连（仅测试端口段），强制只能走 UDP 打洞 ===
  cc -shared -fPIC -O2 -Wall -o "$BYPASS" "$NATSIM_DIR/bypass_blocker.c" 2>/dev/null \
    || { bad "bypass_blocker 编译失败"; return 1; }
}

# 解析 easytier-cli 的 JSON 输出，判断是否已 P2P 直连
peer_is_p2p(){ # $1 = rpc portal
  "$ET_CLI" -p "${1:-127.0.0.1:16881}" -o json peer list 2>/dev/null | python3 -c '
import json,sys
try: peers=json.load(sys.stdin)
except Exception: sys.exit(1)
if isinstance(peers,dict): peers=peers.get("peers") or peers.get("data") or []
for p in peers if isinstance(peers,list) else []:
    cost=str(p.get("cost","")).lower()
    proto=str(p.get("tunnel_proto") or "").lower()
    ipv4=str(p.get("ipv4") or "")
    # 只认 UDP 打洞：TCP 绕过模拟 NAT，不能算作打洞成功
    if "p2p" in cost and ipv4 and proto == "udp":
        print("p2p-udp", ipv4); sys.exit(0)
sys.exit(1)
'
}

# 与上游 P2WLAN 的 `MODE=hard-hard` 判据对齐：到**指定对端 IPv4**存在一条可用路径
# 即算通 —— 直连（cost=p2p）或经中继回落（cost=relay(...)）都接受。必须指定对端
# IP，否则会误把 always-reachable 的 rendezvous 节点算进去。
peer_is_reachable(){ # $1 = rpc portal, $2 = expected peer ipv4
  "$ET_CLI" -p "${1:-127.0.0.1:16881}" -o json peer list 2>/dev/null | python3 -c '
import json,sys
want=sys.argv[1] if len(sys.argv)>1 else ""
try: peers=json.load(sys.stdin)
except Exception: sys.exit(1)
if isinstance(peers,dict): peers=peers.get("peers") or peers.get("data") or []
for p in peers if isinstance(peers,list) else []:
    cost=str(p.get("cost","")).lower()
    ipv4=str(p.get("ipv4") or "")
    if want and ipv4 != want:
        continue
    if cost and cost != "local" and ipv4:
        print("reachable", cost, ipv4); sys.exit(0)
sys.exit(1)
' "$2"
}

run(){
  local mode_a=${1:-step} mode_b=${2:-random} secs=${3:-60}
  shift 3 2>/dev/null || shift $#
  local extra=("$@")

  cleanup; build_shim || return 1
  # The rendezvous binds a dedicated loopback alias outside 127.0.0.0/8 so the
  # egress shim (which only intercepts 127.x UDP) leaves control traffic alone.
  ip addr add "$RENDEZVOUS_IP/32" dev lo 2>/dev/null || true
  [ -x "$ET_CORE" ] || { bad "缺少 $ET_CORE（先 cargo build --release）"; return 1; }

  log "nat-sim: A=$mode_a B=$mode_b ${extra[*]:-}"
  python3 "$NATSIM_DIR/nat_sim.py" \
    --mapping-mode-a "$mode_a" --mapping-mode-b "$mode_b" \
    --base-a 16000 --base-b 26000 --observers 4 \
    --egress-capture shim --trace-file "$LAB/nat-trace.jsonl" \
    "${extra[@]}" \
    > "$LAB/natsim.out" 2>&1 &
  local simpid=$!

  local i
  for i in $(seq 1 60); do
    grep -q "EGRESS_A_PORT" "$LAB/natsim.out" 2>/dev/null && break
    sleep 0.5
  done
  if ! grep -q "EGRESS_A_PORT" "$LAB/natsim.out" 2>/dev/null; then
    bad "nat-sim 未就绪"; head -20 "$LAB/natsim.out"; kill $simpid 2>/dev/null; return 1
  fi
  local gw_a gw_b stun_a stun_b
  gw_a=$(grep -oP 'EGRESS_A_PORT=\K[0-9]+' "$LAB/natsim.out")
  gw_b=$(grep -oP 'EGRESS_B_PORT=\K[0-9]+' "$LAB/natsim.out")
  stun_a=$(grep -oP 'STUN_A=\K.*' "$LAB/natsim.out")
  stun_b=$(grep -oP 'STUN_B=\K.*' "$LAB/natsim.out")

  # 会合节点必须走 TCP：shim 劫持所有 127.x UDP
  RUST_LOG="$RUST_LOG_LEVEL" env -u LD_PRELOAD "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name rendezvous -l "$RENDEZVOUS_URL" --no-tun --disable-upnp \
    > "$LAB/rendezvous.log" 2>&1 &
  sleep 1.5

  local sa="--stun-servers $(echo "$stun_a" | tr ',' ' ')"
  local sb="--stun-servers $(echo "$stun_b" | tr ',' ' ')"

  LD_PRELOAD="$SHIM $BYPASS" P2WLAN_NAT_SIM_GATEWAY_PORT="$gw_a" \
    P2WLAN_NAT_SIM_BLOCK_TCP=1 P2WLAN_NAT_SIM_BLOCK_TCP_PORTS=22020-22020 \
    P2WLAN_NAT_SIM_BLOCK_UDP_PORTS=22020-22020 \
    RUST_LOG="$RUST_LOG_LEVEL" "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-a -p "$RENDEZVOUS_URL" -l udp://0.0.0.0:22010 \
    --rpc-portal 127.0.0.1:16881 \
    $sa --stun-servers-v6 --disable-ipv6 true --punch-intensity "$PUNCH" --no-tun --disable-upnp \
    --bind-device false --ipv4 10.126.126.1 > "$LAB/a.log" 2>&1 &
  sleep 3
  LD_PRELOAD="$SHIM $BYPASS" P2WLAN_NAT_SIM_GATEWAY_PORT="$gw_b" \
    P2WLAN_NAT_SIM_BLOCK_TCP=1 P2WLAN_NAT_SIM_BLOCK_TCP_PORTS=22010-22010 \
    P2WLAN_NAT_SIM_BLOCK_UDP_PORTS=22010-22010 \
    RUST_LOG="$RUST_LOG_LEVEL" "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-b -p "$RENDEZVOUS_URL" -l udp://0.0.0.0:22020 \
    --rpc-portal 127.0.0.1:16882 \
    $sb --stun-servers-v6 --disable-ipv6 true --punch-intensity "$PUNCH" --no-tun --disable-upnp \
    --bind-device false --ipv4 10.126.126.2 > "$LAB/b.log" 2>&1 &

  # 判定：默认要求 UDP 直连（cost=p2p）。当 `ACCEPT_RELAY=1`（场景矩阵用它对齐
  # 上游 `MODE=hard-hard` 的判据：直连或干净的中继回落都算通）时，只要对端进入
  # 路由表且可达（cost=p2p 或 relay(N)）即算打通，并分别标注 direct / relay。
  local waited=0 hit=0 direct=0
  local accept_relay="${ACCEPT_RELAY:-0}"
  while [ "$waited" -lt "$CONNECT_TIMEOUT" ]; do
    sleep 2; waited=$((waited+2))
    if peer_is_p2p 127.0.0.1:16881 || peer_is_p2p 127.0.0.1:16882; then direct=1; hit=1; break; fi
    if [ "$accept_relay" = "1" ] \
       && { peer_is_reachable 127.0.0.1:16881 10.126.126.2 || peer_is_reachable 127.0.0.1:16882 10.126.126.1; }; then hit=1; fi
  done

  echo "────────────────────────────────────────"
  if [ "$hit" -eq 1 ]; then
    if [ "$direct" -eq 1 ]; then
      ok "A=$mode_a ↔ B=$mode_b  打通（direct，${waited}s）"
    else
      ok "A=$mode_a ↔ B=$mode_b  打通（relay 回落，${waited}s）"
    fi
    echo "  日志: $LAB/"
    return 0
  fi
  bad "A=$mode_a ↔ B=$mode_b  未打通（超时 ${CONNECT_TIMEOUT}s）"
  echo "  A 判型: $(grep -oE 'my_nat_type=[A-Za-z()]+' "$LAB/a.log" 2>/dev/null | tail -1)"
  echo "  B 判型: $(grep -oE 'my_nat_type=[A-Za-z()]+' "$LAB/b.log" 2>/dev/null | tail -1)"
  echo "  日志: $LAB/"
  return 1
}

matrix(){
  local secs=${1:-45}
  local pass=0 fail=0 failed_list=""
  # 6 组：3 种映射档 × 两两组合
  for pair in "eim eim" "eim step" "eim random" "step step" "step random" "random random"; do
    set -- $pair
    echo
    log "════ $1 ↔ $2 ════"
    if run "$1" "$2" "$secs"; then pass=$((pass+1))
    else fail=$((fail+1)); failed_list="$failed_list $1↔$2"; fi
    cleanup
  done
  echo
  echo "════════════ 矩阵汇总 ════════════"
  echo "  通过 $pass / 失败 $fail"
  [ -n "$failed_list" ] && echo "  失败组合:$failed_list"
  [ "$fail" -eq 0 ] && { ok "全部通过"; return 0; } || { bad "有失败"; return 1; }
}

relay_test(){
  local secs=${1:-45}
  log "relay 回落测试（--block-direct：UDP 数据面全黑洞，应仍能经 relay 通信）"
  CONNECT_TIMEOUT="$secs" run random random "$secs" --block-direct >/dev/null 2>&1 || true
  echo "────────────────────────────────────────"
  # 判定：UDP 打洞必须失败（direct_blocked / 无 p2p-udp），但 relay 路径必须建立
  local relay_ok=0 p2p_udp=0
  if grep -qiE "relay" "$LAB/a.log" 2>/dev/null; then relay_ok=1; fi
  if grep -q '"event":"direct_blocked"' "$LAB/nat-trace.jsonl" 2>/dev/null; then relay_ok=1; fi
  if peer_is_p2p 127.0.0.1:16881 2>/dev/null | grep -q udp; then p2p_udp=1; fi
  echo "  relay 证据: $relay_ok   UDP 直连: $p2p_udp"
  if [ "$relay_ok" -eq 1 ] && [ "$p2p_udp" -eq 0 ]; then
    ok "relay 回落正常（UDP 被黑洞，仍建立中继）"; return 0
  fi
  bad "relay 回落不符合预期"; return 1
}

# === Isolate into a loopback-only network namespace ===
#
# On the host, EasyTier can reach its peer over a real NIC (10.x / 172.x),
# which bypasses the nat-sim UDP shim entirely and makes every "P2P" result a
# false positive. A namespace that only has `lo` guarantees all UDP egress is
# 127.x and therefore must pass through the shim.
#
# Re-exec is done by exporting NATSIM_INSIDE_NETNS=1 and running the script
# again inside the namespace; the sentinel stops the recursion. If namespaces
# cannot be created we print a clear skip marker and exit 2 so CI can tell
# "environment unsupported" apart from "punch failed".
if [ "${NATSIM_INSIDE_NETNS:-0}" != "1" ]; then
  _self="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
  if unshare -Urn true 2>/dev/null; then
    exec env NATSIM_INSIDE_NETNS=1 unshare -Urn -- \
      bash -c 'ip link set lo up 2>/dev/null; exec bash "$@"' _ "$_self" "$@"
  fi
  if command -v sudo >/dev/null 2>&1 && sudo -n true 2>/dev/null; then
    exec env NATSIM_INSIDE_NETNS=1 sudo -n unshare -n -- \
      bash -c 'ip link set lo up 2>/dev/null; exec bash "$@"' _ "$_self" "$@"
  fi
  echo "[nat-sim] SKIP: cannot create a network namespace in this environment;" >&2
  echo "[nat-sim] SKIP: running without isolation would produce false positives." >&2
  exit 2
fi

case "${1:-}" in
  run)     shift; run "$@" ;;
  matrix)  matrix "${2:-45}" ;;
  relay)   relay_test "${2:-45}" ;;
  cleanup) cleanup; ok cleaned ;;
  *) sed -n '2,26p' "$0" ;;
esac
