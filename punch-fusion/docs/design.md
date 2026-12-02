# 改造设计

> 完整方案见 `/home/zxf/.opencode/plan/2026-12-02-easytier-p2wlan-punch-fusion.md`。
> 本文件是仓库内的工作版，随实现更新。

## 目标

在 **EasyTier** 骨架上，移植 **P2WLAN** 的打洞算法，并用 **OpenP2P** 的量级参数。
改造收敛在 `easytier-core/src/connectivity/hole_punch/`。

## 阶段与状态

| 阶段 | 内容 | 状态 |
|---|---|---|
| P0 | 工程准备（工具链、分支、双端部署） | ✅ 完成 |
| P3 | 提量级 + 窗口预测（零架构改动） | ✅ 部分完成（见下） |
| P2 | 端口预测器升级（步长建模 / EWMA / 反向检测） | 进行中 |
| P1 | 判型升级（RFC4787 三维） | 待做 |
| P4 | 新增双对称（HardSym↔HardSym）+ 同步开火 | 待做 |
| P5 | 真机验证 | 待做 |

## 已落地改动（分支 feat/p2wlan-punch）

| commit | 内容 | 位置 |
|---|---|---|
| `18a18864` | `BothEasySym` 由 ±20 单点 → 外扩交织窗口扫描 | `udp/client.rs` |
| `e067c71b` | `EasySym→Cone` 扫描宽度 50→256；扫描函数提至公共模块 | `udp/common.rs`, `udp/client.rs` |
| `05b3660f` | **自适应预测器**（步长 EWMA + 反向检测）并接入 BothEasySym | `udp/predict.rs`, `udp/client.rs` |

## 关键改动点（源码定位）

| 文件:位置 | 现状 | 目标 |
|---|---|---|
| `udp/common.rs` | `UdpPunchClientMethod{None,ConeToCone,SymToCone,EasySymToEasySym}` | 增 `HardSymToHardSym` 等 |
| `udp/common.rs` `get_punch_hole_method` | 两个对称组合返回 `None` | 改为新方法 |
| `udp/connector.rs:445` | `match punch_method` | 新增分发臂 |
| `udp/client.rs` | `UDP_ARRAY_SIZE_*`, `DST_PORT_OFFSET`, `easy_sym_scan_ports` | 换 P2WLAN 预测器 |
| `udp/server.rs:37,82,234` | `MAX_K1_FOR_RANDOM_HARD_SYM`, 洗牌池, `gen_range(600..800)` | 接预测器候选 |
| `udp/runtime.rs` | `SendPunchPacketBothEasySym` / `...Response` | 新增 HardSym↔HardSym 协调 |

## 能力天花板（务必记住）

- 真·随机硬对称 + 运营商掐 UDP → 三家 + 本方案 **都只能 relay**。
- 收益集中在：一端锥形 / 顺序对称 / 有公网 IPv6。
