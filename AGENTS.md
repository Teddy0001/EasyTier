# AGENTS.md

本文件约束在本仓库工作时的执行环境习惯。面向所有自动化代理与协作者。

## 构建与测试：必须限制内存

**本机内存有限（31 GiB，且常有其他负载）。并行运行多个 `cargo` 命令会顶满内存，
导致整机卡死。**

必须遵守：

1. **一次只跑一个 `cargo` 命令。** 不要并行 `cargo build` / `cargo test` /
   `cargo clippy`，也不要同时开多个后台 cargo 任务。它们各自会派生多个 `rustc`，
   叠加后单个 `rustc` 可占用 700 MiB 以上，多个同时跑就会耗尽内存。
2. **始终设置 `CARGO_BUILD_JOBS=4`**（或更小）。不要用默认的 CPU 核数并行度。
3. 长任务放后台并在结束后读取日志，**不要反复轮询**输出文件。
4. 任何一次中断后，先检查并清理残留进程再继续：

   ```bash
   ps -eo pid,rss,args | grep -E "rustc|cargo" | grep -v grep
   ```

   若上一次构建被杀，先 `kill` 掉残留 `cargo` / `rustc`，否则新构建会与旧进程叠加。

推荐的单次执行写法：

```bash
export CARGO_BUILD_JOBS=4
cargo build --release -p easytier --bin easytier-core --bin easytier-cli
```

## 构建环境变量

本仓库在本机的构建需要以下环境变量（缺一不可，`protoc` 版本由
`.github/actions/prepare-build` 固定为 35.1，本机对应 `protoc-26`）：

```bash
export PROTOC="$HOME/.local/bin/protoc-26"
export PROTOC_INCLUDE=/tmp/opencode/protoc26/include
export LIBCLANG_PATH=/tmp/opencode/clanglib/clang/native
export BINDGEN_EXTRA_CLANG_ARGS="-I/usr/lib/llvm-12/lib/clang/12.0.1/include -I/usr/include -I/usr/include/x86_64-linux-gnu"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-fuse-ld=bfd"
```

## 质量门

改动打洞相关代码后必须全部通过：

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -p easytier-core -p easytier -p easytier-proto -p easytier-web -- -D warnings
cargo test -p easytier-core --lib connectivity::hole_punch
cargo test -p easytier-core --lib -- --test-threads=4
```

注意：

- `easytier-core` **没有** `full` feature，clippy/test 不要加 `--features full`。
- 全量测试请带 `--test-threads=4`；`peers::conn::peer_conn_ping` 在高并发下有一个
  既有的偶发 `Tunnel(Shutdown)`，单跑可过，与本仓库打洞改动无关。

## 仿真测试

- 用户态 NAT 矩阵：`punch-fusion/test/nat-sim-easytier.sh`
- 内核 netns 验板：`punch-fusion/test/nat-lab3.sh`（需要 sudo）
- 对齐上游 P2WLAN 的场景矩阵：`punch-fusion/test/nat-scenario-matrix.sh`

这些脚本会启动多个进程，同样要避免与其他 `cargo` 构建并行。
