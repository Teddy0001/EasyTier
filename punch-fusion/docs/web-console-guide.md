# 网页控制台配置项说明（官方 UI）

本文说明本机 `easytier-web-lite` 网页端（官方 `easytier-frontend-lib`）里
**每个配置项的含义与作用**，并给出「端口转发 / 子网代理 / SOCKS5」三种入口的
数据流对比。所有字段名、默认值均以源码为准，中文标签取自前端 `locales/cn.yaml`。

> 入口：浏览器打开 `http://127.0.0.1:8919/`。
> core 以 `--no-listener` 空白启动，网络全部由网页创建（见 `webui-official.md`）。

---

## 0. 三种"远程访问"入口（先理清）

三者都是"本机开个口 → core 经隧道把连接送到目标"，区别在**目标怎么定**：

| 方式 | 本机入口 | 目标如何确定 | 适合 |
|---|---|---|---|
| **端口转发** `port_forwards` | `127.0.0.1:8080`（真实回环） | 规则里**写死**（一条 = 一个目标） | 固定访问一两个服务 |
| **子网代理** `proxy_cidrs` | 需 TUN 路由；`no_tun` 端仍需端口转发入口 | 目标 IP 由**代理网段**决定 | 访问对端身后**整个网段** |
| **SOCKS5** `enable_socks5` | `127.0.0.1:1080`（SOCKS5 协议） | **客户端每次请求时动态指定** | `no_tun` 机器灵活访问任意目标 |

**共同点**：规则里 `dst` 表示"**这条规则所在的 core，接下来要去连谁**"。

- **发起侧（如手机）** 的目标只能写**隧道内可寻址的东西**：对端**虚拟 IP**，或对端**代理的网段**；
- **对端（如 PC）** 的目标可以写**它真实网络里的东西**（因为包已经在 PC 上了）。

**`no_tun` 节点（如手机 PRoot）永远需要一个本地入口**（`127.0.0.1:port`），
不能直接访问虚拟网里的远端 IP——官方定位原文：`no_tun` = "本节点仅允许被访问，
访问其他节点需要使用 SOCKS5"。

---

## 1. 基础设置

| 界面项 | 字段 | 作用 |
|---|---|---|
| 网络名称 | `network_name` | 网络"身份证"。**同名 + 同密钥**才算同一张网 |
| 网络密码 | `network_secret` | 入网密钥，配合 `secret_proof` 零知识校验；**弱密码可被撞网** |
| 安全模式 | `secure_mode` | 开启后节点间用 **Noise 握手 + 身份认证**；可签发临时凭证；**对端须支持** |
| 临时凭证 | `credential_secret` | 管理员签发的短期凭证，替代网络密码，**到期自动失效** |
| 虚拟IPv4地址 | `virtual_ipv4` | 本节点在虚拟网里的地址（如 `10.99.5.1/24`） |
| DHCP | `dhcp` | 勾上 = **自动分配**虚拟 IP（不填上栏） |
| 初始节点 | `peer_urls` | 启动时去连的节点（`tcp://183.230.36.171:11010`）；留空 = 独立启动 |
| 监听地址 | `listener_urls` | 本节点在哪些端口/协议接受连接（`tcp://0.0.0.0:11010`） |
| 主机名 | `hostname` | 显示名，留空用系统主机名 |
| TUN接口名称 | `dev_name` | TUN 网卡名，**多网络须不同名**否则冲突 |
| 网络方式 | `networking_method` | `公共服务器` / `手动`（填初始节点）/ `独立` |

---

## 2. 高级设置 →「功能开关」（flags）

每个开关是**每端独立**配置。按"对端是否需要配合"分三类。

### 2.1 对端默认接受（单端开启即生效）✅

| 开关 | 字段 | 作用 | 对端默认 |
|---|---|---|---|
| 启用 KCP 代理 | `enable_kcp_proxy` | 跨隧道 TCP 转 **KCP** 承载（绕开用户态 smoltcp 窗口瓶颈） | `kcp_input` 默认 **true**，接受 |
| 禁用 KCP 输入 | `disable_kcp_input` | 拒绝别人 KCP 连入（默认 false = 接受） | — |
| 启用 QUIC 代理 | `enable_quic_proxy` | 跨隧道 TCP 转 **QUIC** 承载 | `quic_input` 默认 **true**，接受 |
| 禁用 QUIC 输入 | `disable_quic_input` | 拒绝别人 QUIC 连入（默认 false = 接受） | — |
| 延迟优先模式 | `latency_first` | 忽略跳数，选**总延迟最低**路径 | 各自独立 |
| 需要 P2P | `need_p2p` | 即使对端 lazy_p2p，也要求它主动来连 | — |
| 启用出口节点 | `enable_exit_node` | 允许本节点当"出口"，转发别人全部上网流量 | 对端默认可用 |
| 子网代理 | `proxy_cidrs` | 声明身后网段可被虚拟网访问 | 对端默认接受被访问 |

**证据**：`peers/context.rs` — `kcp_input: !flags.disable_kcp_input`，
`disable_kcp_input` 默认 `false` → `kcp_input` 默认 `true`。
`check_allow_kcp_to_dst` 查的即对端 `kcp_input`。

**唯一例外**：对端**显式勾了**"禁用 KCP/QUIC 输入"，则退回普通隧道（不生效）。

### 2.2 两端必须一致（否则不生效/冲突）⚠️

| 开关 | 字段 | 要求 |
|---|---|---|
| **禁用加密** | `disable_encryption` | **必须两端一致**；一端加密一端不加密 → 通信失败 |
| **安全模式** | `secure_mode` | 对端必须也支持 |
| 网络名称/密码 | | 必须完全相同 |

**证据**：`peers/conn/peer_session.rs` — `check_encrypt_algo_same(send, recv)`，
加密算法不一致直接报错。

### 2.3 纯本机行为（与对端无关）🔒

| 开关 | 字段 | 作用 |
|---|---|---|
| 使用用户态协议栈 | `use_smoltcp` | 走用户态 TCP/IP，绕开系统防火墙，子网代理/KCP 代理更稳 |
| 无 TUN 模式 | `no_tun` | 不建 TUN；**本节点只能被访问** |
| 仅使用物理网卡 | `bind_device` | 不经由其他虚拟网建连（防嵌套） |
| 延迟 P2P | `lazy_p2p` | 只在真有流量时才打洞 |
| 仅 P2P | `p2p_only` | 只和已直连对端通信，不许中继 |
| 禁用 P2P | `disable_p2p` | 不主动建直连 |
| 禁用 TCP/UDP 打洞 | `disable_tcp_hole_punching` / `disable_udp_hole_punching` | 关对应打洞 |
| 禁用对称NAT打洞 | `disable_sym_hole_punching` | 把对称 NAT 当锥形处理 |
| 禁用 UPnP | `disable_upnp` | 关运行时 UPnP/NAT-PMP 映射 |
| 系统转发 | `proxy_forward_by_system` | 子网代理包交给**系统内核**转发（需 TUN；`no_tun` 下此项无效） |
| 不转发数据 | `disable_relay_data` | **拒绝当别人的中转站** |
| 优先凭证节点转发 | `prefer_peer_relay` | 优先走凭据节点中继 |
| 转发RPC包 | `relay_all_peer_rpc` | 转发所有对端 RPC（含白名单外），帮其打洞 |
| 启用多线程 | `multi_thread` | 多线程运行时 |
| 启用魔法DNS | `enable_magic_dns` | 用 `node1.et.net` 这类名字访问对端虚拟 IP |
| 私有模式 | `enable_private_mode` | 不许不同网名/密码的节点借本节点握手或中继 |
| 禁用IPv6 | `disable_ipv6` | 只用 IPv4 |
| 自动获取公网IPv6 | `ipv6_public_addr_auto` | 从共享 v6 子网的对端借一个公网 v6 |
| UDP 广播中继 | `enable_udp_broadcast_relay` | **仅 Windows**：转发局域网 UDP 广播（游戏发现房间） |
| 启用 WireGuard | `vpn_portal` | 让无 EasyTier 的设备用 WG 客户端接入 |

---

## 3. 高级设置 →「非开关项」

| 界面项 | 字段 | 作用 |
|---|---|---|
| 子网代理CIDR | `proxy_cidrs` | 声明"我身后这个真实网段可被访问"（如 `10.121.80.0/24`） |
| 网络白名单 | `relay_network_whitelist` | 只中继白名单网络流量；空=禁转发；默认 `*` |
| 自定义路由 | `manual_routes` | 手写路由 CIDR；**会禁用子网代理和 WG 路由传播** |
| socks5服务器 | `enable_socks5` + `socks5_port` | 本机开 SOCKS5，App 配它即可访问虚拟网任意目标 |
| 出口节点列表 | `exit_nodes` | 指定全流量出口，按列表顺序优先 |
| 端口转发 | `port_forwards` | 本地监听 → 隧道对端，格式 `tcp://bind_ip:port/dst_ip:port` |
| MTU | `mtu` | TUN MTU，默认非加密 1380 / 加密 1360，范围 400–1380 |
| 实例接收限速 | `instance_recv_bps_limit` | 本实例入站总速率上限（字节/秒），空=不限 |
| 监听映射 | `mapped_listeners` | 手填本节点公网地址供对端连（公网映射已知时用） |
| RPC端口 / RPC白名单 | `rpc_portal` | 管理接口端口与访问白名单 |

---

## 4. KCP 代理 vs QUIC 代理

两者是"同一件事的两种实现"：把**跨隧道的 TCP 流量**包进"可靠 UDP 协议"承载，
目的是**绕开用户态 smoltcp TCP 的窗口/拥塞瓶颈**。

| | KCP 代理 | QUIC 代理 |
|---|---|---|
| 底层 | KCP（可靠 UDP，可关拥塞控制、重传激进） | QUIC（IETF 标准，原生流控/多路复用） |
| 弱网/高丢包 | **通常更快**（激进重传） | 有拥塞控制，弱网不如 KCP 激进 |
| 良好网络 | 亦可，重传冗余可能浪费 | **通常更优** |
| 实现成熟度 | 老牌、调优经验多 | 较新、更标准 |

**两个都开 → QUIC 优先，KCP 兜底（不叠加）**。
证据：集成测试 `easytier/src/tests/three_node.rs` 的 `subnet_proxy_three_node_test`：

```rust
if enable_quic_proxy && !disable_quic_input {
    // 断言：流量走 QUIC
} else if enable_kcp_proxy && !disable_kcp_input {
    // 断言：流量走 KCP
}
```

### 真机实测（2026-12-03，手机↔PC，p2p）

PC 提供 200MB 文件，手机经 port-forward 限时下载（每轮测前确认 p2p、
测后回读配置）。详见 `test/results.md`。

| 模式 | 配置 | 速度 |
|---|---|---|
| 基线 | 两端关 | **0.41–0.60 MB/s** |
| KCP | 两端开 `enable_kcp_proxy` | **4.0–7.3 MB/s** |
| QUIC | 两端开 `enable_quic_proxy` | **8.5–9.7 MB/s** |
| 仅 PC 开 KCP、手机不开 | — | **0.47 MB/s（=基线，无加速）** |

**要点**：
1. KCP/QUIC 都能把该线路从 ~0.5 提到 5–9 MB/s；本线路 **QUIC 更快**；
2. **必须"发起访问的一端"开启**（手机发起 → 手机开 `enable_*_proxy`）；
   仅对端开无效（实测=基线）；
3. 对端**无需显式开启**（`*_input` 默认 true）。
4. ⚠️ 待核实：数据面选路代码（`gateway/dataplane/route.rs`）显式分支只见
   `Kcp`，未见 `Quic` 分支，但 QUIC-only 实测稳定 9MB/s——QUIC 生效的确切
   代码路径尚未定位（数字可信、机制待确认）。

---

## 4.1 低延迟 + 高带宽配置建议（实测依据）

目标：在 p2p 直连前提下，把吞吐拉满、延迟尽量低。以下结论基于
2026-12-03 手机↔PC 真机实测（详见 `test/results.md`）。

### 实测速度一览

| 配置 | 速度 | 说明 |
|---|---|---|
| 基线（无 KCP/QUIC） | 0.41–0.60 MB/s | 用户态 smoltcp 窗口瓶颈 |
| KCP（`enable_kcp_proxy`） | 4.0–7.3 MB/s | ~10× |
| **QUIC（`enable_quic_proxy`）** | **8.5–10.6 MB/s** | **~20×，最快** |
| QUIC + `enable_udp_fec` | 6.5–6.8 MB/s | **FEC 反降速**（低丢包线路） |
| QUIC + `latency_first` + MTU1420 | 8.8–9.3 MB/s | 与纯 QUIC 相当 |
| 仅对端开、发起端不开 | = 基线 | **无效** |

### 延迟实测（持久连接，模拟串流）

测法：单条 TCP 连接连发 55 次 1KB 请求（去前 5 个预热），测每请求 RTT；
p2p ~28ms。

| 传输 | 每请求 RTT p50 | min | p90 |
|---|---|---|---|
| **QUIC-only** | **34.1 ms** | 25.2 | 43.0 |
| **KCP-only** | **256.6 ms** | 46.2 | 286.1 |

（每次新连接的首字节：QUIC p50=50.7ms，KCP p50=272ms，结论一致。）

**结论**：**QUIC 延迟远低于 KCP**（34ms ≈ 物理 RTT+6ms；KCP 257ms ≈ 9×RTT）。
KCP 的 `poll_flush()` 为空操作，靠内部定时 `update()`（`ikcp_check`）决定何时
发包/ACK（`kcp-sys/src/stream.rs:143`、`endpoint.rs:179`），一问一答场景会累积
每包 ~8×RTT 的等待。

**⚠️ 串流（视频/游戏/远程桌面）用 QUIC，别依赖 KCP**——KCP 的延迟会导致
明显卡顿/操作迟滞。KCP 适合"持续大流量"（带宽尚可）而非"低延迟交互"。

### 推荐：方案 B（本项目默认）

**两端**均设：

| 开关 | 值 | 作用 |
|---|---|---|
| `enable_quic_proxy` | **开** | 主通道，最快、最低延迟 |
| `enable_kcp_proxy` | **开** | 兜底（QUIC 优先，不可用退 KCP；兜底时延迟高） |
| `latency_first` | **开** | 多跳时选总延迟最低路径（不会变慢） |
| `enable_udp_fec` | **关** | 实测降速；仅高丢包网络考虑开 |
| `mtu` | 留空（默认 1380） | — |

**理由**：QUIC 单开即吃满链路且延迟最低；KCP 兜底成本几乎为零；FEC 在低丢包线是净负担。

### 关键规则

1. **"发起访问的一端"必须开** `enable_*_proxy`（手机发起 → 手机开）；
   **仅对端开无效**（实测 = 基线）；
2. 对端**无需显式开启**（`*_input` 默认 true 接受）；
3. **保证 p2p 直连**（别开会 `disable_p2p`/`p2p_only`）——中继延迟翻倍
   （relay ~92ms vs p2p ~27ms）；
4. `lazy_p2p` **保持关**（开了首包先走中继，增加首屏延迟）。

### 延迟影响因素

**传输层（KCP/QUIC）本身影响单请求延迟**（见上：QUIC 34ms vs KCP 257ms）。
此外影响延迟的是**选路**：

| 项 | 建议 |
|---|---|
| **用 QUIC（非 KCP）** | **串流/低延迟首选** |
| 保证 p2p 直连 | 关 `disable_p2p`、`p2p_only` |
| `latency_first` | 开 |
| `lazy_p2p` | 关（默认） |
| `need_p2p` | 需要尽早直连时开（强制对端主动来连） |
| `disable_relay_data` | 酌情（更安全，但可能让链路绕远、延迟↑） |

### 弱网 / 高丢包场景

- `enable_udp_fec` + `enable_udp_fec_quic` 开；
- 主用 **KCP**（重传更激进）；
- ⚠️ FEC 的降速结论**只在本低丢包线路成立**，换到抖动大的网络需重测。

### 已知局限

- QUIC 生效的代码路径尚未在源码中定位（行为经"对端拒绝 QUIC 输入即掉回
  基线"的对照实验证实）；机制待查。

---

## 5. 访问控制 ACL

EasyTier 内置的**防火墙/访问策略**，控制虚拟网内"谁能访问谁、哪些端口"。
**不碰宿主机 iptables**，是 EasyTier 自己的规则。

| 概念 | 含义 |
|---|---|
| 默认动作 | 未命中任何规则时：`默认允许` 或 `默认拒绝` |
| 规则 | 一条条"匹配 + 动作"（`允许`/`拒绝`） |
| 匹配维度 | 来源（成员/子网/组）、目标（成员/子网）、协议（TCP/UDP/ICMP）、端口（单/范围/全部） |
| 有状态跟踪 | 只统计已建立连接的流量（适合 TCP 允许规则） |
| 组（groups） | 给节点声明/加入"组身份"，规则里按组匹配 |
| 规则链 | `入站`/`出站`/`转发` 三类，规则分别作用于不同方向 |

**官方提醒**（`cn.yaml` `acl.trust_hint`）：永久成员属于**可信管理员**；
ACL 用于管理其正常流量，**不能防止设备管理员修改身份或策略**。
不可信设备请用**临时凭据**接入。

---

## 6. 与其他文档的关系

- 架构与验收：`docs/webui-official.md`
- 实测记录（含子网代理真机验证）：`test/results.md`
