# 剩余工作清单（对照原方案 design-full.md）

> 本文件把「原定稿方案」逐条对照当前实现，列出**未完成项**，并作为收尾的执行清单。
> 参照原方案：`docs/design-full.md`（原稿 `/home/zxf/.opencode/plan/2026-12-02-easytier-p2wlan-punch-fusion.md`）。

## 一、逐 Phase 对照（收尾后）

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
      rendezvous 排序）、`probe.rs`（有界 sweep 迭代器）
- [x] B2 rendezvous：`fixed_step_rendezvous_order` + sweep 计划（本地 schedule）
- [x] B3 移植 `probe_loop.rs` 后台低速重试：`policy::ProbeLoop`（有界重试间隔 + 次数预算，
      禁用条件与 P2WLAN 一致）
- [x] B4 常量对齐：`MAX_BIRTHDAY_TARGETS=256`、`SWEEP_DEADLINE=3s`、`SWEEP_INTERVAL=20ms`、
      `PUNCH_LEAD=3.5s`；`sym_to_sym` 使用 `SweepSchedule`
- [x] B5 Hard↔Hard 协调 RPC：`peer_rpc.proto` 新增 `ExchangeHardHardPlan`（携带 hh1/hh2 不透明
      令牌）；`runtime` 新增 DTO + 双向 trait；`rpc` 客户端/服务端接线，服务端对可解析的 offer
      回 hh2 answer（含自身观测轴）；`sym_to_sym` 起手做真实协调交换并记录达成策略
- [ ] B6 真机验收：HardSym↔HardSym 成功率 —— 需真机（见 F）

### C. Phase 0 依赖 & 预测器完整度
- [x] C1 不 vendor：以**手写等价物**实现 `port_model.rs`（保持零新依赖、可测）
- [x] C2 P2WLAN golden 向量单测：固定步长/负步长/步长 2/Mini-Air 单调轨迹/噪声线性/周期/绕回
      端口 0/有隙取最长干净段
- [x] C3 `port_model.rs`：`build_model`/`build_model_for_batch`/`build_model_from_gapped`/
      `predict_ports`（步长+端口域+绕回）
- [x] C4 常量对齐：`MAX_PREDICTED_PORTS=24`、`MAX_MONOTONIC_WINDOW_PORTS=96`、
      `MAX_MONOTONIC_WINDOW_JUMP=512`

### D. Phase 2 收尾
- [x] D1 评估：peer 侧扫描由**对端广告的 base + window** 驱动，本地侧已用 `ModeledPortPredictor`
      预测（模型优先 + 学习回退）；不再改动线上扫描形态

### E. 小项 / 清理
- [x] E1 删 `server.rs` 死常量 `MAX_K1_FOR_RANDOM_HARD_SYM`
- [x] E2 `punch_listener.rs` 并发上限改为进程级可调（默认 4）；`set_global_intensity` 随强度调整
      （conservative 2 / balanced 4 / aggressive 8）
- [x] E3 细分方法名：文档注明合并为 `SymToSym`

### F. Phase 5 真机验证（需双对称真机环境）
- [ ] F1 双对称环境注册 hard↔hard / easy↔easy 成功率/耗时/发包量
- [ ] F2 IPv6 直连实测
- [ ] F3 随机硬对称 + 运营商掐 UDP 的 fallback 验证

> 代码侧（A/B/C/D/E）已完成到「可编译 + 单测绿」；**A6/B6/F\*** 属真机验收门，
> 需双端对称网络环境，本机不具备。
