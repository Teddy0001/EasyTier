# 网络画像（实测）

> 数据来自 2026-12-02 实测（STUN 独立探测 + EasyTier 自判，双重确认）。

## 手机流量侧（中国电信，经 NatPiece 端口映射进 PRoot）

| 项 | 值 |
|---|---|
| STUN 类型 | **`SymmetricEasyInc`**（顺序递增对称） |
| 端口分配 | 单调递增，步长≈2，含跳号（其他 App 抢占） |
| 公网 IPv4 | `124.127.17.151`（CGNAT） |
| 公网 IPv6 | `240e:404:6e00:75a5:749d:a5ff:fe66:f049` ✅ |
| 出口 IP 池 | 多出口（`124.127.x` / `93.109.x`），不同目标走不同出口 |
| 内网 | `10.49.146.213/30` |
| 平台 | Ubuntu 22.04.5 (PRoot) aarch64；`/dev/net/tun` 不可用（`CapEff=0`）→ 只能 no-tun |

## PC 侧（公司网）

| 项 | 值 |
|---|---|
| STUN 类型 | **`PortRestricted`**（端口受限锥形） |
| 公网 IPv4 | `219.143.13.73` |
| 公网 IPv6 | 无出口 |
| 内网 | `10.121.80.37/22`；有 `tun0`（公司 VPN） |
| 平台 | x86_64 Linux，无免密 sudo → no-tun |

## 会合节点（社区，可用）

| 地址 | 延迟 |
|---|---|
| `tcp://183.230.36.171:11010`（重庆移动） | 33ms（PC）/ 75ms（手机） |
| `tcp://et.sumnight.top:11010`（上海BGP） | 27ms |
| `tcp://easytier.weiai.org.cn:11010`（厦门电信） | 40ms |

官方 `public.easytier.cn` / `public.easytier.top` 已 **NXDOMAIN**（失效）。

> 注意：以上三台是**不同主体各自搭建**的社区节点，**默认互不互连**。两端连不同节点时能否发现并打洞，取决于它们是否处于同一张连通的覆盖网——实测结论见 `discovery-isolation.md`。

## 关键结论

- **手机顺序对称（可预测）+ 有公网 IPv6** → 落在 SymToCone 生日攻击射程内。
- PC↔手机组合已有 **5/5 = 100%** 打洞直连（25ms），见 `test/results.md`。

## 相关

- 会合节点之间的发现隔离性：见 `discovery-isolation.md`。
- 会合节点与 STUN 判型服务器的配置入口 / 默认清单：见 `endpoint-config.md`。
