# 本地运行指南

## 前置

```bash
# 1) 构建被测二进制（release）
cargo build --release -p easytier --bin easytier-core --bin easytier-cli

# 2) 依赖检查
python3 --version     # >= 3.8
cc --version          # 编译 shim 与 bypass blocker
unshare --version     # 隔离 netns（脚本自动使用）
```

无需 root：`unshare -Urn`（user + network namespace）在本机已可用。

## 基本用法

```bash
# 单个组合
bash punch-fusion/test/nat-sim-easytier.sh run <A档> <B档> [秒数]

# 例：锥形 ↔ 硬对称
bash punch-fusion/test/nat-sim-easytier.sh run eim random 60

# 全矩阵
bash punch-fusion/test/nat-sim-easytier.sh matrix 60

# relay 回落（UDP 双向黑洞）
bash punch-fusion/test/nat-sim-easytier.sh relay 60

# 清理残留
bash punch-fusion/test/nat-sim-easytier.sh cleanup
```

退出码：`0` = 打通，`1` = 超时未打通（CI 直接用它判定）。

## 环境变量

| 变量 | 默认 | 用途 |
|---|---|---|
| `CONNECT_TIMEOUT` | 60 | 等待打通的秒数 |
| `PUNCH_INTENSITY` | aggressive | 打洞强度 |
| `RUST_LOG_LEVEL` | info | 改为 `debug` 可看详细打洞/握手日志 |
| `LAB` | /tmp/opencode/natsim-et | 日志与临时文件目录 |
| `ET_DIR` | target/release | 二进制目录 |
| `NATSIM_INSIDE_NETNS` | 0 | 设为 1 表示已在 netns 内（跳过自动 unshare） |

## 判定口径（重要）

只有 **`cost=p2p` 且 `tunnel_proto=udp`** 才算打洞成功。

为什么必须限定 `udp`：TCP 会绕过模拟 NAT（shim 只拦 UDP），
若不限定会把「loopback TCP 直连」误判为打洞成功。详见
[architecture.md §6](./architecture.md)。

## 排障

### 一直 `未打通`

按顺序检查：

```bash
# 1) 判型是否正确
grep -oE 'my_nat_type=[A-Za-z()]+' $LAB/a.log | tail -1

# 2) 是否有打洞动作
grep -c 'hole punching' $LAB/a.log

# 3) 打洞包发往的地址
grep -oE 'dest_addr: [0-9.:]+' $LAB/a.log | sort -u | head

# 4) NAT 是否真的转发了
grep -o '"event":"[a-z_]*"' $LAB/nat-trace.jsonl | sort | uniq -c | sort -rn

# 5) 是否真的打通了（日志里最硬的证据）
grep 'hole punched socket' $LAB/a.log
```

`nat-trace.jsonl` 里的事件含义：

| 事件 | 含义 |
|---|---|
| `egress_captured` | 客户端发包被 shim 捕获 |
| `mapping_created` / `mapping_bound` | NAT 分配了公网映射 |
| `inbound_admitted` | 公网包被接纳（回程通） |
| `outbound_destination_unmapped` | 发往的目标不是任何公网映射（**私有地址直连尝试**，被丢弃是预期的） |
| `stun_mapping_observed` | STUN 探测成功 |
| `direct_blocked` | `--block-direct` 生效 |

### `p2p-udp` 出现了但仍报失败

说明 CLI 查询到了别的实例。确认 `--rpc-portal` 不同（harness 已分配 16881/16881）。

### 端口/进程残留

```bash
bash punch-fusion/test/nat-sim-easytier.sh cleanup
```

脚本的 cleanup 用 `ps` + `comm` 精确匹配，**不使用 `pkill -f`**
（后者会匹配脚本自身命令行并自杀）。

## 已知的慢速组合

`random ↔ random`（硬对称 × 硬对称）需要双向大量端口探测，**通常 30–90 秒**。
其它组合一般在 2–20 秒内完成。给 `CONNECT_TIMEOUT` 留 ≥ 110 秒较稳妥。
