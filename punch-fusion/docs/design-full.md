# 最终方案：EasyTier 打洞融合改造（Final，原稿备份）

> 原稿：`/home/zxf/.opencode/plan/2026-12-02-easytier-p2wlan-punch-fusion.md`
> 本文件为仓库内备份，便于长期对照。工作版摘要见 `design.md`。

- 日期：2026-12-02
- 状态：**已定稿**（骨架与方向已锁定，不再讨论选型）
- 一句话：**EasyTier 壳 + P2WLAN 打洞整层移植 + OpenP2P 量级旋钮**

---

## 0. 已锁定的决策

| 决策 | 结论 | 理由 |
|---|---|---|
| 骨架 | **EasyTier** | 保住 VPN 组网（子网代理/mesh/ACL/MagicDNS）、多协议、**TCP 打洞**、IPv6；打洞恰是它最弱一环 |
| 打洞引擎 | **整层移植 P2WLAN** | 判型三维、端口建模/EWMA、生日、hard↔hard、同步开火，三家最强 |
| 移植范围 | **含 daemon 侧 `direct_runtime`** | 不回避：胶水对着 EasyTier 的 trait/RPC 重写，算法/状态机照搬 |
| 量级旋钮 | **OpenP2P 数字** | 800 端口、`Perm(65532)` 全端口随机 |
| 不做 | 三合一、反向（P2WLAN 壳搬 EasyTier） | 方向唯一：往干净壳里塞算法，而非往算法壳里塞架构 |

---

## 1. 目标架构

```
EasyTier（壳，保持不动）
  ├─ peers/           mesh、ACL、路由、relay        ← 不动
  ├─ gateway/         子网代理、port_forward、DNS    ← 不动
  ├─ native(easytier) WG/KCP/QUIC/WSS、TCP打洞       ← 不动
  └─ connectivity/    ★ 改造区（唯一动的地方）
       ├ stun/         ← 升级为 RFC4787 三维判型        [移植 P2WLAN detection/traversal]
       ├ udp/common.rs ← 新增 HardSymToHardSym 等方法    [改枚举 + 决策矩阵]
       ├ udp/client.rs ← 预测器换成 mapping/adaptive     [移植 P2WLAN nat crate]
       ├ udp/server.rs ← 扫描上限/阵列数提量级           [OpenP2P 数字]
       ├ udp/connector.rs ← 新方法分发
       ├ udp/runtime.rs  ← 新增协调 RPC 消息
       └ (新增) direct_runtime/  ← 硬对称协调 + 同步开火  [移植 P2WLAN daemon 侧]
```

**改造收敛在 `easytier-core/src/connectivity/`**，不碰 `peers/`、`gateway/`、native 层。

---

## 2. 移植总图（源 → 落点）

### 2.1 P2WLAN 算法层（crate `p2pnet-nat`，干净，整体 vendor）

| 源（`p2wlan/client/nat/src/`） | 目标 | 作用 |
|---|---|---|
| `mapping.rs` | `connectivity/hole_punch/predict/` | 端口模型 `build_model`/`predict_ports`/`predict_ports_with_learning`；常量 `MAX_PREDICTED_PORTS=24`、`MAX_MONOTONIC_WINDOW_PORTS=96`、`MAX_MONOTONIC_WINDOW_JUMP=512` |
| `mapping/allocation.rs` | 同上 | `infer_port_domain`（步长+端口域+绕回） |
| `adaptive.rs` | 同上 | `StepLearner`(EWMA) / `ReverseDetector`(递增↔递减) |
| `detection.rs`、`traversal.rs` | `connectivity/stun/` | RFC4787 三维判型 + `NatCapabilities` |
| `ice/` | （可选）`connectivity/stun/` | 候选收集兜底 |

依赖：带入 `p2pnet-crypto`、`p2pnet-netbind`（同仓），一并 vendor。

### 2.2 P2WLAN 调度层（daemon，需重写胶水）

| 源（`p2wlan/client/daemon/src/lib/direct_runtime/`） | 目标 | 胶水方式 |
|---|---|---|
| `hard_hard/{coordination,initiator,responder,agreement,confirmation,probe,wire_v2}.rs` | 新增 `connectivity/hole_punch/udp/hard_hard/` | **状态机照搬**；把对 `peer/path-selector` 的调用换成 EasyTier `HolePunchTunnelSink` / `UdpHolePunchRuntime` / `UdpHolePunchSignaling` |
| `c0_rendezvous.rs`、`hole_punch/micro_window.rs` | 新增 `connectivity/hole_punch/udp/rendezvous.rs` | 双端同步开火窗口；时间对齐复用 EasyTier peer RPC 的 RTT |
| `probe_loop.rs` | 新增 `.../udp/probe_loop.rs` | 后台低速重试（有 relay 时） |

关键常量（照搬）：`HARD_HARD_MAX_BIRTHDAY_TARGETS=256`、`HARD_HARD_SWEEP_DEADLINE=3s`、`HARD_HARD_SWEEP_INTERVAL=20ms`、`HARD_HARD_PUNCH_LEAD=3.5s`。

### 2.3 OpenP2P 量级（只取数字）

| 源（`openp2p/core/`） | 用法 |
|---|---|
| `protocol.go:174` `SymmetricHandshakeNum = 800` | 扫描/socket 上限提到 600–800 档 |
| `holepunch.go` `r.Perm(65532)`、`randPorts[i]+2` | 全端口随机 + 偏移手法 |

---

## 3. 目标打洞策略矩阵（改造后）

| 本端 ↔ 对端 | EasyTier 现状 | **改造后** | 实现 |
|---|---|---|---|
| Open ↔ 任意 | 直连 | 直连 | 不变 |
| Cone ↔ Cone | ✅ | ✅ | 不变 |
| Cone ↔ EasySym | ✅(±20) | ✅ **强预测** | P2WLAN 建模 |
| Cone ↔ HardSym | ✅(84/180) | ✅ **大扫描** | O2P 量级 |
| **EasySym ↔ EasySym** | ✅(25) | ✅ **窗口预测** | P2WLAN 24/96 |
| **EasySym ↔ HardSym** | ❌ None | ✅ **生日** | hard_hard |
| **HardSym ↔ HardSym** | ❌ None | ⚠️ **有界尽力** | hard_hard + rendezvous |
| IPv6 可用 | 直连 | 直连 | 不变 |
| UDP 被封 | relay | relay | + 保留 TCP 打洞 |

---

## 4. 接口改动清单（精确到点）

| 文件:位置 | 现状 | 改动 |
|---|---|---|
| `udp/common.rs:7` | `enum UdpPunchClientMethod {None, ConeToCone, SymToCone, EasySymToEasySym}` | 新增 `SymToHardSym`、`HardSymToHardSym`、`EasySymToHardSym` |
| `udp/common.rs:88+` | `get_punch_hole_method` 多处返回 `None` | 把两个对称组合由 `None` 改为新方法 |
| `udp/connector.rs:445` | `match punch_method`（3 臂） | 新增分发臂 |
| `udp/client.rs:38-43` | `84`/`25`/`DST_PORT_OFFSET=20` + `apply_peer_easy_sym_port_offset` | 常量提量级；预测函数替换为 P2WLAN 预测器 |
| `udp/server.rs:37,82` | `MAX_K1_FOR_RANDOM_HARD_SYM=180`、洗牌池 | 提量级；接预测器候选 |
| `udp/punch_listener.rs:5` | `MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS=4` | 视收益调整 |
| `udp/runtime.rs:139/148` | `SendPunchPacketBothEasySym{...}` / Resp`{...}` | **新增** HardSym↔HardSym 协调消息（协商 birthday 计划 + 同步时刻） |
| `connectivity/stun/` | 仅 Cone/EasyInc/EasyDec/Hard | 增 `NatCapabilities{mapping,filtering,allocation,confidence,...}`（**不动** proto `NatType`，新增旁路结构随 RPC 传） |
| `udp/mod.rs` traits | `UdpHolePunchRuntime`/`UdpHolePunchSignaling` | 复用，不新增 seam（证明架构够用） |

---

## 5. 分阶段实施

### Phase 0 — 工程准备（1–2 天）
- 锁定三仓 commit（见 §7）；
- 把 `p2pnet-nat`（+crypto/netbind）vendor 进 EasyTier workspace，或作为 `path` 依赖接入；
- 建立 `connectivity/hole_punch/predict/` 骨架，先只写单测（保留 P2WLAN golden 向量，如 `adaptive.rs::golden_p2_matches_predict_py`）。
- **验收**：`cargo build -p easytier-core` 通过；预测器 golden 单测绿。

### Phase 1 — 判型升级（RFC4787 三维）
- 移植 `detection.rs`/`traversal.rs` → `connectivity/stun/`；
- 新增 `NatCapabilities`，随打洞 RPC 交换（旁路，不破坏 proto）。
- **验收**：判型单测；对已知网络能区分"顺序对称 vs 随机对称"。

### Phase 2 — 换端口预测器（核心收益）
- `udp/client.rs:40,43` 用 P2WLAN 模型替换 ±20；
- `udp/server.rs` 扫描接预测器候选。
- **验收**：预测命中率单测；顺序型对称成功率提升数据。

### Phase 3 — 提量级（低风险快收益）
- 84/25/180 → 600–800 档（OpenP2P 量级），做成**可配参数**。
- **验收**：固定场景发包量/成功率对比。

### Phase 4 — 新增双对称 + 同步开火（最高收益、最高风险）
- 移植 `hard_hard/`、`c0_rendezvous`、`probe_loop`；
- 枚举/决策/分发/RPC 按 §4 改；
- 胶水对 `HolePunchTunnelSink`/`UdpHolePunchSignaling` 重写。
- **验收**：HardSym↔HardSym 从"不打"变"尽力 + 失败回落 relay"；同步开火双端命中。

### Phase 5 — 真机验证
- 平台：Android/手机流量优先；
- 组别：手机↔家宽锥形、手机↔手机双对称、有 IPv6；
- 指标：成功率、首次可用时间、发包量、直连/中继比。
- **验收**：测试报告，明确"哪类有收益、哪类无解"。

---

## 6. 保留不动（避免回归）

- **TCP 打洞**（`connectivity/hole_punch/tcp.rs`，默认开）——**保留**，P2WLAN 没有；
- **IPv6 打洞**、UPnP/NAT-PMP（`hole_punch/port_mapping.rs`）；
- `peers/`、`gateway/`、native 全部；
- proto `NatType` 枚举（新增旁路结构，不动线上格式）。

---

## 7. 锁定版本

| 仓库 | 路径 | commit |
|---|---|---|
| EasyTier | `/home/zxf/gitlabREPO/0_personnal_repos/EasyTier` | `dbd665d2` |
| P2WLAN | `/home/zxf/gitlabREPO/0_personnal_repos/p2wlan` | `e7346ca8` |
| OpenP2P | `/home/zxf/gitlabREPO/0_personnal_repos/openp2p` | `21b99a7` |

---

## 8. 风险与边界

- **能力天花板**：双端随机硬对称 + 运营商限 UDP → 仍只能 relay；收益集中在"一端锥形 / 顺序对称 / 有 IPv6"。
- **被识别风险**：扫描提量级可能触发限速——用 P2WLAN 的**自适应**（能预测就精准打，仅硬对称放大）。
- **移植风险**：daemon 侧 `hard_hard` 胶水是最大不确定性；Phase 4 独立可回退（失败就保留 Phase 1–3 的收益）。
- **依赖带入**：`p2pnet-crypto`/`p2pnet-netbind`。
- **许可**：用户声明仅个人使用、不分发，暂不约束；若对外分发需回头处理。

---

## 9. 交货顺序（建议）

```
Phase 0 → Phase 3 → Phase 2 → Phase 1 → Phase 4 → Phase 5
（先把量级提上去拿基线，再换预测器，再判型，最后上硬对称）
```

Phase 3 放前面：零架构改动、见效快、可作回归基线；Phase 4 放最后：风险最高、可独立回退。

---

## 附：原方案 vs 实际落地（对照）

| 原 Phase | 计划 | 实际状态 |
|---|---|---|
| Phase 0 工程准备 | vendor `p2pnet-nat` 整 crate | ⚠️ 未 vendor 整 crate，**手写移植**了 `mapping`/`adaptive` 等价物（`predict.rs`） |
| **Phase 1 判型三维** | 移植 `detection.rs`/`traversal.rs` + 随 RPC 交换 + 参与选路 | ❌ **未做**：仅 `from_nat_type` 推导（`nat_caps.rs`），不独立探测、不上线、不参与选路 |
| Phase 2 端口预测器 | 换 P2WLAN 模型 | ✅ 已做（`predict.rs`：StepLearner/ReverseDetector） |
| Phase 3 提量级 | 600–800 档，可配 | ✅ 已做（`tuning.rs` `PunchIntensity`；默认 balanced=历史值） |
| Phase 4 双对称+同步开火 | `hard_hard/` 整层 + rendezvous | ⚠️ 部分：`EasySymToEasySym`、`SymToSym`、rendezvous `start_delay_ms`；**未移植 `hard_hard/` 目录、`probe_loop`** |
| Phase 5 真机验证 | 双对称环境 | ⚠️ 仅 PC↔手机（非双对称），双对称**无环境** |

**差距最大 = Phase 1（判型三维）**：原方案要**独立探测 + 上线 + 参与选路**，实际缩为**诊断**。
