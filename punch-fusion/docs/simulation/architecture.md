# 仿真架构：三层结构

## 为什么不能用真实 NAT

真实 NAT 会**改写源地址**。同一台机器上的两个进程用 `127.0.0.1` 通信时，
内核不会做任何地址转换，源地址/端口原样保留。于是：

- 无法观察到"映射端口"这个概念
- 端口猜测型打洞（对称 NAT）完全无法验证

因此这套仿真必须**人为制造 NAT 行为**。做法是三层结构。

## 三层结构与数据流

```
┌──────────────────────────────────────────────────────────────────┐
│ ① EasyTier 进程（被测）                                          │
│      tokio → libc sendto(fd, payload, dst)                       │
│                           │                                       │
│                           ▼ 被 LD_PRELOAD 拦截                    │
├──────────────────────────────────────────────────────────────────┤
│ ② udp_egress_shim.so（LD_PRELOAD，8.9KB C）                      │
│      只拦 IPv4 + 127.x + SOCK_DGRAM                              │
│      重新封装： "P2NAT001" | dst_ip(4B) | dst_port(2B) | payload │
│      发往 P2WLAN_NAT_SIM_GATEWAY_PORT 指定的 NAT 网关             │
│                           │                                       │
│                           ▼                                       │
├──────────────────────────────────────────────────────────────────┤
│ ③ nat_sim.py 的 NAT（用户态，独立映射表）                        │
│      映射表 key = (客户端, 目的) 或 (客户端)  ← 决定 NAT 类型     │
│      为该映射分配一个"公网端口"，用独立 socket 发包               │
│      回程：按映射表反查，投递回私有客户端                         │
└──────────────────────────────────────────────────────────────────┘
```

## 关键设计点

### 1. shim 只拦 UDP，且只拦 127.x

```c
if ((ntohl(address->sin_addr.s_addr) >> 24) != 127) return 0;  // 只 loopback
kind == SOCK_DGRAM                                             // 只 UDP
```

**影响**：TCP 永远绕过 NAT。这意味着：
- 会合节点**必须走 TCP**（否则被 shim 劫持到 NAT 里，无法到达）
- 对端 TCP 直连必须**额外封堵**（见下）

### 2. 映射表 key 决定 NAT 类型

| key | RFC 4787 分类 | 真实对应 |
|---|---|---|
| `(client, destination)` | APDM（地址端口相关映射） | 对称 NAT |
| `(client,)` | EIM（端点无关映射） | 锥形 NAT |

这是 `--mapping-mode` 的实质：`step`/`random` 用前者，`eim` 用后者
（`eim` 是我们的 PATCH 1）。

### 3. 端口分配策略 = step vs random

```python
if mapping_mode == "random":
    port = rng.randrange(1024, 65536)     # 硬对称：不可预测
else:
    port = next_port; next_port += step    # 易对称：可预测
```

打洞算法对这两者的应对完全不同——这正是我们要区分的。

### 4. STUN observer 是"测量面"

NAT 内置若干 observer（默认 4 个），它们：
- 收到 Binding Request 后，**在该 NAT 的映射表里为该客户端建映射**
- 回包时把 `XOR-MAPPED-ADDRESS` 填成**客户端在这个 NAT 后的公网地址**

于是 EasyTier 的判型代码能拿到真实的映射信息。

### 5. 我们的 PATCH 2：CHANGE-REQUEST

上游 observer 不看请求里的 `CHANGE-REQUEST`，`real_ip_changed` 恒为 false。
补丁让它**从另一个 observer socket 回包**，于是可以表达：

| 回包来源 | EasyTier 判据 | NAT 分类 |
|---|---|---|
| 原 observer | 基线 | — |
| 换端口 | `has_port_changed_resp` | Restricted |
| 换 IP | `has_ip_changed_resp` | FullCone |
| 拒绝（strict） | 两者皆 false | PortRestricted |

### 6. 我们的 PATCH 4：封堵 TCP 旁路（关键）

因为 shim 不管 TCP，最初版本的测试出现**假阳性**：

```
peer JSON: cost=p2p  tunnel_proto=tcp    ← 假的！
```

两个实例经会合节点（TCP）交换信息后，直接在 loopback 上建 TCP 连接，
**完全没穿 NAT**，日志里"打洞动作"是 0 条。

修法：`tcp_blocker.c`（另一个 LD_PRELOAD）让 A/B 的**对端监听端口**
（22010/22020）上的 TCP connect 直接 `ECONNREFUSED`，同时保留 11010（会合节点）。

配合判定收紧为 **必须 `tunnel_proto == udp`**，才能算打洞成功。

### 7. 隔离：跑在只有 lo 的 netns 里

即使封了 TCP，宿主机还有 `10.x` / `172.x` 等真实网卡，EasyTier 仍可能从这些
地址直连（绕开 127.x 的 shim 劫持）。所以 harness 会自动：

```bash
exec unshare -Urn bash -c 'ip link set lo up; exec bash "$0" "$@"'
```

只在 `lo` 存在 → 所有 UDP 出站必然 127.x → 必然经过 shim。
（可用 `NATSIM_INSIDE_NETNS=1` 跳过，便于调试。）

## 一次打洞的完整时序

```
1. A、B 各自通过 TCP 连到会合节点 127.0.0.1:11010
2. 会合节点交换 route 信息，A 得知 B 的存在与 NAT 类型
3. A、B 各自向 STUN observers 探测 → 得到映射端口、判定 NAT 类型
4. A 根据双方 NAT 类型选择打洞策略（ConeToCone / SymToSym ...）
5. A、B 各自创建 UDP hole-punch listener（经 NAT 分配新映射）
6. 双方互相向对方的**映射地址**发打洞包（经各自 NAT 转发）
7. 双方 NAT 的映射打通 → UDP 直连建立 → tunnel_proto = udp
8. 判定：easytier-cli peer list 出现 cost=p2p + tunnel_proto=udp
```
