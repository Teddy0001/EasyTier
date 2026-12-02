# 进度日志

## 2026-12-02

### 已完成
- 分支 `feat/p2wlan-punch`（基线 `origin/main` = `dbd665d2`）。
- 本机 Rust 工具链打通（protoc-26 + libclang-18 + bfd 链接器）。
- 手机 PRoot 部署 arm64 EasyTier；PC 部署 x86_64 EasyTier。
- 社区信令服务器实测（官方域名已失效，社区节点可用）。
- 双端 no-tun 打洞实测：**5/5 = 100%**，25ms。
- 建立 `punch-fusion/`（docs + test + 回归脚本 + 清单）。
- 改动 1（`18a18864`）：BothEasySym 窗口扫描。
- 改动 2（`e067c71b`）：EasySym→Cone 扫描宽度 50→256。
- 改动 3（`05b3660f`）：自适应端口预测器（EWMA + 反向检测）。
- **T1（`8dd2d945`）**：可调打洞强度 `PunchTuning`（默认 balanced=现值）。
- **T2（`005c2da9`）**：双对称 `SymToSym`（easy↔hard、hard↔hard 由放弃→尽力）。
- **T3（`f163c723`）**：rendezvous 同步开火（`start_delay_ms`）。
- **T4（`f163c723`）**：RFC 4787 三维 `NatCapabilities`（不动 proto）。

### 收尾
- `CHANGELOG.md` 汇总；`docs/todo.md` 更新。

### 待做
- 真机验收回归（D1 硬门）—— 见 `test/results.md`。

### 待补充的测试环境
- **双端对称**：两台手机流量，或手机流量 + 热点；用于验证窗口预测与双对称的实际收益。
- IPv6 直连：需 v6 可达对端。

### 环境备注
- 本机（PC）无 sudo、无 mold/protoc/libclang；回归脚本已固化替代方案。
- 手机交叉编译：`aarch64-unknown-linux-musl`（静态），工具链在 `/tmp/opencode/musl-cross/`。
- 代理：`source /home/zxf/下载/ai-coding-cli-workspace/tools/vpn_tools/vpn-on`（`10.121.80.57:7892`）。
