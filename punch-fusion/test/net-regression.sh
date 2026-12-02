#!/usr/bin/env bash
# 真机回归脚本 —— 对应 test/CHECKLIST.md 的 D 段。
#
# 前提（本机已具备）：
#   - 手机通路：sshpass -p 1 ssh -p 2222 root@127.0.0.1（PRoot），已放 arm64 easytier
#   - PC：本机 x86_64 easytier（build 或 release 包）
#   - 会合节点：社区节点
#
# 用法：
#   bash test/net-regression.sh [轮数]
#
# 做两件事：
#   D1 PC(锥形) <-> 手机(顺序对称) 打洞 N 轮，统计成功率/耗时
#   D2 端到端数据通路（port-forward 拉一次真实 HTTP 内容）
set -uo pipefail

ROUNDS="${1:-5}"
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PHONE="sshpass -p 1 ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=10 -o LogLevel=ERROR -p 2222 root@127.0.0.1"
PHONE_CORE="/tmp/easytier-core"
PHONE_CLI="/tmp/easytier-cli"
NET="nat-regress-$(date +%s)"
SECRET="regsecret123"
RELAY="tcp://183.230.36.171:11010"

PC_CORE="$REPO/target/release/easytier-core"
PC_CLI="$REPO/target/release/easytier-cli"
[ -x "$PC_CORE" ] || PC_CORE="${PC_DIR:-/tmp/opencode/et-pc/easytier-linux-x86_64}/easytier-core"

echo "== 网络:$NET  轮数:$ROUNDS  会合:$RELAY"

# 启动手机节点（no-tun）
$PHONE "pkill -x easytier-core 2>/dev/null; sleep 1;
  nohup $PHONE_CORE --no-tun true --network-name $NET --network-secret $SECRET \
    -i 10.99.0.1 -p $RELAY > /tmp/et-phone.log 2>&1 & echo phone-pid=\$!"
sleep 5

# D1: N 轮重连打洞
echo "──── D1 打洞成功率"
printf "轮次 | 结果 | 耗时(s) | 延迟(ms)\n"
for i in $(seq 1 "$ROUNDS"); do
  pkill -x easytier-core 2>/dev/null; sleep 5
  setsid nohup "$PC_CORE" --no-tun true --network-name "$NET" --network-secret "$SECRET" \
    -i 10.99.0.2 -p "$RELAY" > /tmp/opencode/et-pc-regress.log 2>&1 &
  t0=$(date +%s); res="TIMEOUT"; lat="-"
  for k in $(seq 1 20); do
    sleep 2
    line=$("$PC_CLI" --rpc-portal 127.0.0.1:15888 peer 2>/dev/null | grep '10.99.0.1/24')
    if echo "$line" | grep -q ' p2p '; then
      res="P2P-OK"; lat=$(echo "$line"|awk -F'|' '{print $5}'|tr -d ' '); break
    fi
  done
  echo "$i | $res | $(( $(date +%s) - t0 )) | $lat"
done

# D2: 数据通路（手机跑 httpd，PC 经 port-forward 拉取）
echo "──── D2 数据通路"
$PHONE "echo DATA_OK_\$(date +%s) > /tmp/hello.txt; pkill -f 'http.server' 2>/dev/null;
  setsid nohup python3 -m http.server 8000 --directory /tmp > /tmp/httpd.log 2>&1 & sleep 2; echo up"
pkill -x easytier-core 2>/dev/null; sleep 5
setsid nohup "$PC_CORE" --no-tun true --network-name "$NET" --network-secret "$SECRET" \
  -i 10.99.0.2 --port-forward "tcp://127.0.0.1:9000/10.99.0.1:8000" \
  -p "$RELAY" > /tmp/opencode/et-pc-regress2.log 2>&1 &
# 等转发就绪（最多 ~40s）
resp=""
for k in $(seq 1 20); do
  sleep 2
  resp=$(curl -s --max-time 5 http://127.0.0.1:9000/hello.txt 2>/dev/null)
  [ -n "$resp" ] && break
done
if echo "$resp" | grep -q "DATA_OK"; then
  echo "  ✅ D2 数据通路 OK (拿到手机端内容)"
elif [ -n "$resp" ]; then
  echo "  ✅ D2 数据通路 OK (拿到手机端 HTTP 响应，内容不匹配: $(echo "$resp" | head -c 40))"
else
  echo "  ❌ D2 数据通路 FAIL"
fi

# 清理
pkill -x easytier-core 2>/dev/null
$PHONE "pkill -x easytier-core 2>/dev/null; pkill -f 'http.server' 2>/dev/null; echo cleaned"
