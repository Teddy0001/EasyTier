# 打洞仿真测试（simulation）

> 本目录收录 **EasyTier 打洞能力的仿真验证**：原理、NAT 覆盖范围、补丁说明、
> 本地与 CI 的运行方式、以及每轮跑批的结果快照。
>
> 入口脚本：`punch-fusion/test/nat-sim-easytier.sh`
> 模拟器：`punch-fusion/test/vendor/nat-sim/`（源自 P2WLAN，MIT，含我们的 3 个补丁）

## 文档索引

| 文档 | 内容 |
|---|---|
| [architecture.md](./architecture.md) | 三层结构（shim / nat_sim / EasyTier）与数据流 |
| [nat-coverage.md](./nat-coverage.md) | 6 类 NAT × 覆盖矩阵 × 不覆盖项（诚实边界） |
| [patches.md](./patches.md) | 对 nat_sim 的 3 个补丁：改了什么、为什么 |
| [running.md](./running.md) | 本地怎么跑（含排障） |
| [ci-integration.md](./ci-integration.md) | workflow 设计与门禁规则 |
| [results/](./results/) | 每轮跑批快照 |

## 30 秒速查

```bash
# 需要先构建（release）
cargo build --release -p easytier --bin easytier-core --bin easytier-cli

# 单场景：锥形 ↔ 硬对称
bash punch-fusion/test/nat-sim-easytier.sh run eim random 60

# 全 6 组合矩阵（本地回归）
bash punch-fusion/test/nat-sim-easytier.sh matrix 60

# relay 回落（UDP 全黑洞，必须仍能通信）
bash punch-fusion/test/nat-sim-easytier.sh relay 60

# 清理
bash punch-fusion/test/nat-sim-easytier.sh cleanup
```

NAT 档位：

| 档位 | 含义 | 对应真实网络 |
|---|---|---|
| `eim` | 端点无关映射（RFC 4787 EIM） | 锥形 NAT（多数家用路由器） |
| `step` | 地址端口相关 + 端口递增 | 易对称（中国移动/电信常见） |
| `random` | 地址端口相关 + 端口随机 | 硬对称（企业网关、部分 CGNAT） |

## 为什么需要这一套

真实打洞依赖运营商 NAT 行为，CI 的普通 runner 无法复现；双对称真机极难凑。
这套仿真把 NAT 行为**变成可编程、可重复、可进 CI 的测试**：

- 纯用户态，**不需要 root、不需要真实网卡**
- 确定性（`--seed` 固定），失败可复现
- 覆盖从锥形到硬对称×硬对称的完整谱系

## 与其它测试的分工

| 手段 | 覆盖 | 进 CI |
|---|---|---|
| `nat-sim-easytier.sh`（本目录） | 6 种 NAT 组合 + relay 回落 | ✅ `hole-punch.yml` |
| `tests::upnp_test::...udp_hole_punch` | 真实 miniupnpd + iptables | ✅ 已在 `test.yml` |
| `nat-lab*.sh`（netns + iptables） | 内核级 NAT 对照 | ❌ 仅本地调试 |
| 真机 PC ↔ 手机 | 真实运营商（易对称） | ❌ 手动 |
