# NAT 覆盖矩阵

## 全覆盖矩阵（打补丁后）

| A \ B | `eim`（锥形） | `step`（易对称） | `random`（硬对称） |
|---|---|---|---|
| **`eim`** | ✅ | ✅ | ✅ |
| **`step`** | ✅ | ✅ | ✅ |
| **`random`** | ✅ | ✅ | ✅ |

CI 跑全部 6 个有意义的组合（上三角 + 对角线）。

## 各档位对应的 RFC 4787 分类

| 档位 | Mapping | Filtering | EasyTier `NatType` |
|---|---|---|---|
| `eim` | Endpoint-Independent | Endpoint-Independent | `FullCone` |
| `eim --strict-filtering` | Endpoint-Independent | Address/Port-Dependent | `PortRestricted` |
| `step` | Address/Port-Dependent（递增） | Endpoint-Independent | `SymmetricEasyInc` |
| `random` | Address/Port-Dependent（随机） | Endpoint-Independent | `Symmetric`（HardSym） |

> 实测已确认：`--mapping-mode random` 时 EasyTier 判型输出
> `peer_nat_type=HardSymmetric(Symmetric)`；
> `--mapping-mode eim` 时输出 `PortRestricted`。

## 可叠加的网络条件（`network_conditions.py`）

这些参数独立于 NAT 类型，可与任意档位组合：

| 参数 | 模拟 |
|---|---|
| `--loss` | 随机丢包率 |
| `burst_loss_rate` / `burst_loss_packets` | 突发丢包 |
| `--delay-a-ms` / `jitter_ms` | 固定延迟 / 抖动 |
| `rate_kbps` | 带宽限制（含排队延迟） |
| `--reorder` | 包乱序 |
| `--duplicate-rate` | 包重复 |
| `outage_after_ms` / `outage_duration_ms` | 指定时刻断网 |
| `rebind_after_ms` | NAT 重启换映射 |
| `mapping_idle_ms` | 映射空闲老化 |
| `impair_stun` | STUN 单独受损 |
| `--background-devices` / `--background-flows` | 同 NAT 下其他设备流量 |
| `--block-direct` | 双向 UDP 黑洞（CGNAT，强制 relay） |

使用 `--network-profile <json>` 可一次指定 A/B 两侧的完整条件。

## 诚实边界：不覆盖的能力

| 能力 | 状态 | 说明 / 替代手段 |
|---|---|---|
| **IPv6 打洞** | ❌ | 模拟器只支持 IPv4（`ip_bytes` 强制 4 字节）。由**真机 PC↔手机**与 IPv6 相关单测覆盖 |
| **TCP 打洞** | ❌ | `udp_egress_shim.c` 只劫持 UDP。由 `--disable-tcp-hole-punching` 相关单测 + 真机覆盖 |
| 真实 MTU / IP 分片 | ❌ | 纯用户态转发，无链路层 |
| 真实 RTT / 跨运营商路由 | ❌ | 用 `--delay-a-ms` / jitter 近似 |
| 多公网出口 IP（`124.x` vs `93.x`） | ❌ | PATCH 3 预留，未启用 |
| NAT 设备的非标准行为（端口保留、CGNAT 端口块） | 部分 | `--step` / `--consume-a` 可近似 |

> **面试/评审结论**：这套仿真把**最难的对称族**做到了全覆盖且可进 CI；
> 锥形族靠我们的 2 个补丁也补上了。IPv6 与 TCP 仍是真实环境专属。

## 为什么锥形值得补

在真实网络里锥形占多数（家用路由器），但**打洞最容易**；
对称族是打洞算法的试金石。所以优先级上：

1. 对称族全覆盖（✅ 上游就有）
2. 锥形的过滤行为区分（✅ PATCH 2）
3. IPv6 / TCP（不覆盖，靠真机）

## 判定口径

只有同时满足以下两点才算「打洞成功」：

1. `easytier-cli -o json peer list` 里该 peer 的 `cost == "p2p"`
2. `tunnel_proto == "udp"`（TCP 会绕过 NAT，见 architecture.md §6）

退出码：`0` 成功 / `1` 超时未打通。
