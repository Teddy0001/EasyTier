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

本机精确复现 CI 的 `Run tests` 后，逐步装齐 CI 的依赖，失败数一路下降：

| 补齐的依赖 | 剩余失败 |
|---|---|
| 初始（无 brctl / 无 miniupnpd） | 58 |
| `apt install bridge-utils`（提供 `brctl`） | 7 |
| `apt install miniupnpd miniupnpd-iptables` | **3**（全是 DNS/并发噪声，见 §4） |

> **`miniupnpd` 装法有坑**：默认安装会弹 debconf 交互界面（"自动启动 MiniUPnP？"）
> 卡死。必须用非交互：
> ```bash
> sudo DEBIAN_FRONTEND=noninteractive apt-get install -y miniupnpd miniupnpd-iptables
> sudo systemctl disable --now miniupnpd     # 测试自己会起实例，别让系统服务占用
> ```

```bash
sudo apt-get install -y bridge-utils miniupnpd miniupnpd-iptables
sudo modprobe br_netfilter tun
sudo sysctl -w net.bridge.bridge-nf-call-iptables=0
sudo sysctl -w net.bridge.bridge-nf-call-ip6tables=0
sudo sysctl -w net.ipv6.conf.lo.disable_ipv6=0
sudo ip addr add 2001:db8::2/64 dev lo
sudo -E env "PATH=$PATH" EASYTIER_LINUX_BPF_INTEGRATION=required \
  ./target/debug/deps/easytier-<hash> --test-threads=32
```

### 3.1 打洞相关用例验证（**关键**）

`tests::upnp_test::instances_build_direct_connection_via_upnp_udp_hole_punch`
直接走 UPnP + UDP 打洞路径。补齐 `miniupnpd` 后 **通过**：

```
miniupnpd[289400]: postrouting rule #0: MASQUERADE 172.30.1.2 51075
test tests::upnp_test::instances_build_direct_connection_via_upnp_udp_hole_punch ... ok
```

**这间接验证了我们的打洞代码在真实 NAT + 真实 UPnP 环境下工作正常。**

## 4. 本机环境噪声（非代码问题，**已逐个取证**）

补齐全部 CI 依赖后，`easytier` crate 全量结果：
**896 passed / 3 failed / 4 ignored**（共 903）。

| 用例 | 单跑结果 | 根因（已取证） |
|---|---|---|
| `common::dns::tests::test_socket_addrs` | ❌ 稳定失败 | 该测试解析 `github-ci-test.easytier.cn` 并**断言恰好 2 条 A 记录**（CI 侧该域名配了 2 个 IP）。本机 DNS 只返回 1 条（`47.115.208.211`）。**纯外部 DNS 差异**，与代码无关。 |
| `instance::dns_server::tests::test_magic_dns_server_instance` | ✅ **单跑通过** | 32 线程并发下的端口/时序竞争 |
| `instance::dns_server::tests::test_magic_dns_update_replaces_records_for_same_client` | ✅ **单跑通过** | 同上 |

> 这三个**都不能归因于打洞改动**。

### 4.1 依赖补齐后的失败数变化（取证过程）

| 步骤 | 失败数 |
|---|---|
| 裸机（无 brctl / miniupnpd） | **58** |
| `apt install bridge-utils` | 7 |
| `apt install miniupnpd miniupnpd-iptables` | **3**（全是上面的 DNS/并发噪声） |

### 4.2 参考：easytier-core 全量

排除需 root/netns 的特权用例后：**1135 passed / 0 failed / 1 ignored**，
其中 `connectivity::hole_punch` **208 passed / 0 failed**。

## 5. 结论与建议

1. **可立即回归的部分**：`nat-lab.sh verify`（NAT 类型正确性）+ CI 全量单测。
2. **双对称真机替代**：建议直接用 **P2WLAN 的 `nat-sim`**（方案 A），
   它的 hard-hard 矩阵已经过 P2WLAN 官方 CI 验证，成本最低。
3. **本仓 `nat-lab2.sh`** 作为「内核级真实 NAT」的备选，拓扑还需一轮调试。

---

## 6. ⭐ 双对称验证已打通（推荐方案）

**`nat-sim-easytier.sh` 已完整跑通，全部组合 P2P 100%**，详见
`p5-double-symmetric-validation.md`。

```bash
./punch-fusion/test/nat-sim-easytier.sh run random random 60   # 硬对称↔硬对称
./punch-fusion/test/nat-sim-easytier.sh matrix 50              # 全矩阵
```

三个必须的对接参数（踩坑）：
1. 会合节点用 **TCP**（shim 劫持全部 127.x UDP）；
2. EasyTier 加 **`--bind-device false`**；
3. `nat_sim.py` 加 **`--egress-capture shim`**。

| 组合 | 结果 |
|---|---|
| step ↔ step | 5/5 ✅ |
| step ↔ random | 5/5 ✅ |
| **random ↔ random** | **5/5 ✅** |

> `nat-lab3.sh`（netns + iptables + bridge）作为内核级对照保留，
> 但其拓扑还需调优；**双对称回归请用 `nat-sim-easytier.sh`**。
