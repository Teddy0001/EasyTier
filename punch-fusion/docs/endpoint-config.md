# 端点配置：会合节点 与 STUN 判型服务器

> 数据来自 2026-12-04 源码走查（当前 HEAD `5ed61754`，基线 `origin/main` = `dbd665d2`）。
> 结论先行：**会合节点 URL 无硬编码默认，必须配置**；**STUN 判型服务器有硬编码默认，可覆盖**。二者是两套独立配置。

## 1. 两类端点，别混

| | 会合节点（rendezvous） | STUN 判型服务器 |
|---|---|---|
| 作用 | 候选交换、节点发现、中继兜底 | 探测本机 NAT 映射 / 过滤 / 分配行为 |
| 字段 | `peer_urls`（CLI `--peers`/`-p`） | `stun_servers`（CLI `--stun-servers`） |
| 默认 | **无**（不配 = 本机即共享节点） | **有**（见 §3） |
| 是否可配 | ✅ | ✅ |

## 2. 会合节点：无硬编码默认，全部来自配置

代码中**没有任何内置的会合节点 URL 默认值**，`peer_urls` 完全来自配置：

| 入口 | 字段 / 参数 |
|---|---|
| CLI | `--peers` / `-p`（可多个） |
| API / Web UI | `peer_urls` |
| TOML | `peers` / `peer_urls` |

- 解析：`easytier-core/src/config/api_input.rs:233 parse_peer_urls()`、`:338`。
- **不传 `-p` 时，本节点自身充当"共享节点"（standalone）**，不主动连任何服务器。
- 取值范围不受限：换成任意地址都行。本工程脚本 `/tmp/opencode/*.sh` 里的
  `"peer_urls": ["tcp://183.230.36.171:11010"]` 即运行时注入，可替换。
- 相对 `origin/main`：**未改动** `peer_urls` 相关逻辑。

> 不同会合节点之间的发现隔离性见 `discovery-isolation.md`。

## 3. STUN 判型服务器：硬编码默认清单

默认值硬编码于 `easytier-core/src/config/mod.rs:25-42`。**相对 `origin/main` 未改动。**

### UDP 判型 `DEFAULT_UDP_STUN_SERVERS`

| # | 地址 | 备注 |
|---|---|---|
| 1 | `txt:stun.easytier.cn` | `txt:` 前缀 = 走 DNS TXT 记录解析出实际 STUN 地址 |
| 2 | `stun.miwifi.com` | |
| 3 | `stun.chat.bilibili.com` | |
| 4 | `stun.hitv.com` | |

### TCP 判型 `DEFAULT_TCP_STUN_SERVERS`

| # | 地址 |
|---|---|
| 1 | `txt:stun-tcp.easytier.cn` |
| 2 | `stun.hot-chilli.net` |
| 3 | `stun.fitauto.ru` |
| 4 | `fwa.lifesizecloud.com` |
| 5 | `global.turn.twilio.com` |
| 6 | `turn.cloudflare.com` |
| 7 | `stun.voip.blackberry.com` |
| 8 | `stun.radiojar.com` |

### IPv6

| 用途 | 默认 |
|---|---|
| UDP v6 `DEFAULT_UDP_V6_STUN_SERVERS` | `txt:stun-v6.easytier.cn` |
| TCP v6 `DEFAULT_TCP_V6_STUN_SERVERS` | `txt:stun-tcp-v6.easytier.cn` |

### 判型如何消费这份清单

| 机制 | 位置 | 规则 |
|---|---|---|
| 抽样 | `connectivity/stun/collector.rs:604 sampled_servers()` | **固定取前 2 个 + 随机抽 1 个**，共 3 个 |
| 每域名取 IP 数 | `collector.rs:298`（UDP）/ `:354`（TCP） | `max_ip_per_domain = 1`（硬编码实参） |
| 对称加测 | `collector.rs:311` 起 | 判为 `Symmetric` 时**换端口向可用服务器补测一次**（供三维 allocation 判定） |
| 三维可靠性 | `connectivity/stun/client.rs:580 nat_capabilities()` | `multi_server = stun_server_count() >= 2`，即**至少 2 个服务器有响应**三维才可信 |

## 4. STUN 列表同样可配置（覆盖默认）

| 入口 | 参数 | 环境变量 |
|---|---|---|
| CLI | `--stun-servers` | `ET_STUN_SERVERS` |
| CLI | `--stun-servers-v6` | `ET_STUN_SERVERS_V6` |
| CLI | `--tcp-stun-servers` | `ET_TCP_STUN_SERVERS` |
| TOML | `stun_servers` | — |
| TOML | `tcp_stun_servers` | — |
| TOML | `stun_servers_v6` | — |

流向（`easytier-core/src/instance/config.rs:362-406`）：

```
stun_servers(配置) ──未配置──▶ StunServerConfig::default()   ← §3 硬编码列表
tcp_stun_servers   ──未配置──▶ 回落用 stun_servers ──再没有──▶ 默认 TCP 列表
stun_servers_v6    ──未配置──▶ 默认 v6 列表
```

即：**一旦显式配 `stun_servers`，整套替换默认 UDP 列表**。
该行为已由单测固化：`instance/config.rs:490 tcp_stun_servers_follow_toml_override_rules`。

## 5. 一句话

- **会合节点**（`peer_urls`）：无默认、必须配、可随意换。
- **STUN 判型服务器**（`stun_servers`）：有默认（UDP 4 个 / TCP 8 个 / v6 各 1），可覆盖；
  判型每次只抽样 3 个（前 2 固定 + 随机 1），每域名取 1 个 IP；≥2 个有响应时三维观测才可信。
