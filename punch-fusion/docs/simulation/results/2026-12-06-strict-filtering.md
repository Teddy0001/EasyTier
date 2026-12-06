
---

## 2026-12-06（三续）· STUN 探测层改造 + 3 个新 bug

### 已修复

**1. nat-sim 的 CHANGE-REQUEST 只在 observer 路径解析**

EasyTier 通过 egress gateway 访问 STUN 服务器，而该路径调用
`handle_stun_request` 时**没有传 change_request**。实测 104 次请求全部
被当作 `(false,false)`，整个 RFC 4787 filtering taxonomy 退化。

修复后实测分布正确：

| 模式 | change_ip/port |
|---|---|
| 非 strict | `(F,F)` 18 次、`(F,T)` 20 次、`(T,T)` 12 次 |
| strict | 24 次 `stun_change_request_dropped` |

**2. `NatObservations` 无法表达「发了 CHANGE-REQUEST 但全无响应」**

新增 `sent_change_request` 字段。当探测已发出但没有任何来自变更端点
的响应时，filtering 判定为 `AddressAndPortDependent`（严格过滤），
而不是回退到标签推导。

**3. `from_stun_info` 在 confidence=0 时丢弃已观测的轴**

`filtering` 是直接测量得到的，与综合 confidence 无关。现在只要 filtering
已知就保留。

**4. birthday 把 256 个 socket 压缩成 8 个**

每个 socket 要打 32 个目标，而严格过滤下一个 socket 只有**最后一个**
destination 的映射能入站，32 个里 31 个不可达。改为使用全部可用 socket，
对齐上游 `L targets → L unique socket/target pairs`。

**5. stop 快照把自己标的 `Sweeping` 当成「别人赢了」**

导致第二波从不执行（`waves_started=1`，512 包里只发 256）。改为只有
`Retiring` 才停止，两波都能跑。

### 核心矩阵（5/5，全部 2 秒）

| 组合 | 结果 |
|---|---|
| `eim ↔ eim` | ✅ 2s |
| `eim ↔ random` | ✅ 2s |
| `step ↔ step` | ✅ 2s |
| `step ↔ random` | ✅ 2s |
| `random ↔ random` | ✅ 2s |

### strict 场景：根因已定位到结构性限制

经过完整插桩，剩余原因**不是接线缺失**：

1. 对称映射下每个端点在**自己的端口池**内分配：
   - A：`16000-16312`（313 个）
   - B：`26000-26316`（317 个）
   - **交集为 0**
2. 严格过滤只接受源地址等于「出站包所创建的那个映射」的回包；
3. 因此双方必须精确命中对方的 **listener 端口**。实测 B 的打洞目标里
   **不含 A 的 listener `16009`**。

**关键对照**：`eim ↔ eim` 在双侧 strict 下 **2s 通过**。这证明 nat-sim
的 strict 模式本身工作正常，问题特属于「对称映射 + 严格过滤」这一组合。

要解决，需要让双方在打洞前交换并确认对方的 listener 映射端口
（现有 `select_punch_listener` 已返回，但 B 侧未采纳进目标集合）。

### 质量门

| 项 | 结果 |
|---|---|
| `hole_punch` 单测 | **237 passed** |
| `easytier-core` 全量 | **1166 passed / 0 failed** |
| clippy `-D warnings` | 0 |
| fmt | 通过 |

### 新增 AGENTS.md

因多次 OOM 卡死，新增根目录 `AGENTS.md` 明确约束：

- **一次只跑一个 cargo 命令**，不并行 build/test/clippy；
- 始终 `CARGO_BUILD_JOBS=4`（或更小）；
- 中断后先清理残留 `cargo`/`rustc` 再继续。
