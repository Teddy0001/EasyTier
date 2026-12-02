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

### 进行中
- P2：端口预测器升级（步长建模 / EWMA / 反向检测）—— **已完成并接入 BothEasySym**。

### 待做
- P1 判型三维；P4 双对称 + 同步开火；P5 真机验证（需双对称环境）。

### 待补充的测试环境
- **双端对称**：两台手机流量，或手机流量 + 热点；用于验证窗口预测的实际收益。
- IPv6 直连：需 v6 可达对端。

### 环境备注
- 本机（PC）无 sudo、无 mold/protoc/libclang；回归脚本已固化替代方案。
- 手机交叉编译：`aarch64-unknown-linux-musl`（静态），工具链在 `/tmp/opencode/musl-cross/`。
- 代理：`source /home/zxf/下载/ai-coding-cli-workspace/tools/vpn_tools/vpn-on`（`10.121.80.57:7892`）。
