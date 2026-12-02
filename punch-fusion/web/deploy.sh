#!/usr/bin/env bash
# 部署本机 Web 面板到 PC / 手机(PRoot)，并可选起服务。
#
# 用法:
#   bash punch-fusion/web/deploy.sh pc            # 部署到本机 PC 并启动面板(:8901)
#   bash punch-fusion/web/deploy.sh phone         # 部署到手机 PRoot 并启动面板(:8901)
#   bash punch-fusion/web/deploy.sh phone 0.0.0.0 # 指定手机面板绑定地址
#   bash punch-fusion/web/deploy.sh stop-phone
set -uo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MODE="${1:-pc}"
BIND="${2:-127.0.0.1}"
PORT="${PANEL_PORT:-8901}"
RELAY="tcp://183.230.36.171:11010"

SSHOPT="-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=10 -o LogLevel=ERROR"
PHONE() { sshpass -p 1 ssh $SSHOPT -p 2222 root@127.0.0.1 "$@"; }
PHONE_CP() { sshpass -p 1 scp $SSHOPT -P 2222 "$@"; }

case "$MODE" in
  pc)
    CORE="$REPO/target/release/easytier-core"
    CLI="$REPO/target/release/easytier-cli"
    [ -x "$CORE" ] || { echo "缺 $CORE，先 cargo build --release -p easytier"; exit 1; }
    echo "[pc] 停止旧面板/core"
    pkill -f 'web/panel.py' 2>/dev/null; pkill -x easytier-core 2>/dev/null; sleep 1
    cd "$REPO/punch-fusion/web"
    ET_CORE="$CORE" ET_CLI="$CLI" PANEL_PORT="$PORT" \
      setsid nohup python3 panel.py --bind "$BIND" --port "$PORT" \
      >/tmp/opencode/panel-pc.log 2>&1 &
    sleep 2
    echo "[pc] 面板: http://${BIND}:${PORT}"
    curl -s --max-time 4 "http://127.0.0.1:${PORT}/api/status" ; echo
    ;;

  phone)
    A_CORE="$REPO/target/aarch64-unknown-linux-musl/release/easytier-core"
    A_CLI="$REPO/target/aarch64-unknown-linux-musl/release/easytier-cli"
    [ -x "$A_CORE" ] || { echo "缺 aarch64 easytier-core（交叉编译）"; exit 1; }
    echo "[phone] 传输 core/cli/panel"
    PHONE "pkill -f 'web/panel.py' 2>/dev/null; pkill -x easytier-core 2>/dev/null; mkdir -p /tmp/panel" >/dev/null 2>&1
    PHONE_CP "$A_CORE" root@127.0.0.1:/tmp/easytier-core
    if [ -x "$A_CLI" ]; then PHONE_CP "$A_CLI" root@127.0.0.1:/tmp/easytier-cli; fi
    PHONE_CP "$REPO/punch-fusion/web/panel.py" root@127.0.0.1:/tmp/panel/panel.py
    PHONE_CP "$REPO/punch-fusion/web/index.html" root@127.0.0.1:/tmp/panel/index.html
    echo "[phone] 启动面板"
    PHONE "chmod +x /tmp/easytier-core /tmp/easytier-cli 2>/dev/null;
      cd /tmp/panel
      ET_CORE=/tmp/easytier-core ET_CLI=/tmp/easytier-cli ET_RPC_PORTAL=127.0.0.1:15888 \
        setsid nohup python3 panel.py --bind $BIND --port $PORT </dev/null >/tmp/panel/panel.log 2>&1 &
      sleep 3
      echo panel=\$(pgrep -f 'panel.py' | head -1)
      curl -s --max-time 4 http://127.0.0.1:$PORT/api/status"
    echo
    echo "[phone] 手机本地面板: http://127.0.0.1:${PORT}（手机上浏览器访问）"
    echo "[phone] 如需 PC 访问手机面板，用: bash $0 phone 0.0.0.0  并配合端口转发"
    ;;

  stop-phone)
    PHONE "pkill -f 'web/panel.py'; pkill -f 'panel.py'; pkill -x easytier-core; echo stopped"
    ;;

  *)
    echo "未知模式: $MODE (pc|phone|stop-phone)"; exit 1;;
esac
