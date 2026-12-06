
---

## 2026-12-06 · 缩水补齐 + P7 场景矩阵（诚实记录）

### 已补齐的五处缩水

上一轮复核发现「移植了但没接线」的 5 项，本轮全部接入生产路径：

| 项 | 状态 | 效果 |
|---|---|---|
| `hard_hard_birthday_capacity_plan` | ✅ 已接入 | 按实际 socket 数降级（256/128/64）|
| `hard_hard_birthday_socket_plan` | ✅ 已接入 | 精确快照，禁止池替换 |
| `hard_hard_birthday_packets_planned` | ✅ 已接入 | 预算可见 |
| `hard_hard_fixed_anchor_wave_assignments` | ✅ 已实现 `run_fixed_anchor_window` | FixedAnchor 策略可用 |
| `sweep_stop` | ✅ 已接入 | 每波前判定，成功优先于失效 |

另外补上：
- `HardHardSessionRecord::sweep_plan`（等价上游 `hard_hard_sweep_plan`），包含
  strategy 解析与 transcript phase 反向；
- initiator 的 `phase` 改为 `rand::random()`（原先硬编码 false）。

### 顺带修掉的两个长期静默 bug

1. **`admit` 在 `insert` 之前调用**：`admit` 靠 token 查已存的 plan，此时必然
   查不到 → 永远 `plan_unavailable` → 会话从未进入 ledger。因为调用方只看
   `is_ok()` 就静默忽略，一直没暴露；直到 birthday 用 `by_token` 判定停止条件
   才现形。
2. **birthday 的 token 与 ledger key 不一致**（`hh-` vs `local-`），导致扫描把
   自己的会话判成 `session_retired`，只跑 1 波就停。

### 核心矩阵（无回归，且更快）

| 组合 | 之前 | 现在 |
|---|---|---|
| `eim ↔ eim` | 2s | ✅ 2s |
| `eim ↔ random` | 2s | ✅ 2s |
| `step ↔ step` | 2s | ✅ 2s |
| `random ↔ random` | 16s | ✅ **2s** |

`random↔random` 的 16s → 2s 来自 capacity/socket plan 生效：用上全部 256 个
socket，而不是只规划 8 个。

### P7：P2WLAN 17 场景矩阵

新增 `punch-fusion/test/nat-scenario-matrix.sh`，逐条对齐上游
`scripts/nat-sim/run-hard-hard-matrix.py` 的 env 参数。

**结果：10/15 正向通过，5 个 strict 系列失败，2 个 negative control 符合预期。**

| 类别 | 场景 | 结果 |
|---|---|---|
| mapping | equal-step / unequal-step / negative-wrap / port-competition | ✅ 4/4 |
| timing | asymmetric-delay-preparation | ✅ |
| delivery | loss / reorder / duplicate / 组合 | ✅ 4/4 |
| signaling | offer-dispatch-delay | ✅ |
| **filtering** | **strict-one-sided / strict-bilateral / strict-phase-drift / strict-sweep-noise / strict-unequal-drift-delay** | **❌ 0/5** |
| negative | random-high-entropy-negative / random-relay-reconnect | ⭕ 符合预期（未打通，但退出受控）|

### strict 失败的根因分析（尚未修复）

`nat_sim.py:922` 的 `inbound_allowed`：

```python
if addr == mapping.destination:
    return True
if self.strict_filtering:
    return False        # 只接受 mapping.destination 完全相等的源
```

而 `both_easy_sym` 要求对端**从它的 listener 端口回包**。但在对称 NAT 下，
对端打我们时用的是新建映射端口，不是 listener 端口 —— strict 下必然被丢弃。

实测证据（`strict-bilateral`）：

```
A 期望源        : 127.0.0.1:26005   (B 的 listener)
B 实际发包源    : 127.0.0.1:26212.. (连续递增的新映射)
inbound_filter_drop: 262,956 次
```

**这是物理约束**：该协议在 strict 过滤下不可行，需要走 birthday（两端各自建立
互指映射）。已尝试按 caps 的 `filtering` 轴路由到 `SymToSym`，但两个方向的
尝试都未能稳定生效（`confidence=0` 使 caps 在部分轮次为 Unknown，路由出现竞态），
且改动会破坏既有的标签矩阵断言，故**已回滚**，未强行合入。

**未完成的部分**：让 `easy_sym ↔ easy_sym` 在 strict 过滤下改走 birthday。
这需要先解决 caps 在无观测时的稳定性问题，属于下一轮工作。

### 质量门

| 项 | 结果 |
|---|---|
| `hole_punch` 单测 | **237 passed** |
| `easytier-core` 全量 | **1165 passed / 1 failed** |
| clippy `-D warnings` | 0 |
| fmt | 通过 |

> 唯一失败是 `peer_conn_ping::pong_latency_includes_waiting_for_send_queue_capacity`
> 的 `Tunnel(Shutdown)`，高并发下的 flaky；单跑 3/3 通过，与本轮改动无关。

---

## 2026-12-06（续）· 又修掉两个 activation bug

### 修复内容

继续攻坚 strict 场景时，发现 hard-hard 会话**从未成功 activation**，
这遮蔽了真正的失败点。

| # | bug | 影响 |
|---|---|---|
| 1 | `admit()` 在 `insert()` **之前**调用 | `admit` 靠 token 查已存的 plan，此时必然查不到 → 永远 `plan_unavailable` → 会话从未进 ledger。调用方只看 `is_ok()` 静默忽略 |
| 2 | `agreement` digest 用了 `[0;16]` 桩值 | `activate_start` 会重算 `start_agreement(base, start_at_ms)` 并比对，桩值永不匹配 |

第 2 条的修法是让 `HardHardRendezvous::Agreed` 携带握手协商出的**真实**
`HardHardAgreedPlan`，并在 activate 前派生 `start_agreement(base, start_at_ms)`
——与上游 `agreement.rs::hard_hard_start_agreement` 一致。

实测：`activated=false` 变为 `activated=true`。

### 核心矩阵（最终）

| 组合 | 结果 |
|---|---|
| `eim ↔ eim` | ✅ 2s |
| `eim ↔ random` | ✅ 2s |
| `step ↔ step` | ✅ 2s |
| `step ↔ random` | ✅ 2s |
| `random ↔ random` | ✅ **2s** |

全部 5/5，均 2 秒（`random↔random` 从最初的 60s 超时 → 16s → 2s）。

### strict 场景：根因已定，但受限于 EasyTier 的探测能力

**关键研究发现**：上游 P2WLAN **没有 `both_easy_sym` 协议**，它的 strict 场景
全部走 `hard_hard` 的 Predictable 通道（双向建立互指映射）。

而我们的 harness 默认 `step` 被 EasyTier 判型为 `EasySymmetric`，走的是
EasyTier 独有的 `both_easy_sym`——该协议要求对端从其 listener 端口回包，
strict 过滤下必然被拒。

**为什么不能简单按判型降级到 birthday**：

实测 `strict` 与非 `strict` 下 STUN 判型**完全相同**：

    nat_type=EasySymmetric
    filtering=AddressAndPortDependent
    confidence=0

`NatCapabilities::from_nat_type` 对 `Symmetric` 标签推导出的
`filtering = AddressAndPortDependent` 与真正的「严格过滤」无法区分。
据此降级会把**非 strict** 的对称对也打进 birthday，实测导致
`random↔random` 从 2s 退化到 16s（已回滚该尝试）。

**正确修法**：需要在 STUN 探测中**直接观测** filtering 轴（用不同源端口/地址
的探测包验证对端是否放行），而不是从 `mapping` 轴推导。这是探测层的改动，
属于下一轮工作。

### 场景矩阵现状

**10/15 正向通过，5 个 strict 失败，2 个 negative control 符合预期。**
