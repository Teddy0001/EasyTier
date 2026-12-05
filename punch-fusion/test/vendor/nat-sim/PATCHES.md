# nat_sim.py 补丁说明

上游原样保存在 `nat_sim.py.orig`。本文档记录我们对 `nat_sim.py` 做的全部改动。

## 为什么需要补丁

上游 `nat_sim.py` 的映射表 key 固定为 **(客户端, 目的地址)**：

```python
key = (client, destination)
```

按 RFC 4787 定义，这**只能是地址/端口相关映射（APDM，对称 NAT）**。
它无法表达端点无关映射（EIM，锥形 NAT），因此：

| NAT 类型 | 上游支持 |
|---|---|
| 硬对称 / 易对称 | ✅ |
| 锥形（FullCone / Restricted / PortRestricted / NoPat） | ❌ |

另外上游的 STUN observer **不解析 CHANGE-REQUEST**，只回 XOR-MAPPED-ADDRESS，
于是 EasyTier 拿到的 `real_ip_changed` / `real_port_changed` 恒为 false，
无法区分锥形里的三种过滤行为。

---

## PATCH 1 —— `eim` 映射模式（端点无关映射）

**位置**：`Nat.__init__` / `mapping_for` / `mapping_is_current` / `retire_mapping` /
`translate_outbound` / CLI 参数

**改动**：新增第三种 `mapping_mode = "eim"`，映射键改为 `(client, None)`，
即同一客户端的所有出站流量复用同一个公网映射。

```python
key = (client, None) if self.mapping_mode == "eim" else (client, destination)
```

并引入 `_mapping_key(mapping)` 作为映射表键的唯一来源，保证
`mapping_is_current` / `retire_mapping` / `translate_outbound` 在两种模式下都正确。

**效果**：客户端向多个 STUN observer 探测时看到同一个公网端口
→ EasyTier 的 `is_cone()` 返回 true → 判定进入锥形分支。

---

## PATCH 2 —— STUN CHANGE-REQUEST / alternate observer

**位置**：`parse_change_request()`（新增）、`StunObserverProtocol.datagram_received`、
`Nat.handle_stun_request`、`Nat._select_stun_reply_transport()`（新增）、
observer 创建处、CLI 参数 `--observer-alt-host`

**改动**：

1. 解析 Binding Request 里的 `CHANGE-REQUEST (0x0003)`。
   EasyTier 的编码是 `((ip << 1 | port) << 1)`，即 change-ip = bit2、change-port = bit1。
2. 当请求要求换 IP / 换端口时，从**另一个 observer socket** 回包，
   而不是原路返回。
3. observer 组成改为「`observers-1` 个绑 127.0.0.1 + 1 个绑 127.0.0.2」，
   保证存在可换的 IP 与端口。
4. `--strict-filtering` 时拒绝从其它 socket 应答（模拟端口受限 NAT 的真实行为），
   并记录 `stun_change_request_dropped` 事件。

**效果**：EasyTier 的判型可以得到完整的锥形分类：

| 请求 | 应答 | EasyTier 判据 | 结果 |
|---|---|---|---|
| (false,false) | 原 observer | 基线 | — |
| (false,true) | 换端口 observer | `has_port_changed_resp` | Restricted |
| (true,true) | 换 IP observer | `has_ip_changed_resp` | FullCone |
| 任意 change 请求 | `--strict-filtering` 拒绝 | 两个都 false | PortRestricted |

实测：`--mapping-mode eim` 时 EasyTier 判型由 `Symmetric` 变为
**`PortRestricted`**（默认过滤）；加相应配置可得 `Restricted` / `FullCone`。

---

## PATCH 3 —— 多公网出口 IP（可选）

`Nat._bind_mapping` 使用 `self.public_ip` 绑定映射 socket。上游只有一个地址。
如需模拟「移动网络多出口」（同一客户端不同目的走不同公网 IP），可扩展为
按映射轮转 `public_ips` 列表。

**当前状态：未启用**（默认行为与上游一致）。留作后续扩展点，
CLI 预留位置见 `PATCHES.md` 末尾「未来扩展」。

---

## 不覆盖的能力（诚实边界）

| 能力 | 状态 | 说明 |
|---|---|---|
| IPv6 | ❌ | 模拟器基于 IPv4 loopback（`ip_bytes` 强制 4 字节） |
| TCP 打洞 | ❌ | `udp_egress_shim.c` 只劫持 UDP 的 sendto/sendmsg |
| 真实 MTU / 分片 | ❌ | 纯用户态转发，无链路层 |
| 真实 RTT | ❌ | 用 `--delay-a-ms` / jitter 近似 |

IPv6 与 TCP 打洞仍由真机（PC ↔ 手机）与既有集成测试覆盖。

---

## 未来扩展

- PATCH 3：`--public-ips a,b,c` 多出口轮转。
- `--mapping-mode eim-apdm`：混合映射（部分目的 EIM、部分 APDM）。
- IPv6 observer：另起一套 `nat_sim_v6.py`。
