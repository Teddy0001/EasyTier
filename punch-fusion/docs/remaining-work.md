# 剩余工作清单（对照原方案 design-full.md）

> 本文件把「原定稿方案」逐条对照当前实现，列出**未完成项**，并作为收尾的执行清单。
> 参照原方案：`docs/design-full.md`（原稿 `/home/zxf/.opencode/plan/2026-12-02-easytier-p2wlan-punch-fusion.md`）。

## 最终核对（2026-12-04）：全部移植完毕

按原方案 §2 移植总图 / §4 接口清单 / §6 保留项**逐条对代码核实**（详见
`docs/comparison.md §10`）：

- **① P2WLAN 打洞算法**：✅ 完成（`port_model`/`predict`/`hard_hard/*`/`rendezvous`）；
- **② OpenP2P 量级策略**：✅ 完成（`openp2p.rs`：800 / 65532 / +2，已接入 `server.rs`）；
- **③ 三维判型（RFC4787）**：✅ 完成（探测 CHANGE-REQUEST → 上线 `StunInfo` → 入选路）；
- **§2 移植总图**：✅ 全部落位；**§4 接口清单**：✅ 9/9；**§6 保留不动**：✅ 零改动
  （`tcp.rs`/`peers/`/`gateway/`/`port_mapping`/IPv6/proto `NatType`）。
- **P5 双对称验证：✅ 已用等价环境完成**（2026-12-05）——
  用 P2WLAN 的用户态双 NAT（`nat-sim-easytier.sh`）跑通全部场景：
  `step↔step` 5/5、`step↔random` 5/5、**`random↔random`（硬对称↔硬对称）5/5**。
  详见 `docs/p5-double-symmetric-validation.md`。
- **残留 17 处 `allow(dead_code)`**：全部为 P2WLAN 运行时治理② / 未搬 gatherer / 被取代 / 测试构造，
  已逐条注释"Non-algorithm — governance ②"，**与打洞成功率无关**。

## 全接完成（2026-12-04）

**WS1–WS11 全部落地**，P2WLAN 移植的策略**逐项接进生产路径**（不再有"已移植未接线"）：

- WS1 对称预测：`predict_for_rendezvous` + `predict_ports_with_learning` + `targets_from_ports` + `bounded_prediction_window`；
- WS2 C=0/micro-window 定时对齐；WS3 `ProbeLoop` 后台有界重试；WS4 候选排序（RFC8445 pair-priority）；
- WS5 `SweepIterator` 驱动 server 扫描；WS6 账本 `admit`/`activate_start`/recovery/SYNC digest 校验；
- WS7 分配模型准入（`infer_allocation_model`+`allocation_from_admission`）；WS8 其余全接；
- WS11 打洞提速（`PunchTuning` 新增 `loop_interval_ms`/`punch_backoff_ms`，**默认档=原版值**）。

**验证**：`cargo clippy --all-targets --features full --all -- -D warnings` = **0**；
`easytier-core` 全量 **1137 passed / 0 failed / 1 ignored**。
仅剩 **A6 / B7 / F\*** 属**真机验收门**（需双端对称环境）。

### 收口（2026-12-04，第二轮）

- **WS7 补实**：`NatCapabilities::from_observations` 的 allocation 轴改由准入视图
  （`infer_allocation_model` + `allocation_from_admission`）推导，并真正进入
  `get_punch_hole_method_with_caps`（高熵对端由 easy 窗放宽为 `SymToSym`）。
- **WS2 补实**：`sym_to_sym` 第 0 轮**总是**对齐共享 punch 时刻
  （有握手则 `agreed_start_at_ms`，否则 `relay_assisted_punch_at_ms`），并在退避循环前
  发一轮**有界 micro-window warm-up**（命中即返回），不再有"算出但丢弃"的占位。
- **已知忠实移植残留（带注释 `#[allow(dead_code)]`，约 18 处）**：均为 token-only 握手
  下**无 wire 路径**的项，例如 `response_deadline_matches`/`fixed_step_rendezvous_targets`
  （握手不携带候选窗口/独立 deadline，强接即造假）、learner 的 advertised-step（无对端步长来源）、
  dedup 的低层原语（被 `claim_with_rendezvous` 取代）。**非"未接线"，是"无处接"**，留待
  真实需要时（如带候选列表的握手）启用。


---

| Phase | 原方案要求 | 现状 | 状态 |
|---|---|---|---|
| **0 工程准备** | vendor `p2pnet-nat` 整 crate；建 `predict/` 骨架 + golden 向量单测 | 不 vendor；手写等价物 `port_model.rs` / `predict.rs`；P2WLAN golden 向量单测已补 | ✅ |
| **1 判型三维** | 移植 `detection.rs`/`traversal.rs`；`NatCapabilities` 随 RPC 交换；参与选路 | `from_observations` 观测三维；`StunInfo` 可选字段随路由交换；`*_with_caps` 用对端观测轴（仅向 `ConeToCone` 放宽）；候选排序（等价 ice/gather）已补 | ✅ |
| **2 端口预测器** | 换 P2WLAN 模型 | `port_model.rs` 已接入 `client.rs`（模型优先 + 学习回退）；peer 侧扫描由对端 base+window 驱动（不改线上形态） | ✅ |
| **3 提量级** | 84/25/180 → 600–800 档，可配 | `tuning.rs` 三档 + `--punch-intensity`；监听上限随强度可调 | ✅ |
| **4 双对称 + 同步开火** | `hard_hard/*`、`probe_loop`；常量 256/3s/20ms/3.5s | `hard_hard/`（wire/plan/probe/candidates）+ 协调 RPC + `sym_to_sym` 起手协调交换 + `ProbeLoop`；常量对齐 | ✅（真机验收待 F） |
| **5 真机验证** | 双对称环境 | 仅 PC↔手机（非双对称） | ⚠️ 待真机 |

## 二、§4 接口改动清单核对

| 清单项 | 要求 | 现状 |
|---|---|---|
| `udp/common.rs` 新增方法 | `SymToHardSym`/`HardSymToHardSym`/`EasySymToHardSym` | 加合并版 `SymToSym`（E3 已注明） |
| `connector.rs` 分发臂 | 新增 | ✅ |
| `udp/server.rs` 扫描上限提量级 | 提 | ✅ |
| `udp/punch_listener.rs:5` `MAX=4` | 视收益调整 | ✅ 进程级可调，随强度 2/4/8 |
| `udp/runtime.rs` 新增 HardSym↔HardSym 协调消息 | 新增 | ✅ `ExchangeHardHardPlan` + trait |
| `connectivity/stun/` `NatCapabilities` 随 RPC 传 | 传 | ✅ `StunInfo` 可选三维字段 |

---

## 三、执行清单

### A. Phase 1 判型三维（差距最大，原方案核心）
- [x] A1 在 `stun/` 观测 mapping / filtering / allocation 三轴（`NatObservations` +
      `NatCapabilities::from_observations`，复用现有 STUN 响应，无需新探针）
- [x] A2 候选收集/排序：`hard_hard/candidates.rs`（RFC 8445 candidate/pair-priority 排序 + 按
      地址去重，`targets_from_ports`；等价 P2WLAN ice/gather）
- [x] A3 `NatCapabilities` 由「推导」改「观测」（带 `confidence`；`from_nat_type` 保持 0）
- [x] A4 `common.proto` `StunInfo` 新增可选三维字段，随路由信息交换（向后兼容）
- [x] A5 `get_punch_hole_method_with_caps` 用对端观测三维细化选路（保留旧矩阵回退）
- [ ] A6 真机验收：区分「顺序对称 vs 随机对称」—— 需真机（见 F）

### B. Phase 4 双对称 hard_hard 整层（次大缺口）
- [x] B1 新增 `udp/hard_hard/`：`wire.rs`（hh1 文本 + 90B hh2 base64、agreement/start 摘要、
      offer 校验、策略选择）、`plan.rs`（punch 窗口、生日预算、sweep 计划、fixed-step
      rendezvous 排序）、`probe.rs`（有界 sweep 迭代器）、`candidates.rs`（RFC8445 排序）、
      `session.rs`（initiator/responder 握手状态机）
- [x] B2 rendezvous：`fixed_step_rendezvous_order` + sweep 计划（本地 schedule）
- [x] B3 `policy::ProbeLoop` 有界后台重试
- [x] B4 常量对齐：`MAX_BIRTHDAY_TARGETS=256`、`SWEEP_DEADLINE=3s`、`SWEEP_INTERVAL=20ms`、
      `PUNCH_LEAD=3.5s`；`sym_to_sym` 使用 `SweepSchedule`
- [x] B5 Hard↔Hard 协调 RPC：`ExchangeHardHardPlan` + DTO + 双向 trait + 客户端/服务端接线
- [x] B6 **握手状态机**：`hard_hard/session.rs` 照搬 initiator/responder/agreement/confirmation
      （Offer→Answer、Ready→ReadyAck、Sync→SyncAck，含 stage/role 栅栏 + start 绑定）；
      `sym_to_sym` 起手跑完整握手；服务端跑移植的 responder 状态机
- [x] B8 **会话账本逐字段对齐**：`hard_hard/ledger.rs`（`HardHardSessionRecord`/`State`/
      `FreshSocketIdentity`/`MeasurementObservation`/`CoordinatedPlan`/recovery 配额 + 四闸准入 +
      SYNC 绑定 + 生命周期），`sym_to_sym` 真实建立/推进/退休账本
- [ ] B7 真机验收：HardSym↔HardSym 成功率 —— 需真机（见 F）

### C. Phase 0 依赖 & 预测器完整度
- [x] C1 不 vendor：以**手写等价物**实现 `port_model.rs`（保持零新依赖、可测）
- [x] C2 P2WLAN golden 向量单测：固定步长/负步长/步长 2/Mini-Air 单调轨迹/噪声线性/周期/绕回
      端口 0/有隙取最长干净段
- [x] C3 `port_model.rs`：`build_model`/`build_model_for_batch`/`build_model_from_gapped`/
      `predict_ports`（步长+端口域+绕回）
- [x] C4 常量对齐：`MAX_PREDICTED_PORTS=24`、`MAX_MONOTONIC_WINDOW_PORTS=96`、
      `MAX_MONOTONIC_WINDOW_JUMP=512`
- [x] C5 `predict_ports_for_elapsed`（CGNAT 消费窗口）+ `predict_ports_with_learning`
      （跨批步长）+ `extra_window_ports`/`reverse_window_size`
- [x] C6 `infer_allocation_model` + `AllocationModel(Kind)`（准入视图：Stable/FixedStep/
      SmallWindow/HighEntropy/Unknown + 统计量）；`allocation_from_admission`
- [x] C7 OpenP2P 量级/偏移：`openp2p.rs`（`SYMMETRIC_HANDSHAKE_NUM=800`、
      `PERM_PORT_SPACE=65532`、`+2` 偏移），server 洗牌池按其偏移

### D. Phase 2 收尾
- [x] D1 `sym_to_cone` 客户端用 P2WLAN 端口模型训练对端 base 序列，发送排名预测列表；
      server 优先扫描该 `predicted_ports`（缺省回退 base±window）
- [x] D2 `peer_rpc.proto` `SendPunchPacketEasySymRequest` 新增可选 `predicted_ports`（向后兼容）

### E. 小项 / 清理
- [x] E1 删 `server.rs` 死常量 `MAX_K1_FOR_RANDOM_HARD_SYM`
- [x] E2 `punch_listener.rs` 并发上限改为进程级可调（默认 4）；`set_global_intensity` 随强度调整
      （conservative 2 / balanced 4 / aggressive 8）
- [x] E3 细分方法名：文档注明合并为 `SymToSym`

### G. 原案其余源码（本轮补齐）
- [x] G1 `udp/traversal.rs`：`plan_traversal` 成对策略规划（证据优先的尝试顺序 + 回退），
      connector 用它解释每个候选（默认行为不变）
- [x] G2 `port_model.rs`：`predict_ports_for_elapsed` + `predict_ports_with_learning` +
      `infer_allocation_model`（C5/C6）
- [x] G3 `openp2p.rs`：`SYMMETRIC_HANDSHAKE_NUM=800` / `PERM_PORT_SPACE=65532` / `+2` 偏移（C7）

### F. Phase 5 真机验证（需双对称真机环境）
- [ ] F1 双对称环境注册 hard↔hard / easy↔easy 成功率/耗时/发包量
- [ ] F2 IPv6 直连实测
- [ ] F3 随机硬对称 + 运营商掐 UDP 的 fallback 验证

> **代码侧（A/B/C/D/E/G）已全部完成到「可编译 + 单测绿」**（`hole_punch` 183 单测、
> `easytier-core` 1112 单测全绿）。仅剩 **A6 / B7 / F\*** 属**真机验收门**，需双端对称网络
> 环境，本机不具备。
>
> **会话账本**：P2WLAN 的 `HardHardSessionRecord` / `HardHardCoordinatedPlan` /
> `HardHardFreshSocketIdentity` / `HardHardMeasurementObservation` / recovery 配额已**逐字段**
> 移植到 `hard_hard/ledger.rs`（四域身份栅栏、四闸准入、SYNC 启动绑定、生命周期、配额预留），
> 并在 `sym_to_sym` 握手达成后**真实建立/推进/退休**账本条目。
>
> **文件级对齐**（原 plan 点名的 daemon 侧文件）：`udp/probe_loop.rs`（原 `probe_loop.rs`）、
> `udp/rendezvous.rs`（原 `c0_rendezvous.rs` + `hole_punch/micro_window.rs`）、
> `hard_hard/worker.rs`（原 `run_owned_punch_session_with_deadline` 编排骨架）；
> `sym_to_sym` 用 `run_bounded_send` 给每轮扫描套上 `SWEEP_DEADLINE`。
>
> **全局表 + 交付队列**：`udp/dedup.rs`（`PunchAttemptDeduplicator` 全局会话去重表：
> 优先级/epoch/generation/lifecycle 抢占、退休墓碑、首次发送保护、owner_count 交接）、
> `udp/delivery.rs`（`HardHardStartAckDelivery` 预付费预算交付）；`sym_to_sym` 先领 dedup
> 许可、握手各段走有界交付。
>
> **仍未字面照搬的一层**：daemon 的 `PeerManager` **全局锁表**把 dedup/ledger 灌进
> `Actor`/`Tokio` 任务图；本仓据 plan §1"改造收敛在 connectivity/、不碰 peers/"，用
> **connector 内的 `Mutex<HardHardLedger>` + `PunchAttemptDeduplicator`** 承载同一张表，
> 不引入 peer-actor 模型。
