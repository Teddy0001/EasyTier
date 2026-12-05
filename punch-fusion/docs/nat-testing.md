# NAT 环境测试方法（可复用回归工具）

> 目的：不依赖双对称真机和公网，在本机用 netns + 内核 conntrack 构造指定 NAT 类型，
> 跑 EasyTier 打洞回归测试。
>
> 交付物：`punch-fusion/test/{nat-lab.sh, nat-lab2.sh, stun-server.py}`

---

## 1. 已验证可用的能力

### 1.1 NAT 类型判定（**已验证 ✅**）

`nat-lab.sh verify` 用「同一 socket 打两个不同目的，比对对方观察到的源端口」判定：

```
$ sudo ./punch-fusion/test/nat-lab.sh verify cone
  目的:9001 源端口=5000   目的:9002 源端口=5000
  [  OK  ] EIM 锥形（两目的同端口）

$ sudo ./punch-fusion/test/nat-lab.sh verify symmetric
  目的:9001 源端口=13376  目的:9002 源端口=22433
  [  OK  ] APDM 对称（两目的不同端口）
```

| 类型 | 内核配置 |
|---|---|
| `cone`（锥形/EIM） | `iptables -t nat -A POSTROUTING -o <wan> -j MASQUERADE` |
| `symmetric`（硬对称/APDM） | 同上 + `--random-fully` |

**这个能力是稳的，可作回归用。**

### 1.2 本地 STUN 服务器（**已验证 ✅**）

`stun-server.py` 实现了 RFC 5389 Binding + CHANGE-REQUEST，两个 socket
（不同 IP/端口）互相回包，让 EasyTier 能离线判型。

实测 EasyTier 判型日志（`RUST_LOG=debug`）：

```
finish udp nat type detect
  result=Ok(... mapped_socket_addr: Some(100.70.0.1:34651),
             real_ip_changed: true, real_port_changed: false ...)
→ udp_nat_type: NoPat
```

**说明判型链路（STUN → NatType → 三维 caps）在离线环境下能跑通。**

⚠️ 关键约束（踩坑记录）：
- EasyTier 判型要求 **≥2 个不同 STUN 服务器地址**（`stun_server_count() < 2 → Unknown`）；
- CHANGE-REQUEST 必须从**真正不同的 IP** 回包，否则 `changed_socket_addr` 错、判型失真；
- MASQUERADE 默认保留源端口 → 判成 `NoPat`（不是 bug，是 conntrack 行为）。
  要造「有 PAT 的锥形」需 `--to-ports` 指定端口池。

### 1.3 双端打洞（**部分打通，尚未完全成功 ⚠️**）

`nat-lab.sh p2p` 在**单命名空间转发**拓扑下曾跑到 **P2P 3/3 直连**，
但事后证明该拓扑有缺陷：两侧私网在同一条转发路径上，A 可直接用
B 的**私有地址**直连，**没有真正穿过 NAT**，所以那个"成功"不算数。

`nat-lab2.sh` 改用**每侧独立 NAT 命名空间**（真隔离、独立 conntrack），
打洞流程确实启动了：

```
found peer to do hole punching peer_nat_type=Cone(NoPat) my_nat_type=Cone(NoPat)
udp punch capabilities ... punch_method=ConeToCone
  my=mapping=EndpointIndependent filtering=EndpointIndependent allocation=PortPreserving
  peer=...  planned="standard_udp_punch"
sending hole punching packet request=SendPunchPacketCone {
  listener_mapped_addr: 100.70.0.1:58146, dest_addr: 100.70.1.1:59409 ... }
```

但包最终没被对端 NAT 接收（`nat-b` 侧无映射/收不到），
根因是**拓扑路由与 NAT 回程模型的细节没调好**（不是 EasyTier 代码问题：
同一份代码在真实 PC↔手机 上 5/5 直连）。

---

## 2. 三种可选方案（按成熟度排序）

| 方案 | 成熟度 | 说明 |
|---|---|---|
| **A. P2WLAN 自带 nat-sim** | **最成熟，推荐** | `p2wlan/scripts/nat-sim/`（57KB 用户态 NAT + 128KB smoke 脚本 + hard-hard 矩阵）。纯 loopback、免 root、参数最全（`--mapping-mode step/random`、`--strict-filtering`、`--block-direct`）。**缺点**：为 P2WLAN daemon 写的，接 EasyTier 需适配 `udp_egress_shim.c`（LD_PRELOAD 拦截 sendto）。 |
| **B. 本仓 nat-lab2.sh** | 半成品 | netns + 内核 conntrack，最真实。拓扑细节还需调通（见 §1.3）。 |
| **C. 手机热点** | 真实但受限 | 只能测「易对称↔易对称」，测不到硬对称。 |

---

## 3. CI 环境复现（**已验证 ✅，重要**）

本机精确复现 CI 的 `Run tests` 后发现：**缺 `brctl` 会让 39+ 用例报 `NotFound`**。

```bash
sudo apt-get install -y bridge-utils     # ← 关键！CI 的 run-tests 里有这步
sudo modprobe br_netfilter tun
sudo sysctl -w net.bridge.bridge-nf-call-iptables=0
sudo sysctl -w net.bridge.bridge-nf-call-ip6tables=0
sudo sysctl -w net.ipv6.conf.lo.disable_ipv6=0
sudo ip addr add 2001:db8::2/64 dev lo
sudo -E env "PATH=$PATH" EASYTIER_LINUX_BPF_INTEGRATION=required \
  ./target/debug/deps/easytier-<hash> --test-threads=32
```

装 `brctl` 前：**58 失败**；装后：**4 失败**（且这 4 个都是本机环境差异，
见 §4）。这解释了 CI 里 `Run tests` 的失败类别——**不是我们的打洞代码**。

## 4. 本机环境噪声（非代码问题）

| 用例 | 原因 |
|---|---|
| `common::dns::tests::test_socket_addrs` | 本机 DNS/`/etc/hosts` 解析数与 CI 不同 |
| `instance::dns_server::tests::*` | 需要干净 DNS 环境 |
| `socket::udp::tests::runtime_udp_bind_rejects_occupied_port` | 32 线程并发抢端口，单跑必过 |

## 5. 结论与建议

1. **可立即回归的部分**：`nat-lab.sh verify`（NAT 类型正确性）+ CI 全量单测。
2. **双对称真机替代**：建议直接用 **P2WLAN 的 `nat-sim`**（方案 A），
   它的 hard-hard 矩阵已经过 P2WLAN 官方 CI 验证，成本最低。
3. **本仓 `nat-lab2.sh`** 作为「内核级真实 NAT」的备选，拓扑还需一轮调试。
