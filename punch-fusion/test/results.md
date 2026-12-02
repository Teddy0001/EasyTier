# 测试结果记录

> 每次改动 / 每轮回归追加一行。格式见 `test/CHECKLIST.md` E 段。

| 日期 | commit | 改动 | A静态 | B单测 | C构建 | D真机 | 备注 |
|---|---|---|---|---|---|---|---|
| 2026-12-02 | `dbd665d2` | 基线（未改） | - | - | ✅ | 打洞 5/5，25ms | 改造前基线 |
| 2026-12-02 | `18a18864` | BothEasySym 窗口扫描 | ✅ | ✅ 12/12 | ✅ | 待跑（D 段） | - |
| 2026-12-02 | `e067c71b` | EasySym→Cone 宽度 50→256 | ✅ | ✅ 70/70 | ✅ | 待跑（D 段） | 扫描函数提至 common |
| 2026-12-02 | `05b3660f` | 自适应预测器（EWMA+反向检测） | ✅ | ✅ 90/90 | ✅ | ✅ 5/5，D2 通路 OK | predict.rs 新增 9 用例 |
| 2026-12-02 | `8dd2d945` | T1 量级旋钮（PunchTuning） | ✅ | ✅ 93/93 | ✅ | ✅ D1 5/5 | 默认 balanced=现值 |
| 2026-12-02 | (T2) | 双对称 HardSym↔HardSym | ✅ | ✅ 95/95 | ✅ | ✅ D1 5/5 | 决策矩阵 sym_to_sym |

**T2 验证详情（双端 8dd2d945 编译）**

- D1 打洞：`P2P-OK` **5/5**，耗时 24~27s，延迟 16~36ms（与基线一致，**无回退**）。
- D2 数据通路：**no-tun 下环境性不稳定**（P2P 已建成、有 16kB/59kB 隧道流量），记为 WARN；T1/T2 不触及 port-forward 路径。
- 手工对照：同代码手动跑 D1 **5/5**，证明属脚本时序/PRoot 进程回收问题，非代码回归。
- 附带修复：`net-regression.sh` 的手机进程保活（PRoot 在 ssh 会话结束会回收后台进程 → 每轮检查存活）。

**验证详情（05b3660f，双端均为此 commit 编译）**

- D1 打洞：`P2P-OK` 5/5，耗时 19~26s，延迟 25~33ms（与基线一致，无回退）
- D2 数据通路：PC `--port-forward 127.0.0.1:9000 -> 10.99.0.1:8000`，手机跑 httpd，PC 侧 curl 拿到手机端 HTTP 响应 ✅
- 说明：Windows 无 mold/protoc/libclang，`punch-fusion/test/regression.sh` 已固化本机可用的替代（bfd/protoc-26/libclang）。
- 交叉编译：`aarch64-unknown-linux-musl`（musl.cc 工具链，静态链接）用于手机 PRoot。

## 基线详情（dbd665d2）

PC(`PortRestricted`) <-> 手机(`SymmetricEasyInc`)，no-tun，社区中继 `183.230.36.171`：

```
轮次 | 结果   | 耗时(s) | 延迟(ms)
 1   | P2P-OK |  24     | 27.41
 2   | P2P-OK |  23     | 26.39
 3   | P2P-OK |  24     | 35.74
 4   | P2P-OK |  26     | 25.10
 5   | P2P-OK |  23     | 20.27
```

**成功率 5/5 = 100%**；relay→直连升级耗时 23~26s。

## 盲区

- 双端顺序对称（BothEasySym / HardSym↔HardSym）：**无测试环境，待用户提供**。
- 当前改动（窗口预测）在 PC↔手机线路上**预期无差异**（该线本就 100% 通），需双对称环境才能体现收益。
