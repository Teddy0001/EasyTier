#!/usr/bin/env bash
# 部署「官方 UI 网页版」（easytier-web-lite 桥 + web-lite 前端）到 PC / 手机。
#
# 前提：先构建出
#   - 桥: target/release/easytier-web-lite            （PC）
#          target/aarch64-unknown-linux-gnu/release/easytier-web-lite（手机交叉编译）
#   - 前端: punch-fusion/web-lite/dist/
#
# 预置：两端各带一份"方案 B"state 文件（punch-fusion/web-lite/preset-{pc,phone}.json）：
#   会合节点 tcp://183.230.36.171:11010 + enable_quic_proxy/enable_kcp_proxy/latency_first
#   默认开。桥启动时按 state 的 desired_enabled 自动重放该网络，无需手点"运行"。
#
# 用法:
#   bash punch-fusion/web-lite/deploy.sh pc            # PC: core+桥，浏览器 http://127.0.0.1:8919
#   bash punch-fusion/web-lite/deploy.sh phone         # 手机 PRoot
#   bash punch-fusion/web-lite/deploy.sh stop-pc|stop-phone
set -uo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MODE="${1:-pc}"
BIND="${2:-127.0.0.1}"
PORT="${PANEL_PORT:-8919}"
RPC="127.0.0.1:15888"
RELAY="tcp://183.230.36.171:11010"
SSHOPT="-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=10 -o LogLevel=ERROR"
PHONE() { sshpass -p 1 ssh $SSHOPT -p 2222 root@127.0.0.1 "$@"; }
PHONE_CP() { sshpass -p 1 scp $SSHOPT -P 2222 "$@"; }

start_pc() {
  local bridge="$REPO/target/release/easytier-web-lite"
  [ -x "$bridge" ] || { echo "缺 $bridge"; exit 1; }
  pkill -x easytier-core 2>/dev/null; pkill -x easytier-web-lite 2>/dev/null; sleep 1
  cd "$REPO"
  # 预置"方案 B"网络（会合节点 + QUIC/KCP/latency 默认开）：桥启动时按 state
  # 文件的 desired_enabled 自动重放，无需手点"运行"。
  local state="/tmp/pc-easytier-web-lite.json"
  cp "$REPO/punch-fusion/web-lite/preset-pc.json" "$state"
  # Blank core: RPC only, no pre-defined network, and --no-listener so it does
  # not occupy listener ports (11010) that UI-created networks need.
  setsid nohup ./target/release/easytier-core --no-listener --no-tun true --rpc-portal "$RPC" \
    >/tmp/opencode/core-wl.log 2>&1 &
  sleep 6
  setsid nohup "$bridge" --bind "$BIND" --port "$PORT" --rpc-portal "tcp://$RPC" \
    --static "$REPO/punch-fusion/web-lite/dist" --state "$state" \
    >/tmp/opencode/weblite.log 2>&1 &
  sleep 2
  echo "[pc] 面板: http://${BIND}:${PORT}"
  curl -s --max-time 4 "http://127.0.0.1:${PORT}/api/status"; echo
}

start_phone() {
  local bcore="$REPO/target/aarch64-unknown-linux-gnu/release/easytier-core"
  local bridge="$REPO/target/aarch64-unknown-linux-gnu/release/easytier-web-lite"
  [ -x "$bridge" ] || { echo "缺 arm 桥（交叉编译）"; exit 1; }
  PHONE "pkill -x easytier-core 2>/dev/null; pkill -x easytier-web-lite 2>/dev/null; mkdir -p /tmp/wl/dist/assets" >/dev/null 2>&1
  PHONE_CP "$bcore" root@127.0.0.1:/tmp/easytier-core
  PHONE_CP "$bridge" root@127.0.0.1:/tmp/wl/easytier-web-lite
  PHONE_CP "$REPO/punch-fusion/web-lite/dist/index.html" root@127.0.0.1:/tmp/wl/dist/
  PHONE_CP "$REPO"/punch-fusion/web-lite/dist/assets/* root@127.0.0.1:/tmp/wl/dist/assets/
  # 预置"方案 B"网络（会合节点 + QUIC/KCP/latency 默认开），桥启动时自动重放。
  PHONE_CP "$REPO/punch-fusion/web-lite/preset-phone.json" root@127.0.0.1:/tmp/wl/state.json
  PHONE "chmod +x /tmp/easytier-core /tmp/wl/easytier-web-lite
    setsid nohup /tmp/easytier-core --no-listener --no-tun true --rpc-portal $RPC </dev/null >/tmp/wl/core.log 2>&1 &
    sleep 6
    cd /tmp/wl
    setsid nohup /tmp/wl/easytier-web-lite --bind $BIND --port $PORT --rpc-portal tcp://$RPC --static /tmp/wl/dist --state /tmp/wl/state.json </dev/null >/tmp/wl/bridge.log 2>&1 &
    sleep 2
    curl -s --max-time 4 http://127.0.0.1:$PORT/api/status"
  echo; echo "[phone] 手机浏览器打开 http://127.0.0.1:${PORT}"
}

case "$MODE" in
  pc) start_pc;;
  phone) start_phone;;
  stop-pc) pkill -x easytier-core 2>/dev/null; pkill -x easytier-web-lite 2>/dev/null; echo stopped;;
  stop-phone) PHONE "pkill -x easytier-core; pkill -x easytier-web-lite; echo stopped";;
  *) echo "用法: $0 {pc|phone|stop-pc|stop-phone} [bind]"; exit 1;;
esac
