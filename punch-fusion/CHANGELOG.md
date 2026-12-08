# CHANGELOG（相对基线 `origin/main` = `dbd665d2`）

分支：`feat/p2wlan-punch`

## 新增能力

| 任务 | 提交 | 内容 |
|---|---|---|
| T1 | `8dd2d945` | **可调打洞强度**：`PunchTuning` 三档预设（conservative / **balanced 默认** / aggressive）+ 进程级 `PunchIntensity`。默认 = 历史 EasyTier 数值，行为不变。 |
| T2 | `005c2da9` | **双对称可打**：`UdpPunchClientMethod::SymToSym`；`easy↔hard`、`hard↔hard` 由 `None`（放弃）→ 有界随机扫描；低 peer_id 发起。开关复用现有 `disable_sym_hole_punching`（默认关=允许）。 |
| T3 | `f163c723` | **rendezvous 同步开火**：`SendPunchPacketHardSymRequest.start_delay_ms`（可选，缺省 0=旧行为）；两端按共享 lead 对齐发送窗口（balanced 300ms）。 |
| T4 | `f163c723` | **RFC 4787 三维判型**：`NatCapabilities { mapping, filtering, allocation }`，从现有 `NatType` 推导（不新增探测、**不动线上 `NatType`**）；决策点输出诊断。 |
| — | `05b3660f` | **自适应端口预测器**（P2WLAN 移植）：步长 EWMA + 反向检测，接入 `BothEasySym`，跨轮持久。 |
| — | `18a18864` | `BothEasySym` 由 ±20 单点 → 外扩交织窗口扫描。 |
| — | `e067c71b` | `EasySym→Cone` 扫描宽度 50 → 256；扫描函数提到公共模块。 |
| T9 | `06b6d408` | **P2WLAN 端口分配模型移植**：`port_model.rs`（FixedStep/Linear/NoisyLinear/MonotonicWindow/Periodic/Stable/Unpredictable + 有隙批降级）；`ModeledPortPredictor` 模型优先、学习回退；常量对齐 24/96/512。 |
| T10 | `43d9be26` | **三维判型上线（观测）**：`NatCapabilities::from_observations`（mapping 由跨目的端口稳定性、filtering 由 CHANGE-REQUEST、allocation 由端口模型）；`common.proto` `StunInfo` 新增可选三维字段随身；`get_punch_hole_method_with_caps` 用对端观测轴把"标签对称但实测锥形"的对端放行 `ConeToCone`；未观测（confidence=0）回退旧矩阵。 |
| T11 | `5ba231e3` | **Hard↔Hard 可移植核心**：`udp/hard_hard/`（hh1 文本 + 90B hh2 base64 编解码、offer 校验、策略选择、punch 窗口、生日预算、sweep 计划与有界迭代器、fixed-step rendezvous 排序）；`sym_to_sym` 用 `SweepSchedule` 取统一常量。 |
| T12 | `13b48e70` | **候选排序 + golden 向量 + 监听上限可调**：`hard_hard/candidates.rs`（RFC 8445 pair-priority 排序/去重，等价 P2WLAN ice/gather）；`port_model` golden 向量单测；`punch_listener` 上限进程级可调（随强度 2/4/8）。 |
| T13 | `c181c29d` | **Hard↔Hard 协调 RPC + 后台重试**：`peer_rpc.proto` `ExchangeHardHardPlan`（hh1/hh2 不透明令牌）；`runtime`/`rpc`/`server` 双向接线，服务端对可解析 offer 回 hh2 answer；`sym_to_sym` 起手真实协调交换；`policy::ProbeLoop` 有界后台重试。 |
| T14 | `port_model` | **P2WLAN 预测器补全**：`predict_ports_for_elapsed`（CGNAT 消费窗口）+ `predict_ports_with_learning`（跨批步长）+ `infer_allocation_model`（准入视图）。 |
| T15 | — | **OpenP2P 量级/偏移**：`openp2p.rs`（800 / 65532 / `+2`），server 洗牌池按其偏移。 |
| T16 | — | **端口预测上线**：`SendPunchPacketEasySymRequest.predicted_ports`（可选）；client 训练端口模型并发送排名窗口，server 优先扫描。 |
| T17 | — | **Hard↔Hard 握手状态机**：`hard_hard/session.rs`（initiator/responder/agreement/confirmation，Offer/Ready/Sync 三段栅栏），`sym_to_sym` 起手跑完整握手，服务端跑 responder。 |
| T18 | — | **成对策略规划**：`traversal.rs` `plan_traversal`（证据优先的策略顺序 + 回退），connector 用它解释每个候选（默认行为不变）。 |
| T19 | — | **Hard↔Hard 会话账本逐字段对齐**：`hard_hard/ledger.rs`（`HardHardSessionRecord`/`State`/`FreshSocketIdentity`/`MeasurementObservation`/`CoordinatedPlan`/recovery 配额 + 四闸准入 + SYNC 启动绑定 + 生命周期），`sym_to_sym` 真实建立/推进/退休账本。 |
| T20 | — | **文件级对齐 daemon 侧**：`udp/probe_loop.rs`（后台重试 + runner）、`udp/rendezvous.rs`（c0_rendezvous + micro_window 的共享 punch_at_ms/lead/micro-window）、`hard_hard/worker.rs`（`run_owned_punch_session_with_deadline` 编排骨架 + 取消）；`sym_to_sym` 用 `run_bounded_send` 给每轮扫描套 `SWEEP_DEADLINE`。 |
| T21 | — | **全局去重表 + 交付队列**：`udp/dedup.rs`（`PunchAttemptDeduplicator`：优先级/epoch/generation/lifecycle 抢占、退休墓碑、首次发送保护、owner_count 交接）、`udp/delivery.rs`（`HardHardStartAckDelivery` 预付费预算交付）；`sym_to_sym` 先领 dedup 许可、握手各段有界交付。 |

## 工程/回归设施

| 提交 | 内容 |
|---|---|
| `2896c2ce` | `punch-fusion/`：docs + test 清单 + 回归脚本 |
| `736d90a8` | 回归结果记录 + 脚本路径修正 |
| `72d8d3f0` | 执行计划 |
| `40513108` | 最终验收结果 |
| (T7) | `easytier-core --punch-intensity` + `punch-fusion/web/`（本机 Web 控制面板） |

## T7：本机 Web 控制面板（替代 App）

- **core**：新增 `--punch-intensity {conservative|balanced|aggressive}`（env `ET_PUNCH_INTENSITY`），启动时经 `set_global_intensity` 生效。
- **面板**（`punch-fusion/web/`，零第三方依赖）——**已删除**，被官方 UI 桥取代（见 T8）：
  - `panel.py`：托管一个 `easytier-core` 进程 + 用 `easytier-cli -o json` 读所有状态 + REST API。
  - `index.html`：单文件、暗色、手机友好，6 Tab（状态/路由/转发/安全/日志/设置）。
  - `deploy.sh`：双端（PC / 手机 PRoot）一键部署。
- **实测**：PC 面板全 API ✅、强度切换生效（进程 argv 实测变化）✅、手机面板 ✅、
  **PC↔手机经面板各自启动的 core 打洞直连 33ms（双向确认 cost=p2p, tun=tcp,udp）** ✅。

## 明确未改动（避免回归）

TCP 打洞、IPv6、UPnP/NAT-PMP、`peers/`、`gateway/`、native 层、proto `NatType` 枚举与线上格式。

## 兼容性

- T3 的 `start_delay_ms` 为 proto3 `optional`：旧对端不支持时缺省=0，即**立即开火**（旧行为）。
- T1/T2/T4 不改变默认行为：默认强度=历史值；`SymToSym` 仅在双方均为对称时启用，失败仍回落 relay。
- T4/T10 的三维：`from_nat_type` 纯推导（confidence=0，仅诊断）；`from_observations` 才带观测证据。
- T10 的 `StunInfo` 三维字段为 proto3 `optional`，旧对端不广告 → `from_stun_info` 回退单标签；选路仅在**观测置信**且**只向 `ConeToCone` 放宽**（该法所有客户端都执行），不把标签对称的对端改画成别的对称法。
- T11 的 `hard_hard::wire` 是保留命名空间（`hh<digits>:`）：未知版本被拒绝，不会误当普通候选。

## 已知盲区（待环境）

- **双端对称真机实测**（hard↔hard / easy↔easy 成功率、耗时、发包量）——需两台对称端。
- IPv6 直连实测。
- 随机硬对称 + 运营商掐 UDP 的 fallback 验证（预期 relay）。

## 收尾：全量移植完成（2026-12-04）

按原方案逐条核实（`docs/comparison.md §10`、`docs/remaining-work.md`）：

- **① P2WLAN 打洞算法** ✅：`port_model`/`predict`/`hard_hard/*`/`rendezvous`/`probe_loop`；
- **② OpenP2P 量级策略** ✅：`openp2p.rs`（`SYMMETRIC_HANDSHAKE_NUM=800` / `PERM_PORT_SPACE=65532` / `+2`）；
- **③ 三维判型** ✅：探测（CHANGE-REQUEST）→ 上线（`StunInfo` optional 三维）→ 选路（`with_caps`）；
- **§4 接口清单 9/9**、**§6 保留项零改动**（`tcp.rs`/`peers/`/`gateway`/IPv6/`NatType`）;
- 新增接线：定步长两相对齐（`fixed_step_rendezvous_targets`）、预测窗口经 hard-sym 请求交换、
  `response_deadline_matches` 握手校验；
- 残留 17 处 `allow(dead_code)` 全部注释为 **"Non-algorithm — governance ②"**（P2WLAN 运行时治理/未搬
  gatherer/被取代/测试，与成功率无关）；
- **唯一未闭环 = P5 双对称真机实测**（需环境）。

验证：`cargo clippy --all-targets --features full --all -- -D warnings` = 0；
`easytier-core` 全量 1137 passed / 0 failed / 1 ignored。
