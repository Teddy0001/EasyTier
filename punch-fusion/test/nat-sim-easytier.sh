#!/usr/bin/env bash
# ============================================================================
# 用 P2WLAN 的 nat-sim 跑 EasyTier 打洞测试（方案 B）
#
# 原理：
#   nat_sim.py 提供两个「用户态 NAT」+ 每侧 4 个 STUN observer，全部在 127.0.0.1。
#   udp_egress_shim.so（LD_PRELOAD）拦截 sendto/sendmsg，把 EasyTier 的每个
#   UDP 出站包投递到对应 NAT 的 gateway；NAT 分配公网映射后再转发。
#   这样 EasyTier 无需知道 NAT 存在。
#
# 用法（root 或普通用户都可，脚本自动 sudo）：
#   ./nat-sim-easytier.sh run <A模式> <B模式> [秒数]
#       A/B模式: step(易对称) | random(硬对称)
#   ./nat-sim-easytier.sh matrix [秒数]
#
# 例：
#   ./nat-sim-easytier.sh run random random 60    # 硬对称 ↔ 硬对称
#   ./nat-sim-easytier.sh run step   random 60    # 易对称 ↔ 硬对称
# ============================================================================
set -uo pipefail
NATSIM_DIR="${NATSIM_DIR:-/home/zxf/gitlabREPO/0_personnal_repos/p2wlan/scripts/nat-sim}"
ET_DIR="${ET_DIR:-/home/zxf/gitlabREPO/0_personnal_repos/EasyTier/target/release}"
ET_CORE="$ET_DIR/easytier-core"
ET_CLI="$ET_DIR/easytier-cli"
LAB=/tmp/opencode/natsim-et
SHIM="$LAB/udp-egress-shim.so"
NET_NAME="${NET_NAME:-natsim-et}"
NET_SECRET="${NET_SECRET:-natsim-et-secret-0123456789}"
PUNCH="${PUNCH_INTENSITY:-aggressive}"
C_G=$'\e[32m'; C_R=$'\e[31m'; C_C=$'\e[36m'; C_Y=$'\e[33m'; C_0=$'\e[0m'
log(){ echo "${C_C}[natsim-et]${C_0} $*"; }
ok(){  echo "${C_G}[  OK  ]${C_0} $*"; }
bad(){ echo "${C_R}[ FAIL ]${C_0} $*"; }
warn(){ echo "${C_Y}[ warn ]${C_0} $*"; }

cleanup(){
  pkill -f "nat_sim.py" >/dev/null 2>&1 || true
  pkill -f "easytier-core.*$NET_NAME" >/dev/null 2>&1 || true
  rm -rf "$LAB"
}

build_shim(){
  mkdir -p "$LAB"
  if [ ! -f "$SHIM" ]; then
    python3 "$NATSIM_DIR/udp_egress.py" --build "$SHIM" >/dev/null 2>&1
  fi
  [ -f "$SHIM" ] && ok "shim: $SHIM" || { bad "shim 编译失败"; return 1; }
}

run(){
  local mode_a=${1:-step} mode_b=${2:-random} secs=${3:-60}
  cleanup; build_shim || return 1
  log "启动 nat-sim (A=$mode_a B=$mode_b)"
  python3 "$NATSIM_DIR/nat_sim.py" \
    --mapping-mode-a "$mode_a" --mapping-mode-b "$mode_b" \
    --base-a 16000 --base-b 26000 --observers 4 \
    --egress-capture shim \
    --trace-file "$LAB/nat-trace.jsonl" \
    > "$LAB/natsim.out" 2>&1 &
  local simpid=$!

  # 等端点就绪（最多 20s）
  local i
  for i in $(seq 1 40); do
    grep -q "EGRESS_A_PORT" "$LAB/natsim.out" 2>/dev/null && break
    sleep 0.5
  done
  if ! grep -q "EGRESS_A_PORT" "$LAB/natsim.out" 2>/dev/null; then
    bad "nat-sim 未就绪"; cat "$LAB/natsim.out" | head -20; kill $simpid 2>/dev/null; return 1
  fi
  local gw_a gw_b stun_a stun_b
  gw_a=$(grep -oP 'EGRESS_A_PORT=\K[0-9]+' "$LAB/natsim.out")
  gw_b=$(grep -oP 'EGRESS_B_PORT=\K[0-9]+' "$LAB/natsim.out")
  stun_a=$(grep -oP 'STUN_A=\K.*' "$LAB/natsim.out")
  stun_b=$(grep -oP 'STUN_B=\K.*' "$LAB/natsim.out")
  log "gateway A=$gw_a B=$gw_b"
  log "STUN A=[$stun_a]"

  # 会合节点：直接跑在宿主 127.0.0.1（不经 NAT，符合 P2WLAN 的 control-plane bypass 设计）
  log "启动会合节点 127.0.0.1:11010"
  env -u LD_PRELOAD "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name rendezvous -l tcp://127.0.0.1:11010 --no-tun --disable-upnp --bind-device false \
    > "$LAB/rendezvous.log" 2>&1 &
  sleep 2

  # 两个 EasyTier 实例，各注入自己那侧的 shim + STUN
  local stun_args_a="--stun-servers $(echo "$stun_a" | tr ',' ' ')"
  local stun_args_b="--stun-servers $(echo "$stun_b" | tr ',' ' ')"

  log "启动 A（shim gateway=$gw_a）"
  LD_PRELOAD="$SHIM" P2WLAN_NAT_SIM_GATEWAY_PORT="$gw_a" \
    "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-a -p tcp://127.0.0.1:11010 -l udp://0.0.0.0:22010 \
    $stun_args_a --stun-servers-v6 --punch-intensity "$PUNCH" --no-tun --disable-upnp --bind-device false \
    --ipv4 10.126.126.1 > "$LAB/a.log" 2>&1 &
  sleep 4
  log "启动 B（shim gateway=$gw_b）"
  LD_PRELOAD="$SHIM" P2WLAN_NAT_SIM_GATEWAY_PORT="$gw_b" \
    "$ET_CORE" --network-name "$NET_NAME" --network-secret "$NET_SECRET" \
    --instance-name node-b -p tcp://127.0.0.1:11010 -l udp://0.0.0.0:22020 \
    $stun_args_b --stun-servers-v6 --punch-intensity "$PUNCH" --no-tun --disable-upnp --bind-device false \
    --ipv4 10.126.126.2 > "$LAB/b.log" 2>&1 &

  log "观测 $secs 秒（每 10s 采样）"
  local hit=0 rounds=$((secs/10)) n=0
  for i in $(seq 1 "$rounds"); do
    sleep 10; n=$((n+1))
    local row; row=$("$ET_CLI" -p 127.0.0.1:15888 peer 2>/dev/null | grep -E "10\.126\.126\.2" | head -1)
    if [ -z "$row" ]; then
      # A 的 rpc 在宿主（未经 NAT），直接查
      row=$(env -u LD_PRELOAD "$ET_CLI" peer 2>/dev/null | grep -E "10\.126\.126\.2" | head -1)
    fi
    if echo "$row" | grep -q "p2p"; then hit=$((hit+1)); ok "采样 $n: P2P ✅"
    elif echo "$row" | grep -qi relay; then warn "采样 $n: relay"
    else warn "采样 $n: 未连通"; fi
  done
  echo "──────────────────────────────────────"
  echo " 结果: A=$mode_a ↔ B=$mode_b   P2P $hit/$n"
  echo " 日志: $LAB/{a,b,rendezvous}.log"
  echo " NAT trace: $LAB/nat-trace.jsonl"
}

matrix(){
  local secs=${1:-60}
  for pair in "step step" "step random" "random random"; do
    set -- $pair
    echo; log "════ $1 ↔ $2 ════"
    run "$1" "$2" "$secs"
    cleanup
  done
}

case "${1:-}" in
  run)    run "${2:-step}" "${3:-random}" "${4:-60}" ;;
  matrix) matrix "${2:-60}" ;;
  cleanup) cleanup; ok cleaned ;;
  *) sed -n '2,30p' "$0" ;;
esac
