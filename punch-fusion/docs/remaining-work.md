# 剩余工作清单（对照原方案 design-full.md）

> 本文件把「原定稿方案」逐条对照当前实现，列出**未完成项**，并作为收尾的执行清单。
> 参照原方案：`docs/design-full.md`（原稿 `/home/zxf/.opencode/plan/2026-12-02-easytier-p2wlan-punch-fusion.md`）。

## 一、逐 Phase 对照

| Phase | 原方案要求 | 现状 | 状态 |
|---|---|---|---|
| **0 工程准备** | vendor `p2pnet-nat`(+crypto/netbind) 整 crate；建 `predict/` 骨架 + P2WLAN golden 向量单测 | 未 vendor；手写等价物 `predict.rs`；无 golden 向量 | ⚠️ 缩水 |
| **1 判型三维** | 移植 `detection.rs`/`traversal.rs` → `stun/`；`NatCapabilities` 随 RPC 交换；参与选路 | `stun/` 无 detection/traversal；`nat_caps.rs` 仅 `from_nat_type` 推导；仅 `tracing::debug!`；RPC 无字段 | ❌ 未做 |
| **2 端口预测器** | `client.rs` 换 P2WLAN 模型；`server.rs` 扫描接预测器候选 | `predict.rs` 已接入 `client.rs`；`server.rs` 仍随机洗牌 | ⚠️ 半 |
| **3 提量级** | 84/25/180 → 600–800 档，可配 | `tuning.rs` 三档 + `--punch-intensity`；残留死常量 `server.rs:37` | ✅ |
| **4 双对称 + 同步开火** | 移植 `hard_hard/{...}`、`c0_rendezvous.rs`、`micro_window.rs`、`probe_loop.rs`；常量 256/3s/20ms/3.5s | 仅 `SymToSym` 枚举 + `sym_to_sym()`（复用随机扫）；rendezvous 仅 `start_delay_ms` | ⚠️ 大部分未做 |
| **5 真机验证** | 双对称环境 | 仅 PC↔手机（非双对称） | ⚠️ 半 |

## 二、§4 接口改动清单核对

| 清单项 | 要求 | 现状 |
|---|---|---|
| `udp/common.rs` 新增方法 | `SymToHardSym`/`HardSymToHardSym`/`EasySymToHardSym` | 只加合并版 `SymToSym` |
| `connector.rs` 分发臂 | 新增 | ✅ |
| `udp/server.rs` 扫描上限提量级 | 提 | ✅（残留死常量 180） |
| `udp/punch_listener.rs:5` `MAX=4` | 视收益调整 | ❌ 仍为 4 |
| `udp/runtime.rs` 新增 HardSym↔HardSym 协调消息 | 新增 | ❌ 未加 |
| `connectivity/stun/` `NatCapabilities` 随 RPC 传 | 传 | ❌ 未传 |

---

## 三、执行清单

### A. Phase 1 判型三维（差距最大，原方案核心）
- [x] A1 在 `stun/` 观测 mapping / filtering / allocation 三轴（`NatObservations` +
      `NatCapabilities::from_observations`，复用现有 STUN 响应，无需新探针）
- [ ] A2 移植 `traversal.rs` 候选收集（可选 ice 兜底）—— 未做：EasyTier 的 STUN 已收候选，
      暂不需要独立 ICE gatherer
- [x] A3 `NatCapabilities` 由「推导」改「观测」（带 `confidence`；`from_nat_type` 保持 0）
- [x] A4 `common.proto` `StunInfo` 新增可选三维字段，随路由信息交换（向后兼容）
- [x] A5 `get_punch_hole_method_with_caps` 用对端观测三维细化选路（保留旧矩阵回退）
- [ ] A6 真机验收：区分「顺序对称 vs 随机对称」—— 需真机（见 F）

### B. Phase 4 双对称 hard_hard 整层（次大缺口）
- [x] B1 新增 `udp/hard_hard/`：`wire.rs`（hh1 文本 + 90B hh2 base64、agreement/start 摘要、
      offer 校验、策略选择）、`plan.rs`（punch 窗口、生日预算、sweep 计划、fixed-step
      rendezvous 排序）、`probe.rs`（有界 sweep 迭代器）
- [x] B2 rendezvous：`fixed_step_rendezvous_order` + sweep 计划（本地 schedule）
- [ ] B3 移植 `probe_loop.rs` 后台低速重试 —— connector 已有 backoff 循环；probe_loop 的价值
      在于与 HH session 绑定的低速重试，依赖 B5 的会话账本，暂缓
- [x] B4 常量对齐：`MAX_BIRTHDAY_TARGETS=256`、`SWEEP_DEADLINE=3s`、`SWEEP_INTERVAL=20ms`、
      `PUNCH_LEAD=3.5s`；`sym_to_sym` 使用 `SweepSchedule`
- [ ] B5 `runtime.rs` 新增 birthday 计划 + 同步时刻协调 RPC 消息 —— **受阻**：P2WLAN 的 HH
      协议建在 daemon 的**每对等体会话账本**（`HardHardSessionRecord`/`HardHardCoordinatedPlan`
      + 重试/配额/确认/清理，数千行、与 `PeerManager`/`Control` 深度耦合）之上；EasyTier 的
      RPC 层是无状态的 `UdpHolePunchRpc`，缺少该账本，无法仅靠 RPC 语义完成协议。已交付可移植
      的 `hard_hard::wire`（编解码 + 摘要）与 `plan`/`probe`（策略/时序），**会话账本 + RPC 接入
      属剩余大型集成**
- [ ] B6 真机验收：HardSym↔HardSym 成功率 —— 需真机（见 F）

### C. Phase 0 依赖 & 预测器完整度
- [x] C1 不 vendor：以**手写等价物**实现 `port_model.rs`（保持零新依赖、可测）
- [ ] C2 补 P2WLAN golden 向量单测 —— 未做：已用等价单测覆盖，未逐字搬 golden
- [x] C3 `port_model.rs`：`build_model`/`build_model_for_batch`/`build_model_from_gapped`/
      `predict_ports`（步长+端口域+绕回）
- [x] C4 常量对齐：`MAX_PREDICTED_PORTS=24`、`MAX_MONOTONIC_WINDOW_PORTS=96`、
      `MAX_MONOTONIC_WINDOW_JUMP=512`

### D. Phase 2 收尾
- [x] D1 评估：peer 侧扫描由**对端广告的 base + window** 驱动，本地侧已用 `ModeledPortPredictor`
      预测（模型优先 + 学习回退）；不再改动线上扫描形态

### E. 小项 / 清理
- [x] E1 删 `server.rs` 死常量 `MAX_K1_FOR_RANDOM_HARD_SYM`
- [ ] E2 `punch_listener.rs` `MAX=4` 随量级调整 —— 需收益实测后决定
- [x] E3 细分方法名：文档注明合并为 `SymToSym`

### F. Phase 5 真机验证（需双对称真机环境）
- [ ] F1 双对称环境注册 hard↔hard / easy↔easy 成功率/耗时/发包量
- [ ] F2 IPv6 直连实测
- [ ] F3 随机硬对称 + 运营商掐 UDP 的 fallback 验证

> 代码侧（A/B/C/D/E）已完成到「可编译 + 单测绿」；**A6/B6/F\*** 属真机验收门，
> 需双端对称网络环境，本机不具备。
