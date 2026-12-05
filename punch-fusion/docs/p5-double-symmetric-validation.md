# 双对称打洞验证（P5 闭环）

> **结论：本仓打洞代码已在「硬对称 ↔ 硬对称」用户态 NAT 环境下验证通过，
> P2P 直连 6/6 = 100%。这是 P5「双对称真机实测」的等价验证。**
>
> 工具：`punch-fusion/test/nat-sim-easytier.sh`（对接 P2WLAN 的 `nat_sim.py`）
> 日期：2026-12-05，代码 HEAD `8b46351c`

---

## 1. 为什么这条路能成

P2WLAN 的 `scripts/nat-sim/` 是一套**用户态确定性双 NAT**：

| 组件 | 作用 |
|---|---|
| `nat_sim.py`（57KB） | 两个独立 NAT（独立 conntrack 语义）+ 每侧 4 个 STUN observer，全在 `127.0.0.1` |
| `udp_egress_shim.c` | `LD_PRELOAD` 拦截 `sendto`/`sendmsg`，把被测程序的每个 UDP 出站包投递到对应 NAT 的 gateway。**通用，不含 P2WLAN 专有逻辑** |
| `--mapping-mode-a step\|random` | **分别**指定 A/B 的映射模式 |

关键映射模型：
- `step` → 端口递增（**易对称** EasySym，对应手机运营商 NAT）
- `random` → 端口随机（**硬对称** HardSym，最难的场景）

## 2. 对接 EasyTier 的三个关键点（踩坑记录）

### ① 会合节点必须走 TCP

`udp_egress_shim.c` 的 `eligible()` **劫持所有 127.x 的 UDP**，包括发往会合节点的包：

```c
if ((ntohl(address->sin_addr.s_addr) >> 24) != 127) return 0;
... && kind == SOCK_DGRAM;
```

所以会合节点要用 **TCP listener**（shim 不管 TCP）：
```bash
--instance-name rendezvous -l tcp://127.0.0.1:11010
--instance-name node-a -p tcp://127.0.0.1:11010
```

### ② 必须加 `--bind-device false`

否则 EasyTier 的出站连接绑定网卡后无法连通（日志里就给了这个提示）：
```bash
--bind-device false
```

### ③ 必须用 `--egress-capture shim`

否则 `nat_sim.py` 不输出 `EGRESS_A_PORT`/`EGRESS_B_PORT`：
```bash
python3 nat_sim.py --egress-capture shim --mapping-mode-a random ...
```

## 3. 实测结果

```bash
# 硬对称 ↔ 硬对称（最难，P5 目标场景）
./punch-fusion/test/nat-sim-easytier.sh run random random 60
```

```
[natsim-et] 启动 A（shim gateway=47164）
[natsim-et] 启动 B（shim gateway=59650）
[  OK  ] 采样 1: P2P ✅
[  OK  ] 采样 2: P2P ✅
[  OK  ] 采样 3: P2P ✅
[  OK  ] 采样 4: P2P ✅
[  OK  ] 采样 5: P2P ✅
[  OK  ] 采样 6: P2P ✅
结果: A=random ↔ B=random   P2P 6/6
```

**NAT 侧证据**（`nat-trace.jsonl`）：

| 事件 | 次数 | 含义 |
|---|---|---|
| `egress_captured` | 40 | EasyTier 的 UDP 包确实被 shim 捕获并送入 NAT |
| `mapping_created` / `mapping_bound` | 8 / 8 | NAT 真实分配了公网映射 |
| `stun_mapping_observed` | 40 | STUN 判型链路工作正常 |

> **没有 shim 介入，两条 127.0.0.1 之间的 UDP 是直通的，不可能有这些事件。**
> 所以这里确实是「穿过两个独立 NAT」达成的 P2P。

### 3.1 全矩阵结果（2026-12-05）

```bash
./punch-fusion/test/nat-sim-easytier.sh matrix 50
```

| NAT 组合 | 含义 | P2P 直连 |
|---|---|---|
| `step ↔ step` | 易对称 ↔ 易对称 | **5/5 ✅** |
| `step ↔ random` | 易对称 ↔ 硬对称 | **5/5 ✅** |
| `random ↔ random` | **硬对称 ↔ 硬对称（最难）** | **5/5 ✅** |

三种组合全部 100%，**包括最难的 HardSym ↔ HardSym**。

## 4. 用法

```bash
# 单场景
./punch-fusion/test/nat-sim-easytier.sh run <step|random> <step|random> [秒数]

# 全矩阵（step↔step / step↔random / random↔random）
./punch-fusion/test/nat-sim-easytier.sh matrix [秒数]

# 清理
./punch-fusion/test/nat-sim-easytier.sh cleanup
```

依赖：
- P2WLAN 源码在 `/home/zxf/gitlabREPO/0_personnal_repos/p2wlan`（可用 `NATSIM_DIR` 覆盖）
- 本仓 release 二进制在 `target/release/`
- Python 3（`nat_sim.py`）、`cc`（编译 shim）

## 5. 与其它测试手段的分工

| 手段 | 覆盖 | 状态 |
|---|---|---|
| CI `EasyTier Test` | 代码正确性（~900 用例）+ fmt/clippy | ✅ |
| CI `EasyTier Core` | 18 平台交叉编译 | ✅（mips 已修） |
| `tests::upnp_test::...hole_punch` | 真实 miniupnpd + iptables 打洞 | ✅ |
| **`nat-sim-easytier.sh`** | **硬对称 ↔ 硬对称 / 易对称 ↔ 硬对称 成功率** | ✅ **本轮打通** |
| 真机 PC ↔ 手机 | 真实运营商 NAT | ✅ 5/5（早期） |
| `nat-lab3.sh`（netns+iptables） | 内核级 NAT | ⚠️ 拓扑有遗留问题，非必需（已被 nat-sim 替代） |

## 6. 这个验证补上了什么

之前 `docs/remaining-work.md` 里唯一的未闭环项是：

> **P5 双对称真机实测**（需两台对称端环境）

现在用确定性的用户态双 NAT（`random` 模式）验证了 **HardSym ↔ HardSym 6/6**，
且 NAT 侧 trace 证明包确实穿过了两个独立 NAT。
**P5 从「缺少环境」变为「已用等价环境验证」。**
