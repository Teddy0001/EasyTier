#!/usr/bin/env bash
# ============================================================================
# 打洞回归总入口（本地）—— CI 门禁已降级，日常回归用这个
#
# 用法：
#   bash punch-fusion/test/regression-all.sh            # 全部
#   bash punch-fusion/test/regression-all.sh static     # 只跑静态检查
#   bash punch-fusion/test/regression-all.sh matrix     # 只跑 NAT 矩阵
#   bash punch-fusion/test/regression-all.sh kernel     # 只跑内核验板
#   bash punch-fusion/test/regression-all.sh unit       # 只跑单测/clippy
#
# 依赖：
#   - cargo / protoc / libclang（环境变量见下）
#   - sudo（kernel 段需要 netns + nftables）
#   - cc（编译 nat-sim 的 egress shim）
#
# 退出码：0 = 全部通过；非 0 = 有失败段落。
# ============================================================================
set -uo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"

export PATH="$HOME/.cargo/bin:$PATH"
export PROTOC="${PROTOC:-$HOME/.local/bin/protoc-26}"
export PROTOC_INCLUDE="${PROTOC_INCLUDE:-/tmp/opencode/protoc26/include}"
export LIBCLANG_PATH="${LIBCLANG_PATH:-/tmp/opencode/clanglib/clang/native}"
export BINDGEN_EXTRA_CLANG_ARGS="${BINDGEN_EXTRA_CLANG_ARGS:--I/usr/lib/llvm-12/lib/clang/12.0.1/include -I/usr/include -I/usr/include/x86_64-linux-gnu}"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS:--C link-arg=-fuse-ld=bfd}"

C_G=$'\e[32m'; C_R=$'\e[31m'; C_C=$'\e[36m'; C_Y=$'\e[33m'; C_0=$'\e[0m'
log(){  echo; echo "${C_C}═══ $* ═══${C_0}"; }
ok(){   echo "${C_G}✓ $*${C_0}"; }
bad(){  echo "${C_R}✗ $*${C_0}"; }
warn(){ echo "${C_Y}! $*${C_0}"; }

PASS=0; FAIL=0; FAILED_SECTIONS=""
record(){ # $1=name $2=rc
  if [ "$2" -eq 0 ]; then PASS=$((PASS+1)); ok "$1"; else FAIL=$((FAIL+1)); FAILED_SECTIONS="$FAILED_SECTIONS $1"; bad "$1"; fi
}

# ---------------------------------------------------------------------------
section_static(){
  log "静态检查：fmt + clippy"
  cargo fmt --all -- --check; record "cargo fmt --check" $?
  cargo clippy --all-targets -p easytier-core -p easytier -p easytier-proto -p easytier-web -- -D warnings
  record "cargo clippy -D warnings" $?
}

section_unit(){
  log "单测：hole_punch + easytier-core 全量"
  cargo test -p easytier-core --lib connectivity::hole_punch 2>&1 | tail -3
  record "hole_punch tests" ${PIPESTATUS[0]}
  cargo test -p easytier-core --lib 2>&1 | tail -3
  record "easytier-core tests" ${PIPESTATUS[0]}
}

section_matrix(){
  log "NAT 矩阵（用户态 nat-sim）"
  local secs="${MATRIX_SECONDS:-90}"
  # 锥形族（含 eim）是稳定门禁；对称族目前受 nat-sim 建模限制
  # （每个新目的分配新端口，握手期端口漂移），只做观测不计入失败。
  local gate_fail=0
  for pair in "eim eim" "eim step" "eim random"; do
    set -- $pair
    if bash punch-fusion/test/nat-sim-easytier.sh run "$1" "$2" "$secs" >/dev/null 2>&1; then
      ok "cone-family $1 ↔ $2"
    else
      bad "cone-family $1 ↔ $2"; gate_fail=1
    fi
    bash punch-fusion/test/nat-sim-easytier.sh cleanup >/dev/null 2>&1
  done
  echo "  --- 对称族（观测，不计失败）---"
  for pair in "step step" "step random" "random random"; do
    set -- $pair
    if bash punch-fusion/test/nat-sim-easytier.sh run "$1" "$2" "$secs" >/dev/null 2>&1; then
      ok "sym-family $1 ↔ $2"
    else
      warn "sym-family $1 ↔ $2 未通（已知建模限制）"
    fi
    bash punch-fusion/test/nat-sim-easytier.sh cleanup >/dev/null 2>&1
  done
  record "nat-sim cone-family gate" $gate_fail
}

section_kernel(){
  log "内核验板（netns + nftables，same-LAN 为门禁）"
  echo 1 | sudo -S bash -c "bash '$REPO/punch-fusion/test/nat-lab3.sh' cleanup" >/dev/null 2>&1
  echo 1 | sudo -S bash -c "CONNECT_TIMEOUT=110 bash '$REPO/punch-fusion/test/nat-lab3.sh' same-lan 100"
  record "nat-lab3 same-lan" $?
  echo 1 | sudo -S bash -c "bash '$REPO/punch-fusion/test/nat-lab3.sh' cleanup" >/dev/null 2>&1
}

build_release(){
  if [ ! -x target/release/easytier-core ] || [ ! -x target/release/easytier-cli ]; then
    log "构建 release 二进制（首次需要）"
    cargo build --release -p easytier --bin easytier-core --bin easytier-cli
    record "build release binaries" $?
  fi
}

SECTIONS="${1:-all}"
case "$SECTIONS" in
  all)    build_release; section_static; section_unit; section_matrix; section_kernel ;;
  static) section_static ;;
  unit)   build_release; section_unit ;;
  matrix) build_release; section_matrix ;;
  kernel) build_release; section_kernel ;;
  *)      echo "usage: $0 [all|static|unit|matrix|kernel]"; exit 1 ;;
esac

echo
echo "══════════════════════════════════════"
echo " 通过 $PASS / 失败 $FAIL"
[ -n "$FAILED_SECTIONS" ] && echo " 失败段落:$FAILED_SECTIONS"
if [ "$FAIL" -eq 0 ]; then
  echo "${C_G}全部通过${C_0}"; exit 0
else
  echo "${C_R}有失败${C_0}"; exit 1
fi
