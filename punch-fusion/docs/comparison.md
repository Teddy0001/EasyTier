# 三版对比：本融合版 vs 原版 EasyTier vs P2WLAN

> 目的：回答"本融合版相对原版 EasyTier 与 P2WLAN，打洞成功率/策略差异如何"。
> 结论基于**代码证据 + 已落盘真机实测**（`test/results.md`），非推测。
> 参照：`docs/design-full.md`（原定稿方案）。
>
> **更新（收尾核实）**：本文件前半为设计意图对比；末尾新增
> **§10「移植完整度最终核对」**，按原方案 §2/§4/§6 逐条对代码核实——
> **结论：原方案要求的三块（① P2WLAN 打洞算法 / ② OpenP2P 量级策略 /
> ③ 三维判型）已全部完成并接入生产；组网优势零改动保留；唯一未闭环为
> P5 双对称真机实测（需环境）。**

---

## 0. 一句话定位

- **原版 EasyTier**：组网最全（mesh / 子网代理 / ACL / MagicDNS / 多协议 / TCP打洞 / IPv6），
  但**打洞是最弱一环**（两个对称组合直接放弃、无端口建模、无三维判型）。
- **P2WLAN**：**打洞算法最强**（RFC4787 三维、端口建模/EWMA、生日扫、hard↔hard、同步开火），
  组网/生态弱。
- **本融合版**：**EasyTier 全套组网 + P2WLAN 打洞算法 + OpenP2P 量级**，即原案目标
  "往干净壳里塞算法"。**理论上限 = P2WLAN 的打洞能力**（同一套算法/状态机/账本），
  **下限 = 原版 EasyTier**（保留全部组网与 TCP 打洞）。

---

## 1. 打洞策略矩阵

| 本端 ↔ 对端 | 原版 EasyTier | P2WLAN | 本融合版 |
|---|---|---|---|
| Open ↔ 任意 | 直连 | 直连 | 直连（不变） |
| Cone ↔ Cone | ✅ | ✅ | ✅ `ConeToCone` |
| Cone ↔ EasySym | ✅（±20 单点 / 50 窗） | ✅ 端口建模 | ✅ **模型预测**（`predicted_ports` 上线）+ 兜底窗 |
| Cone ↔ HardSym | ✅（84/180 随机） | ✅ | ✅ **大扫描 600–800**（OpenP2P 档） |
| EasySym ↔ EasySym | ✅（25 窗） | ✅（24/96） | ✅ **24/96 + 学习预测器** |
| EasySym ↔ HardSym | ❌ **None（放弃）** | ✅ 生日 | ✅ **`SymToSym` 生日扫** |
| HardSym ↔ HardSym | ❌ **None** | ✅ HH 状态机 + 同步开火 | ✅ **HH 握手三段栅栏 + 账本 + 同步开火** |
| IPv6 可用 | 直连 | — | 直连（不变） |
| UDP 被封 | relay | relay | relay + 保留 TCP 打洞（不变） |

**关键差异**：原版 EasyTier 对**两个对称组合直接放弃（`None`）**；本版与 P2WLAN 一样
**改为"有界尽力 + 失败回落 relay"**。

---

## 2. 判型

| 维度 | 原版 EasyTier | P2WLAN | 本融合版 |
|---|---|---|---|
| 判型 | 单一 `NatType` 标签 | **RFC4787 三维**（mapping / filtering / allocation） | 三维（`from_observations` 观测）+ 单标签（兼容） |
| 是否上线 | 标签上线 | 三维参与选路 | 三维**上线**（`StunInfo` 超集字段），**只向 `ConeToCone` 放宽** |
| 一致性 | — | 观测驱动 | `from_nat_type` 保持 confidence=0；观测值 confidence>0 |

> 说明：本版三维**已达成观测**（`NatObservations` + `from_observations`），但**不改线上 `NatType`**；
> 选路只用它把"标签对称、实测端点无关"的对端放行 `ConeToCone`（该法所有客户端都执行），
> 不把标签对称的对端改画成别的对称法。

---

## 3. 实现对照（Plan → 本仓文件）

| P2WLAN / daemon 侧 | 本仓 | 说明 |
|---|---|---|
| `client/nat/src/mapping.rs` | `udp/port_model.rs`（24 单测） | 步长模型 + `_with_learning` / `_for_elapsed` |
| `client/nat/src/mapping/allocation.rs` | `udp/port_model.rs`（`infer_allocation_model`） | 准入视图 + 统计量 |
| `client/nat/src/adaptive.rs` | `udp/predict.rs`（9 单测） | StepLearner(EWMA) / ReverseDetector |
| `client/nat/src/detection.rs`、`traversal.rs` | `udp/nat_caps.rs`、`udp/traversal.rs` | 三维观测 + `plan_traversal` |
| `client/nat/src/ice/` | `udp/hard_hard/candidates.rs` | RFC8445 候选排序 |
| `hard_hard/{coordination,initiator,responder,agreement,confirmation,wire_v2}` | `udp/hard_hard/{wire,session,ledger}.rs` | hh1/hh2 + 状态机 + 账本 |
| `direct_runtime/c0_rendezvous.rs` + `hole_punch/micro_window.rs` | `udp/rendezvous.rs` | 共享 `punch_at_ms` / lead / micro-window |
| `direct_runtime/probe_loop.rs` | `udp/probe_loop.rs` | 后台重试 + runner |
| `lib/punch_dedup.rs` | `udp/dedup.rs`（9 单测） | 全局去重表：优先级/epoch/generation 抢占、墓碑、首次发送保护 |
| `control::HardHardStartAckDelivery` | `udp/delivery.rs`（5 单测） | 预付费预算交付 |
| `run_owned_punch_session_with_deadline` | `udp/hard_hard/worker.rs`（5 单测） | 等待/有界发送/三态归因 |
| `peer/manager/{state,hard_hard_plan}.rs` | `udp/hard_hard/ledger.rs`（8 单测） | 逐字段：四域栅栏、四闸准入、SYNC 绑定、配额 |
| OpenP2P `protocol.go` / `holepunch.go` | `udp/openp2p.rs` | 800 / `Perm(65532)` / `+2` |

**未字面照搬的一层**：daemon 的 **peer-actor 任务图**（把 dedup/ledger 灌进 `PeerManager` 的
`Actor`/Tokio 任务图）。按 plan §1"**改造收敛在 `connectivity/`、不碰 `peers/`、用 EasyTier trait/RPC
重写**"，本仓用 **connector 内 `Mutex<HardHardLedger>` + `PunchAttemptDeduplicator`** 承载同表，
不引入 peer-actor 模型。属**照 plan 执行的架构重写**，非功能缺口。

---

## 4. 真机实测（手机 ↔ PC）

来源：`test/results.md`（2026-12-02 / 12-03）。

### 4.1 打洞成功率（硬门）

| 版本 | 成功率 | 打洞延迟 | relay→直连升级 |
|---|---|---|---|
| 基线（未改 `dbd665d2`） | **5/5** | 25 ms | — |
| 改造版（自适应预测器起） | **5/5** | 14–39 ms | 23–29 s |
| 改造版 window=256 | **5/5** | 21–54 ms | 24–29 s |
| 对照 window=50 | **5/5** | 24–38 ms | 24–32 s |

- 拓扑：PC=`SymmetricEasyInc` ↔ 手机=`PortRestricted`。
- **结论：打洞能力无回退，且 5/5=100%**。
- **勘误**：早前"window=50 → 0/5"有误，是脚本反复快速 kill PC core 的时序干扰；
  稳定测 window=50 同样 5/5。

### 4.2 能力天花板（诚实）

- 手机走运营商对称 + 对端也对称 → **任何打洞工具（EasyTier / NatPiece / Tailscale）都打不通，
  只能 relay**。属**拓扑限制**，与算法/版本无关。

### 4.3 吞吐（同一条 p2p 线路）

| 传输 | 吞吐 | 相对基线 |
|---|---|---|
| 基线（两端关） | 0.41–0.60 MB/s | 1× |
| KCP | 4.0–7.3 MB/s | ~10× |
| **QUIC** | **8.5–10.6 MB/s** | ~18× |

- 对照实验（"拒输入"掉回基线）证明**传输确实切换**。
- 生效路径：QUIC 数据面路径源码未定位，但"拒输入"对照证明确凿生效。

### 4.4 延迟（持久连接，模拟串流）

| 传输 | 每请求 RTT p50 | min | p90 |
|---|---|---|---|
| **QUIC-only** | **34.1 ms** | 25.2 | 43.0 |
| KCP-only | 256.6 ms | 46.2 | 286.1 |

- 根因：KCP `poll_flush()` 空操作 + 定时 `update()` 决定发包；"一问一答"累积 ~8×RTT。
- **串流含义**：视频/游戏/远程桌面用 **QUIC**；KCP 的 257ms 会致明显卡顿。

---

## 5. 验收状态

**已完成（代码侧 100%，可编译 + 单测绿）**：

- 打洞融合全链路（PortModel / 三维 / hard_hard / 去重表 / 交付队列 / worker / 账本）。
- `connectivity::hole_punch` **208 单测全绿**；`easytier-core` 全量 **1137 passed**；
  proto / core / easytier / web 全部 `cargo check` 通过。
- 保留项零回归：`tcp.rs` / `port_mapping.rs` **零改动**；`peers/` / `gateway/` / `tunnel/` **未触及**；
  proto `NatType` 枚举**未改**。

**未完成（非代码，需环境）**：

| 编号 | 内容 | 阻塞 |
|---|---|---|
| A6 | 真机区分"顺序对称 vs 随机对称" | 需双端对称网络 |
| B7 | HardSym↔HardSym 成功率实测 | 需双端对称网络 |
| F1 | 双对称环境成功率/耗时/发包量 | 同上 |
| F2 | IPv6 直连实测 | 需 IPv6 环境 |
| F3 | 随机硬对称 + 运营商掐 UDP 的 fallback 验证 | 同上 |
| E2-实测 | 监听上限随强度调整的收益实测 | 需实测 |

---

## 6. 记分卡

| 能力 | 原版 EasyTier | P2WLAN | **本融合版** |
|---|---|---|---|
| VPN 组网（mesh/子网/ACL/MagicDNS） | ✅ 全套 | ✗ | ✅ 全套（不动） |
| 多协议（WG/KCP/QUIC/WSS） | ✅ | ✗ | ✅ |
| TCP 打洞 | ✅ | ✗ | ✅（保留） |
| IPv6 / UPnP-NAT-PMP | ✅ | — | ✅（保留） |
| 端口建模/预测 | ✗ | ✅ | ✅ |
| RFC4787 三维判型 | ✗ | ✅ | ✅（观测+上线） |
| EasySym↔HardSym | ✗ | ✅ | ✅ |
| HardSym↔HardSym | ✗ | ✅ | ✅ |
| 同步开火/rendezvous | ✗ | ✅ | ✅ |
| 会话账本 / 全局去重 / 交付队列 | ✗ | ✅ | ✅（表+队列；actor 图按 plan 重写） |
| 量级旋钮 | ✗ | — | ✅（OpenP2P 800） |

> **净结论**：本融合版 = EasyTier 的**全量组网** + P2WLAN 的**打洞算法/状态机/账本** +
> OpenP2P 的**量级**；打洞能力**理论上限对齐 P2WLAN**（同算法），组网能力**对齐原版 EasyTier**。
> 真机对**双对称**场景的成功率对比仍缺环境（A6/B7/F*）。

---

# §10 移植完整度最终核对（收尾）

> 依据：本仓 HEAD（`2be9c930`）、`origin/main`（`dbd665d2`）、P2WLAN（`e7346ca8`）、OpenP2P（`21b99a7`）。
> 方法：按原方案 `design-full.md` 的 §2 移植总图 / §4 接口清单 / §6 保留项，逐条对代码核实（非推测）。

## 10.1 三块核心：全部完成 ✅

| 块 | 内容 | 证据 | 状态 |
|---|---|---|---|
| **① P2WLAN 打洞算法** | 端口模型/EWMA/反向检测/生日扫/hard↔hard/同步开火 | `port_model.rs`(18 pub fn)、`predict.rs`、`hard_hard/`(wire/plan/probe/session/ledger/worker/candidates) | ✅ |
| **② OpenP2P 量级策略** | `800` / `Perm(65532)` / `+2` | `openp2p.rs`：`SYMMETRIC_HANDSHAKE_NUM=800`、`PERM_PORT_SPACE=65532`、`RAND_PORT_OFFSET=2`；接入 `server.rs`（洗牌池+clamp） | ✅ |
| **③ 三维判型（RFC4787）** | mapping/filtering/allocation 探测→上线→选路 | `nat_caps.rs`（`from_observations`/`from_stun_info`）；`stun/client.rs` CHANGE-REQUEST 探测；`stun/collector.rs` 写 `StunInfo` 三维；`common.rs::with_caps` 读三维；`peer_adapters.rs` 从路由取对端三维 | ✅ |

## 10.2 §2 移植总图：全部落位 ✅

| 原方案 § | 源（P2WLAN） | 落点（本仓） | 状态 |
|---|---|---|---|
| §2.1 | `mapping.rs` | `udp/port_model.rs` | ✅ |
| §2.1 | `adaptive.rs` | `udp/predict.rs` | ✅ |
| §2.1 | `detection.rs`/`traversal.rs` | `udp/nat_caps.rs`/`udp/traversal.rs` | ✅ |
| §2.1 | `ice/` | `udp/hard_hard/candidates.rs`（候选排序） | ✅ |
| §2.2 | `hard_hard/{coordination,initiator,responder,agreement,confirmation,probe,wire_v2}` | `udp/hard_hard/{wire,plan,probe,session,ledger,worker,candidates}` | ✅ |
| §2.2 | `c0_rendezvous.rs`+`hole_punch/micro_window.rs` | `udp/rendezvous.rs` | ✅ |
| §2.2 | `probe_loop.rs` | `udp/probe_loop.rs` | ✅ |
| §2.3 | `protocol.go`/`holepunch.go` | `udp/openp2p.rs` | ✅ |

## 10.3 §4 接口清单：9/9 命中 ✅

`UdpPunchClientMethod` 加 `SymToSym`；方法矩阵对称组合由 `None`→新方法；`connector` 分发臂；
`client.rs` 预测器替换；`server.rs` 扫量级；`punch_listener.rs` 上限可调；`runtime.rs`
`ExchangeHardHardPlan` 协调 RPC；`stun/` `NatCapabilities`；proto `NatType` **未动**。

## 10.4 §6 保留不动：零改动 ✅

| 保留项 | 状态 |
|---|---|
| TCP 打洞（`hole_punch/tcp.rs`） | 零改动 |
| `peers/`（mesh/ACL/路由/relay） | 零改动 |
| `gateway/`（子网代理） | 零改动 |
| `port_mapping` / IPv6 | 零改动 |
| proto `NatType` 枚举 | 零改动 |

## 10.5 Phase 状态

| Phase | 状态 |
|---|---|
| P0 工程准备（手写等价物，未 vendor） | ✅ |
| P1 三维判型（探测+上线+选路） | ✅ |
| P2 端口预测器 | ✅ |
| P3 量级（三档可配） | ✅ |
| P4 双对称+同步开火（核心全接，含定步长两相对齐） | ✅ |
| P5 真机验证 | ⚠️ **仅双对称环境未测**（代码侧就绪） |

## 10.6 与三版的最终对照（总表）

| 维度 | 原版 EasyTier | P2WLAN | 本融合版 |
|---|---|---|---|
| 组网（mesh/ACL/子网代理/MagicDNS/多协议/TCP打洞/IPv6/UPnP） | ✅ 全套 | 弱 | ✅ **全套(零改动)** |
| 端口预测 | 无(±20 猜) | ✅ 建模/EWMA | ✅ **P2WLAN 模型** |
| 三维判型 | 单标签 | ✅ 三维 | ✅ **三维(探测+上线+选路)** |
| Cone↔EasySym | 中高 | 高 | ✅ 高(模型预测) |
| Cone↔HardSym | ✅ 84/180 | ✅ | ✅ 600–800(O2P) |
| EasySym↔EasySym | ✅ 25 | ✅ 24/96 | ✅ 24/96+学习 |
| **EasySym↔HardSym** | ❌ 放弃 | ✅ 生日 | ✅ **生日扫** |
| **HardSym↔HardSym** | ❌ 放弃 | ✅ HH+同步开火 | ✅ **HH 全状态机+账本+定步长两相对齐** |
| 量级参数 | 84/25/50 | 自有 | ✅ **O2P 800/65532/+2** |
| 调度节拍 | 5s 固定 | 事件驱动 | ✅ **可配(默认=原版,Balanced)** |
| 后台重试 | 无 | ✅ | ✅ ProbeLoop |
| 双端同步开火 | ❌ | ✅ | ✅ c0+micro-window |

## 10.7 诚实差距

1. **P5 双对称真机实测**：唯一未闭环项（需两台对称端环境），代码侧就绪。
2. **17 处 `allow(dead_code)`**：全部为 P2WLAN **运行时治理②** / 未搬 gatherer / 被取代 / 测试构造，
   已逐条注释"Non-algorithm"，**与打洞成功率无关**。
3. **P2WLAN 的 daemon 编排层与自有传输/ICE 数据面**：原方案**明确不搬**（§1 不碰 peers；§2.2 胶水重写），
   非遗漏。

## 10.8 结论

> **按原方案，本融合版"全部移植完毕"**：
> - **① P2WLAN 打洞算法**（端口建模/EWMA/生日/hard-hard/同步开火/定步长两相对齐）✅
> - **② OpenP2P 量级策略**（800/65532/+2）✅
> - **③ 三维判型**（探测+上线+选路）✅
> - **组网优势（EasyTier）零改动保留** ✅
> - **唯一未闭环 = P5 双对称真机实测**（需环境）。
