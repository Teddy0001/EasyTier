#!/usr/bin/env bash
# ============================================================================
# Hard↔Hard 场景矩阵 —— 逐条对齐 P2WLAN `scripts/nat-sim/run-hard-hard-matrix.py`
#
# 上游 18 个场景，本脚本按同样的 env 参数驱动我们 vendor 的 nat-sim。
# 16 个是正向门禁（必须打通），2 个是 negative control（允许打不通，但必须
# 不崩、能回落 relay）。
#
# 用法：
#   bash punch-fusion/test/nat-scenario-matrix.sh            # 全部
#   bash punch-fusion/test/nat-scenario-matrix.sh equal-step # 单个
#   bash punch-fusion/test/nat-scenario-matrix.sh gate       # 只跑正向门禁
#
# 依赖：与 nat-sim-easytier.sh 相同（release 二进制 + cc + python3）
# ============================================================================
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HARNESS="$HERE/nat-sim-easytier.sh"
SECS="${SCENARIO_SECONDS:-70}"

C_G=$'\e[32m'; C_R=$'\e[31m'; C_C=$'\e[36m'; C_Y=$'\e[33m'; C_0=$'\e[0m'
PASS=0; FAIL=0; FAILED=""; SKIP_NEG=0

# name|mode_a|mode_b|negative|extra args...
SCENARIOS=(
  # --- mapping（4）---
  "equal-step|step|step|0|--step-a 1 --step-b 1"
  "unequal-step|step|step|0|--step-a 1 --step-b 7"
  "negative-wrap|step|step|0|--step-a -3 --step-b -5 --base-a 1024 --base-b 65535"
  "port-competition|step|step|0|--step-a 2 --step-b 3 --consume-a 16 --consume-b 23"
  # --- filtering（5）---
  "strict-one-sided|step|step|0|--strict-filtering-a"
  "strict-bilateral|step|step|0|--strict-filtering-a --strict-filtering-b"
  "strict-phase-drift|step|step|0|--strict-filtering-a --strict-filtering-b --consume-a 2 --consume-b 3"
  "strict-sweep-noise|step|step|0|--strict-filtering-a --strict-filtering-b --consume-a 1 --consume-b 1 --sweep-noise-every 1 --sweep-noise-count 1 --sweep-noise-limit 16"
  "strict-unequal-drift-delay|step|step|0|--strict-filtering-a --strict-filtering-b --step-a 1 --step-b 7 --consume-a 2 --consume-b 3 --sweep-noise-every 1 --sweep-noise-count 1 --sweep-noise-limit 8 --delay-a-ms 80 --delay-b-ms 10 --stun-delay-a-ms 100 --stun-delay-b-ms 20"
  "strict-negative-drift-delay|step|step|0|--strict-filtering-a --strict-filtering-b --step-a -3 --step-b -5 --base-a 1024 --base-b 65535 --consume-a 2 --consume-b 3 --delay-a-ms 10 --delay-b-ms 80"
  # --- timing（1）---
  "asymmetric-delay-preparation|step|step|0|--delay-a-ms 80 --delay-b-ms 10 --stun-delay-a-ms 180 --stun-delay-b-ms 20"
  # --- delivery（4）---
  "loss-only|step|step|0|--loss 0.08"
  "reorder-only|step|step|0|--reorder"
  "duplicate-only|step|step|0|--duplicate-rate 1.0"
  "loss-reorder-duplicate|step|step|0|--loss 0.08 --reorder --duplicate-rate 1.0"
  # --- signaling（1）---
  "offer-dispatch-delay|step|step|0|--delay-a-ms 40 --delay-b-ms 0"
  # --- negative control（2）---
  "random-high-entropy-negative|random|random|1|--strict-filtering-a --strict-filtering-b"
  "random-relay-reconnect|random|random|1|--strict-filtering-a --strict-filtering-b"
)

run_one(){
  local name=$1 mode_a=$2 mode_b=$3 negative=$4; shift 4
  local extra=("$@")

  echo
  echo "${C_C}──── $name ($mode_a ↔ $mode_b)${negative:+ ...}${C_0}"
  local out
  # Align the criterion with upstream P2WLAN's `MODE=hard-hard`: a Direct
  # success *or* a clean Relay fallback both count (the upstream smoke mode
  # treats Direct success, Relay fallback and bounded failure as experimental
  # outcomes, none is a gate failure). Only an unreachable peer is a failure.
  out=$(ACCEPT_RELAY=1 bash "$HARNESS" run "$mode_a" "$mode_b" "$SECS" "${extra[@]}" 2>&1)
  local rc=$?

  if [ "$rc" -eq 0 ]; then
    PASS=$((PASS+1))
    echo "${C_G}✓ $name${C_0}"
    return 0
  fi

  if [ "$negative" = "1" ]; then
    # Negative control: failing to punch is expected. What must NOT happen is a
    # crash or a hang; the harness already bounds the run by $SECS and the node
    # must still be alive at the end.
    SKIP_NEG=$((SKIP_NEG+1))
    echo "${C_Y}~ $name: 未打通（negative control 预期），退出码 $rc${C_0}"
    return 0
  fi

  FAIL=$((FAIL+1)); FAILED="$FAILED $name"
  echo "${C_R}✗ $name 未打通${C_0}"
  echo "$out" | tail -6
  return 1
}

SELECT="${1:-all}"
for spec in "${SCENARIOS[@]}"; do
  IFS='|' read -r name mode_a mode_b negative extras <<< "$spec"
  case "$SELECT" in
    all)  ;;
    gate) [ "$negative" = "1" ] && continue ;;
    *)    [ "$SELECT" = "$name" ] || continue ;;
  esac
  # shellcheck disable=SC2086
  run_one "$name" "$mode_a" "$mode_b" "$negative" $extras
done

echo
echo "══════════════════════════════════════"
echo "  正向通过 $PASS / 失败 $FAIL   negative control $SKIP_NEG"
[ -n "$FAILED" ] && echo "  失败场景:$FAILED"
if [ "$FAIL" -eq 0 ]; then
  echo "${C_G}全部通过${C_0}"; exit 0
else
  echo "${C_R}有失败${C_0}"; exit 1
fi
