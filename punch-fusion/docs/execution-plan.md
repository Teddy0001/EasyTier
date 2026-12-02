# 执行计划（剩余改动）

> 原方案：`/home/zxf/.opencode/plan/2026-12-02-easytier-p2wlan-punch-fusion.md`
> 本文件把剩余工作拆成可执行任务，每项含：改动点 / 验收门 / 风险。
> **铁律：每个任务改完，必须跑 `test/regression.sh` + `test/net-regression.sh`，并在 `test/results.md` 记录。**

## 已完成（基线）

| 阶段 | 内容 | commit |
|---|---|---|
| P0 | 工程准备 | — |
| P3a | BothEasySym 窗口扫描 | `18a18864` |
| P3b | EasySym→Cone 宽度 50→256 | `e067c71b` |
| P2 | 自适应预测器（EWMA + 反向检测） | `05b3660f` |
| — | 回归机制（docs/test/脚本） | `2896c2ce` / `736d90a8` |

## 剩余任务总览

| ID | 任务 | 价值 | 风险 | 依赖 | 状态 |
|---|---|---|---|---|---|
| T1 | 量级旋钮（可配 + 评估） | 中 | 低 | — | 待做 |
| T2 | 双对称 HardSym↔HardSym | **高** | 高 | — | 待做 |
| T3 | 同步开火 rendezvous | 中 | 中 | T2 | 待做 |
| T4 | 判型三维（RFC4787） | 中 | 中 | — | 待做 |
| T5 | 真机验证（双对称） | 高 | — | 环境 | 待做 |
| T6 | 收尾（文档/CHANGELOG/可选 PR） | 低 | 低 | 全部 | 待做 |

---

## T1 — 量级旋钮（P3 收尾）

**目标**：把"激进度"做成可配项，默认保守，避免被运营商识别。

改动点：
- `udp/client.rs`：`UDP_ARRAY_SIZE_FOR_HARD_SYM`(84)、`UDP_ARRAY_SIZE_FOR_BOTH_EASY_SYM`(25)、`EASY_SYM_SCAN_WINDOW`(256) → 收敛为常量组，允许按配置上调。
- `udp/server.rs`：`MAX_K1_FOR_RANDOM_HARD_SYM`(180) 下限、`gen_range(600..800)` → 与客户端同源配置。

验收门：
- [ ] 单测：新配置值边界（0 / 极大）不 panic，候选数受 `MAX_PREDICTED_PORTS` 约束
- [ ] 真机 D1 用**默认值**跑，成功率/耗时**不劣于**基线（5/5，≤26s）
- [ ] 记录"提高旋钮"后的发包量变化（可选，量化用）

风险：调大扫描 → 运营商限速。**默认保持保守**，激进值只在硬对称时启用。

---

## T2 — 双对称 HardSym↔HardSym（最高价值）⭐

**目标**：把"两个对称 NAT 直接放弃"变成"尽力打 + 失败回落 relay"。

改动点：
- `udp/common.rs`：枚举加 `HardSymToHardSym`（以及 `EasySymToHardSym`）；`get_punch_hole_method` 里把 `None` 改为新方法；`can_punch_hole_as_client` 用 `peer_id` 小者发起。
- `udp/connector.rs:445`：`match` 新增分发臂 `hard_sym_to_hard_sym`。
- `udp/runtime.rs` + `rpc.rs` + `server.rs`：新增协调 RPC（协商有界 birthday 计划 + 同步时刻），两端 impl。
- 新增 `udp/hard_hard.rs`：有界 target 数（`HARD_HARD_MAX_BIRTHDAY_TARGETS=256` 量级）+ 端口洗牌扫描。

验收门：
- [ ] 单测：决策矩阵（hard↔hard / easy↔hard 不再返回 None）；协调消息编解码往返
- [ ] 单测：有界性（targets ≤ 上限；候选去重）
- [ ] 真机 D1 不回退（PC↔手机）
- [ ] **双对称真机**（需环境，见 T5）：hard↔hard 至少能"尝试"且失败正确回落 relay

风险：**最高**（移植胶水 + 被识别）。**必须可独立回退**（默认开关；失败不影响既有路径）。

---

## T3 — 同步开火 rendezvous

**目标**：双端对齐发包时刻，减少无效探测（提升 T2 成功率）。

改动点：
- 复用 EasyTier peer RPC 的 RTT，计算两端共享的"开火时刻"。
- 在 `udp/hard_hard.rs` 里按该时刻开始扫描窗口。

验收门：
- [ ] 单测：时刻计算（RTT 对齐、时钟偏斜容差）
- [ ] 真机 D1 不回退

风险：中。与 T2 同属"新增路径"，共用开关。

---

## T4 — 判型三维（RFC4787）

**目标**：把判型从"Easy/Hard 二分"升级为 mapping × filtering × allocation 三维，让策略选择更准。

改动点：
- `connectivity/stun/`：新增 `NatCapabilities { mapping, filtering, allocation, confidence }`（旁路结构，**不动 proto `NatType`**）。
- 移植 P2WLAN `detection.rs` / `traversal.rs` 的判定逻辑。
- 通过现有 RPC 携带 `NatCapabilities`（新增字段，向后兼容）。

验收门：
- [ ] 单测：三类判定（全锥/受限/对称；顺序/随机分配）
- [ ] 真机：手机判为 `SymmetricEasyInc`、PC 判为 `PortRestricted`（与现状一致）
- [ ] 真机 D1 不回退

风险：中。判型错误会误导策略 —— 保留旧 `NatType` 作为回退。

---

## T5 — 真机验证（双对称）

**前提**：需要**双端对称**环境（两台手机流量 / 手机 + 热点）。

验收门：
- [ ] hard↔hard：记录成功率、耗时、发包量（**这是 T1/T2/T3 收益的唯一真实度量**）
- [ ] easy↔easy：验证窗口预测 vs 旧固定窗口（对照）
- [ ] 失败时正确回落 relay

---

## T6 — 收尾

- [ ] `docs/progress.md` / `test/results.md` 完整
- [ ] 汇总 CHANGELOG（相对 `dbd665d2`）
- [ ] 可选：整理为 PR 或保留分支

---

## 执行顺序与检查点

```
T1  →  T2  →  T3  →  T4  →  T5  →  T6
```

**每项完成的检查点（不可跳过）：**

1. `bash punch-fusion/test/regression.sh`（A/B/C）
2. 交叉编译 aarch64 → 部署手机；x86_64 → PC
3. `bash punch-fusion/test/net-regression.sh 5`（D1/D2）
4. `test/results.md` 追加结果行；`docs/progress.md` 更新状态
5. `git commit`（独立提交，便于回退）

**回退策略**：每个任务独立提交；T2/T3 走**默认关闭的开关**，开关关 = 旧行为，确保可一键回退。

---

## 决策待定项

- T1 默认值：保守（现状）还是适度提高？
- T2 开关默认：**默认开**（尽力打）还是**默认关**（完全兼容旧行为）？→ 建议默认开 + 失败自动回落。T2/T3 + T4 组合的优先级是否调整（T4 前置能让 T2 的策略更准）。
