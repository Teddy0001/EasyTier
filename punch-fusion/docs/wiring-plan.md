# 执行清单：P2WLAN 全量接线 + 打洞提速

> 日期：2026-12-04　分支：`feat/p2wlan-punch`（基线 `origin/main` = `dbd665d2`）
> 目的：把 P2WLAN 移植的**所有打洞策略接进生产路径**（消除"移植未接线"），并让
> `cargo clippy … -D warnings` **零错误**（EasyTier Test 全绿）；**外加打洞提速**（默认不变）。
> 双对称真机实测**后置**（有环境再验）。
> 关联：`docs/design-full.md`、`docs/remaining-work.md`、`docs/comparison.md`。

---

## 0. 背景：为什么要做（证据）

- 现状：`sym_to_cone`/`both_easy_sym` 接了**基础层**（`build_model`+`predict_ports`、`ModeledPortPredictor`）；
  但 `hard_hard` 的**进阶策略**（预测引导、C=0 定时对齐、SweepIterator、会话 recovery、分配模型、后台重试）
  **仅存在 + 单测绿，未接进生产路径** → 被 clippy 判 **88 个 dead API / 119 条 error**。
- P2WLAN 的驱动**编排层**（`dynamic_punch.rs` 1424 行 + `hard_hard_measurement.rs` 933 行）未整体搬，
  按 plan §1 用 EasyTier trait/RPC 重写，重写只接了基础层 → 进阶 API 悬空。
- 打洞慢（20–30s）的根因**不是算法**，是调度：`loop_interval_ms=5000` + task 首包 `1s` 退避 + 指数递增。

---

## 1. 验收（Definition of Done）

1. `cargo fmt --all -- --check` 通过。
2. `cargo clippy --all-targets --features full --all -- -D warnings` → **0 error**（本地排除 gui/tauri 的 GTK 依赖）。
3. `cargo test -p easytier-core` **全绿**（含 `hole_punch` 全量单测）。
4. 生产路径**真实调用**移植模块（无"仅单测引用"的孤儿）；`allow(dead_code)` 应为 **0 或极少**（逐项有理由）。
5. 云端 `EasyTier Test` / `EasyTier Mobile` success（GUI-macOS 签名除外，无关）。
6. 现有 PC↔手机 p2p 直连（~25ms / 5-5 打洞）**不回归**。
7. 提速项**默认档行为与原版一致**（仅激进档提速）。

---

## 2. 工作流（函数级）

### WS1 — 对称预测接进两条对称路径（P0）
- **文件**：`udp/client.rs`
- `predicted_ports_for_easy_sym()`（client:234）改用带时间戳历史 + `port_model::build_model_for_batch`/`build_model_from_gapped`；
  调 `hard_hard::plan::predict_for_rendezvous(model, base, now_ms, FRESH_MAPPING_MODEL_MAX_AGE)`；
  结果经 `candidates::targets_from_ports` + `plan::bounded_prediction_window` 排序截断。
- `UdpBothEasySymPunchClient::do_hole_punching()`（client:550）扫描列表改走 `bounded_prediction_window`。
- **接线**：`build_model_for_batch`、`build_model_from_gapped`、`predict_ports_with_learning`、
  `predict_for_rendezvous`、`model_is_fresh`、`MappingObservation`/`MappingBatch`、`ContentionHypothesis`、
  `bounded_prediction_window`、`targets_from_ports`、`order_and_dedup`、`pair_priority`、`Candidate`/`CandidateKind`。

### WS2 — C=0 / micro-window 定时对齐（P0）
- **文件**：`udp/connector.rs`（`sym_to_sym`、`both_easy_sym`）
- 握手得到 `start_at_ms` 后：`worker::wait_until_punch_at(Some(start_at_ms), now_ms, &cancellation)`；
  起手发 `rendezvous::MicroWindow::c0()`：`micro_window_targets` 取 top-2，按 `MICRO_WINDOW_INTERVAL` 重试，`is_open` 判窗。
- **接线**：`MicroWindow`、`micro_window_targets`、`relay_assisted_delay`、`relay_assisted_punch_at_ms`、
  `deadline_is_stale`、`fixed_step_rendezvous_order/targets`、`wait_until_punch_at`。

### WS3 — 后台重试 ProbeLoop（P0，直接治"慢"）
- **文件**：`udp/connector.rs`
- 一次失败/落 relay 后起 `probe_loop::run_probe_loop(ProbeLoop::background(), …)`，`PUNCH_PRIORITY_BACKGROUND` 领许可，成功即停。
- **接线**：`ProbeLoop`、`run_probe_loop`、`DEFAULT_PROBE_INTERVAL`、`DEFAULT_PROBE_ATTEMPTS`、`PUNCH_PRIORITY_BACKGROUND`。

### WS4 — 候选排序统一（P0）→ 由 WS1 一并接线。

### WS5 — SweepIterator 驱动扫描（P1）
- **文件**：`udp/connector.rs`（`sym_to_sym`）；`run_bounded_send` 内发送循环改为消费 `probe::SweepIterator`。
- **接线**：`SweepIterator`、`SweepPacket`、`sweep_interval`、`sweep_deadline`、`sweep_expired`、`sweep_steps`。

### WS6 — 会话生命周期 / 账本 recovery（P1）
- **文件**：`connector.rs`、`hard_hard/{ledger,session}.rs`
- `HardHardLedger::admit()`（`ClaimFailure`）替代裸 `insert`；`latest_start_for_session`/`response_deadline_matches`/`punch_window_is_usable` 校验 start；
  `HardHardSessionRecord::ready/remote_targets/domains/identity_is_current` 推进会话；`RecoveryEpochState` 承载配额（`reserve_initial_signal_retry`/`try_consume`）。
  `session`：`punch_lead()` 用于应答/日志；`respond()` 用 `wire::is_barrier` 校验 stage；initiator 校验回显 digest 失败返回 `HandshakeRejection::DigestMismatch`。
- **接线**：`ClaimFailure`、`RecoveryEpochIdentity/State`、`try_consume`、`reserve_initial_signal_retry`、
  `latest_start_for_session`、`ready`、`remote_targets`、`domains`、`identity_is_current`、`punch_lead`、`is_barrier`、`DigestMismatch`。

### WS7 — 端口分配模型接入选路（P2→实用）
- **文件**：`udp/nat_caps.rs`、`udp/client.rs`
- 学到 peer 序列后 `infer_allocation_model` → `allocation_from_admission` → 写入 `NatCapabilities.allocation` → 参与 `get_punch_hole_method_with_caps`。
- **接线**：`infer_allocation_model`、`AllocationModel`、`AllocationModelKind`、`allocation_from_admission`、`MappingObservation`。

### WS8 — 收尾项：全部接线（不留预置 allow）
- `dedup::PunchCancellationReason::label`→取消日志；`PUNCH_PRIORITY_SYNCHRONIZED`→`sym_to_cone` 领许可；`NetworkHint::label`→plan 日志；
  `common::easy_sym_scan_ports*`→缓存窗口扫描；`punch_listener::MAX_PUBLIC_…`→监听默认；`openp2p::SYMMETRIC_HANDSHAKE_NUM`→server 池。
- **学习器重置**（`StepLearner/ReverseDetector/ModeledPortPredictor/LearnedPortPredictor::reset`）：
  在 `connector.rs` 会话世代变化 / `clear_udp_array` 处调 `predictor.reset()`（现实收益：重连/换网后不拿旧步长乱预测）。
- 残余 `label`/`as_str`（若接完仍无调用点）→ 按 clippy 剩余清单**逐项** allow + 注释；**不预先拍定**。

### WS9 — clippy 真 lint（逐条，行为等价）
| # | 位置 | lint | 修法 |
|---|---|---|---|
| 1 | connector.rs:27 | unused import `plan_traversal` | 去 import 或用之 |
| 2 | rendezvous.rs:23 | unused imports（3） | 用或 allow |
| 3 | mod.rs:72 | unused imports（监听上限） | 用或 allow |
| 4 | mod.rs:103 | unused imports（global_intensity/tuning） | 用或 allow |
| 5 | client.rs:297 | too_many_arguments 9/7 | `#[allow(clippy::too_many_arguments)]` |
| 6 | client.rs:325 | too_many_arguments 8/7 | 同上 |
| 7 | client.rs:456 | expect after is_some | 改 `if let Some(base)` |
| 8 | common.rs:167 | identical blocks | 合并 |
| 9 | common.rs:169 | identical blocks | 合并 |
| 10 | dedup.rs:376 | collapsible if | 合并 |
| 11 | dedup.rs:459 | collapsible if | 合并 |
| 12 | session.rs:93 | too_many_arguments 8/7 | `#[allow]` 或收敛 |
| 13 | session.rs:255 | collapsible if | 合并 |
| 14 | session.rs:313/314 | unused vars `now_ms`/`candidates` | 接线或 `_` |
| 15 | session.rs:372 | unreachable pattern | 删重复臂 |
| 16 | ledger.rs:328 | too_many_arguments 9/7 | `#[allow]` |
| 17 | port_model.rs:372 | collapsible if | 合并 |
| 18 | port_model.rs:685 | collapsible if | 合并 |
| 19 | instance/tests.rs:252 | unused import `PortForwardConfig` | 删（执行时复核） |

### WS10 — 文档
- 更新 `remaining-work.md`（✅ 定义改为"生产接线 + clippy 绿"）、`CHANGELOG.md`（接线提交）；
- 新增 `docs/phone-ci-push.md`（PC→手机→GitHub 流程）。

### WS11 — 打洞提速（**默认不变**，挂 `PunchTuning`）
> 只动**本地计时**，不碰算法/协议/proto/互通。默认档 = 原版值（零副作用）。

**新增 `PunchTuning` 字段**（`udp/tuning.rs`）：
```rust
pub struct PunchTuning {
    …既有…
    /// 打洞主循环轮询节拍（ms）。原版 = 5000。
    pub loop_interval_ms: u64,
    /// 各打洞 task 的首包退避序列（ms）。原版 = [1000,1000,2000,…]。
    pub punch_backoff_ms: &'static [u64],
}
```

**三档取值**：

| 字段 | Conservative | **Balanced（默认=原版）** | Aggressive（提速） |
|---|---|---|---|
| `loop_interval_ms` | 5000 | **5000** | **1000** |
| `punch_backoff_ms` | `[1000,1000,2000,4000,4000,8000,8000,16000]` | **`[1000,1000,2000,4000,4000,8000,8000,16000,(64000)]`** | **`[0,500,1000,2000,2000,4000,4000,8000]`** |

- `connector.rs:824 loop_interval_ms()` → 读 `global_tuning().loop_interval_ms`（原版默认档仍 5000）。
- 各打洞方法 `BackOff::new(vec![…])` → `BackOff::new(global_tuning().punch_backoff_ms.to_vec())`。
  > 注：`sym_to_sym` 现用独立的 `[1000,…,64000]`，一并纳入档位。

**时序对比（最坏到首包）**：

| | 原版 / Balanced | Aggressive |
|---|---|---|
| 评估等待 | ≤5000ms | ≤1000ms |
| 首包退避 | 1000ms | 0ms |
| **合计** | **~6s** | **~1s** |
| 重试节奏 | 1/1/2/4/4/8/8/16s | 0/0.5/1/2/2/4/4/8s |

**兼容/副作用**：协议与 wire 不变 → 与官方 peer 互通不受影响；副作用仅"轮询更快→候选收集频率上升、首包提前→可能早发空包"；**默认档保持原值**，故零默认副作用、可回退。

**可选**：将"触发即评估"（`p2p_demand_notify`）在激进档更积极（如放宽 `RECENT_HAVE_TRAFFIC_TTL=30s`），但**默认不动**。

---

## 3. 提交拆分（每步 gate：fmt --check + clippy -D warnings 增量 + `cargo test -p easytier-core`）
1. `fix(clippy): real lints (WS9)`
2. `feat(hole-punch): wire symmetric prediction (WS1/WS4/WS7)`
3. `feat(hole-punch): c0/micro-window rendezvous (WS2)`
4. `feat(hole-punch): background ProbeLoop (WS3)`
5. `feat(hole-punch): SweepIterator scan (WS5)`
6. `feat(hole-punch): session ledger recovery lifecycle (WS6)`
7. `feat(hole-punch): wire remaining ported APIs (WS8)`
8. `perf(hole-punch): tunable punch pacing; default unchanged (WS11)`
9. `docs(punch-fusion): wire-up status + phone push flow (WS10)`

> WS11 独立可回退；默认档与原版一致，先合入也不改变现网行为。

---

## 4. 本地验证（复刻 CI）
```bash
export PATH="$HOME/.cargo/bin:$PATH"
export PROTOC="$HOME/.local/bin/protoc-26" PROTOC_INCLUDE=/tmp/opencode/protoc26/include
export LIBCLANG_PATH=/tmp/opencode/clanglib/clang/native
export BINDGEN_EXTRA_CLANG_ARGS="-I/usr/lib/llvm-12/lib/clang/12.0.1/include -I/usr/include -I/usr/include/x86_64-linux-gnu"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-fuse-ld=bfd"

cargo fmt --all
cargo fmt --all -- --check
cargo clippy --all-targets --features full --all --exclude easytier-gui --exclude tauri-plugin-vpnservice -- -D warnings
cargo test -p easytier-core
```
> GUI/tauri 依赖本机缺失的 GTK，本地 clippy 须 `--exclude`；CI 有 GTK，不带 exclude。

---

## 5. 推送流程（PC → 手机 → GitHub）
> 约束：公司网可能禁 push；手机走移动数据可 push。

- 本地改完 → `git commit` → `git bundle create` / `rsync` → 手机：`/root/termux/workspace/git_repo/my_easytier`（持久目录）；
- remote = `git@github.com:Teddy0001/EasyTier.git`（deploy key，端口 443）；
- 手机：`git fetch <bundle> <分支>:tmp && git cherry-pick tmp && git branch -D tmp && git push origin releases/p2wlan-punch`；
- `releases/**` push 自动触发 `mobile.yml` 全量构建；监视 run；artifact 登录后下载（aarch64 = 手机）。
- 细节另见 `docs/phone-ci-push.md`。

---

## 6. 风险与回退
| 风险 | 缓解 |
|---|---|
| 改动主路径引入回归 | 每 WS 单独提交，可 `git revert`；保留现有单测 |
| 双对称无法真机测 | 只靠单测 + 不变量；真机门后置 |
| 提速默认档若被误设 | 默认 = 原版值；`set_global_intensity` 仅 CLI 显式触发 |
| 编排重写与锁定/并发冲突 | 复用既有 `sym_punch_lock`/`punch_dedup`/`HardHardLedger` 锁，不新引全局态 |

---

## 7. 明确不动（保留项，避免回归）
TCP 打洞、IPv6、UPnP/NAT-PMP、`peers/`、`gateway/`、native 层、proto `NatType` 枚举与线上格式。
