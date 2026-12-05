# CI 集成方案

## workflow 文件

`.github/workflows/hole-punch.yml`

## 设计要点

### 1. 独立 workflow，不并入 `test.yml`

| 原因 | 说明 |
|---|---|
| 失败定位清晰 | 打洞矩阵失败不会被 2260 个单测淹没 |
| 不拖慢主 Test | 矩阵本身要跑几分钟 |
| 可独立重跑 | 只重跑打洞，不必重跑全量测试 |

### 2. 矩阵 job：6 个 NAT 组合并发

```yaml
strategy:
  fail-fast: false
  matrix:
    include:
      - { name: "cone↔cone",       a: eim,    b: eim    }
      - { name: "cone↔easysym",    a: eim,    b: step   }
      - { name: "cone↔hardsym",    a: eim,    b: random }
      - { name: "easysym↔easysym", a: step,   b: step   }
      - { name: "easysym↔hardsym", a: step,   b: random }
      - { name: "hardsym↔hardsym", a: random, b: random }
```

`fail-fast: false` 保证一次跑完所有组合，能一次看到全貌。

### 3. relay 兜底 job

`--block-direct` 把所有 UDP 数据面强制黑洞，验证打洞失败时仍能经 relay 通信。
这是「打洞不通也不至于失联」的保障。

### 4. 门禁：结果聚合 job

```yaml
hole-punch-result:
  if: always()
  needs: [ nat-matrix, relay-fallback ]
  steps:
    - run: |
        test "${{ needs.nat-matrix.result }}" = "success"
        test "${{ needs.relay-fallback.result }}" = "success"
```

用 `if: always()` + 显式断言，保证任何一个子 job 失败都能被捕获
（GitHub 的 `needs` 默认行为在 skip 时会误判为通过）。

### 5. 判定口径（确定性）

不依赖"采样若干次、通过率阈值"，而是：

> 在 `CONNECT_TIMEOUT` 窗口内，`easytier-cli -o json peer list`
> **出现过一次** `cost=p2p` 且 `tunnel_proto=udp` → 该组合通过

比采样率更接近「最终有没有打通」这个事实。

## 触发条件

```yaml
on:
  push:            { branches: ["releases/**", "main", "develop"] }
  pull_request:    { branches: ["main", "develop"] }
  workflow_dispatch:
```

## CI runner 要求

| 需求 | 说明 |
|---|---|
| `build-essential` | 编译 `udp_egress_shim.so` 和 `bypass_blocker.so` |
| `unshare`（util-linux） | 脚本自动用 `unshare -Urn` 隔离到只有 lo 的 netns |
| 无需 root | 全流程用户态 |
| 无需真实网卡 | 只在 loopback 上跑 |
| 时长 | 每个组合 timeout-minutes: 20（硬对称最慢） |

## 与主 Test workflow 的关系

| workflow | 验证什么 | 时长 |
|---|---|---|
| `test.yml` | 代码正确性（fmt/clippy/2264 单测） | ~30 min |
| **`hole-punch.yml`** | **打洞在各 NAT 下的成功率** | ~10-20 min |
| `core.yml` | 18 平台交叉编译 | ~30 min |

三者互补，互不阻塞。

## 已知限制与对策

| 限制 | 对策 |
|---|---|
| 硬对称组合耗时较长 | `CONNECT_TIMEOUT=90`，`timeout-minutes: 20` |
| 偶发握手时序抖动 | workflow 里 `CONNECT_TIMEOUT` 放宽到 90s |
| 失败时需要日志 | `if: failure()` 上传 `$LAB` 目录为 artifact |

## 后续可扩展

1. **加网络损伤组合**：`--loss 0.05`、`--delay-a-ms 100`、`outage` 等
2. **relay 吞吐回归**：`relay_bps_limit` 类用例
3. **调度**：`schedule: cron` 每日回归一次，捕捉长周期抖动
4. **结果归档**：把每轮 `nat-trace.jsonl` 关键指标汇总成 artifact

## 本地等价命令

CI 里跑的就是这一行：

```bash
bash punch-fusion/test/nat-sim-easytier.sh \
  run "${{ matrix.a }}" "${{ matrix.b }}" 60
```

本地复现完全相同（见 `running.md`）。
