#!/usr/bin/env bash
# 静态/单测/构建 回归脚本 —— 对应 test/CHECKLIST.md 的 A/B/C 段。
#
# 用法：
#   bash test/regression.sh            # 跑 A + B + C
#   bash test/regression.sh a          # 只跑 A
#   bash test/regression.sh ab         # 跑 A + B
#
# 注：本机缺少 CI 使用的 mold/protoc/libclang，脚本内已用本机可用替代
#     （bfd 链接器 / protoc-26 / pip 的 libclang）。这些是环境问题，非工程问题。
set -uo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO"

export PATH="$HOME/.cargo/bin:$PATH"
export PROTOC="${PROTOC:-$HOME/.local/bin/protoc-26}"
export PROTOC_INCLUDE="${PROTOC_INCLUDE:-/tmp/opencode/protoc26/include}"
export LIBCLANG_PATH="${LIBCLANG_PATH:-/tmp/opencode/clanglib/clang/native}"
export BINDGEN_EXTRA_CLANG_ARGS="${BINDGEN_EXTRA_CLANG_ARGS:--I/usr/lib/llvm-12/lib/clang/12.0.1/include -I/usr/include -I/usr/include/x86_64-linux-gnu}"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS:--C link-arg=-fuse-ld=bfd}"

STAGES="${1:-abc}"
PASS=0; FAIL=0
run() { # run <label> <cmd...>
  local label="$1"; shift
  echo "──────── $label"
  if "$@"; then echo "  ✅ $label"; PASS=$((PASS+1));
  else echo "  ❌ $label"; FAIL=$((FAIL+1)); fi
}

case "$STAGES" in
  *a*) run "A2 cargo check -p easytier-core" \
        cargo check -p easytier-core
       run "A3 cargo check -p easytier" \
        cargo check -p easytier ;;
esac

case "$STAGES" in
  *b*) run "B1 cargo test hole_punch" \
        cargo test -p easytier-core --lib connectivity::hole_punch ;;
esac

case "$STAGES" in
  *c*) run "C1 cargo build --release -p easytier" \
        cargo build --release -p easytier
       run "C2 artifact exists" test -x target/release/easytier-core ;;
esac

echo
echo "════════ 回归结果: PASS=$PASS FAIL=$FAIL"
[ "$FAIL" -eq 0 ]
