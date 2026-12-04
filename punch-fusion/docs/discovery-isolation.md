# 会合节点隔离性实验（实测）

> 数据来自 2026-12-04 双端真机实验。目的：验证「PC 与手机连不同的社区会合节点，网络名/密码相同，能否互相发现并打洞」。
> 结论先行：**不能**。`183.230.36.171`（重庆移动）与 `et.sumnight.top`（上海 BGP）默认互不相连，是两张独立覆盖网。

## 1. 背景

EasyTier 中 `--peers`（API 字段 `peer_urls`）只是「本节点启动时要连的入口节点」，**不参与网络身份判定**。

- 网络身份 = `(network_name, network_secret_digest)`，其中 `digest = generate_digest_from_str(network_name, network_secret)`（`easytier-core/src/config/mod.rs:209`）。
- `NetworkIdentity` 的相等判定只比 `(network_name, digest)`（`config/mod.rs:224`）。
- 节点间「发现」靠 `peer_center`：节点互连后选一个 center 聚合全网节点表（`easytier-core/src/peers/peer_center/`）。

因此身份一致 ≠ 能发现。**能否发现取决于两端所连服务器是否处于同一张连通的覆盖网**。

## 2. 实验设计

| 项 | PC | 手机（PRoot aarch64） |
|---|---|---|
| 网络名 | `webcreated` | `webcreated` |
| 网络密码 | `web-7788` | `web-7788` |
| 虚拟 IP | `10.99.5.2/24` | `10.99.5.1/24` |
| `peer_urls`（基线） | `tcp://183.230.36.171:11010` | `tcp://183.230.36.171:11010` |
| `peer_urls`（分裂） | `tcp://183.230.36.171:11010`（不动） | `tcp://et.sumnight.top:11010` |
| 其他 | `no_tun`，`enable_quic_proxy`+`enable_kcp_proxy`+`latency_first` | 同左，端口转发 8081/8000 → `10.99.5.2` |

前置：手机已确认可连通 `et.sumnight.top` → `49.234.35.206:11010`（TCP OK）。

## 3. 观察结果

### 3.1 基线（双端均连 `183.230.36.171`）

PC 侧 peer list：

```
10.99.5.1/24  phone-webcreated  p2p  udp  lat=25.69ms
```

### 3.2 分裂（PC=链接1 / 手机=链接2）

| 观察点 | 结果 |
|---|---|
| PC peer list | ❌ 手机**直接消失**，只剩本机 + `PublicServer_Murphy` |
| PC route list | ❌ `10.99.5.1` 记录消失 |
| 手机 core 日志 | `01:49:43 peer removed peer_id=263282108`（PC），此后**再无 PC** |
| 手机新 peer | 仅 `01:49:44 new peer added peer_id=1251126316`（链接2 服务器 `49.234.35.206:11010`） |

手机日志关键片段：

```
01:49:43.886  peer removed peer_id=263282108          # 切到链接2后，PC 被移除
01:49:44.901  new peer connection added  remote=tcp://et.sumnight.top:11010
01:49:44.901  new peer added peer_id=1251126316       # 只认到链接2服务器
（此后 60s+ 内 PC 再未出现）
```

即使 PC 与手机同网络名、同密码，PC 侧手机整条记录（含 relay 兜底）都不存在——**发现通道断裂，p2p/relay 均无从谈起**。

### 3.3 恢复（手机改回链接1）

| 时刻 | PC peer list |
|---|---|
| t≈15s | `phone-webcreated  relay(2)  lat=107.00ms` |
| t≈50s | `phone-webcreated  **p2p**  udp  lat=35.05ms` |

端到端：手机 `127.0.0.1:8081` → PC Nextcloud 返回 **HTTP 302** ✅。

## 4. 结论

| 场景 | 能否发现并打洞 |
|---|---|
| 两端连**同一**会合节点 | ✅ 能（本实验已复现：先 relay → 打洞 p2p） |
| 两端连**同一集群内互通**的不同节点 | ✅ 能（官方文档「网络分区 C 连 A、D 连 B 仍可通信」） |
| 两端连**互不相连的两台**社区节点 | ❌ **不能**（本实验即此例） |

- `183.230.36.171`（重庆移动）与 `et.sumnight.top`（上海 BGP）是**不同主体各自搭建**的社区节点，默认**不互连**，各自成孤岛。
- 官方推荐做法：**所有节点 `-p` 指定相同的共享节点列表**。给不同地址时，只是在赌两台服务器是否在同一张打通的网里。

## 5. 附：本实验用到的节点

见 `nat-profile.md`「会合节点」表。本次仅用到其中两台：

| 代号 | 地址 | 归属 |
|---|---|---|
| 链接1 | `tcp://183.230.36.171:11010` | 重庆移动 |
| 链接2 | `tcp://et.sumnight.top:11010` | 上海 BGP |
