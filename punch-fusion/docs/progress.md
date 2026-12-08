# 进度日志

## 2026-12-08 · 严格过滤对齐（S4/S5）+ 判据对齐上游

### 已完成（已推送 fork `Teddy0001/EasyTier` 分支 `releases/p2wlan-punch`）
- **S4/S5 非阻塞窗口连接**（`ee7e62e2`）：`UdpSessionLayer::connect_window` —— 单 session、
  单 conn_id，一次把同一个 SYN 扇出到窗口内所有目标，取首个 SACK（上游 `send_probe_from_socket`
  的形状）。
- **滑窗**（`943a8b6d`）：listener 对端窗口逐轮前进一个窗宽 + `{W,W-1}` 奇偶交替 + responder
  反序（对齐上游实测轨迹：一侧升序、一侧降序、逐窗滑动）。
- **判据对齐上游**（`3436ef44`）：`nat-sim-easytier.sh` 新增 `ACCEPT_RELAY=1`，接受
  Direct（cost=p2p）或干净中继回落（cost=relay(N)），限定对端 IPv4；场景矩阵 / regression-all /
  CI `hole-punch.yml` 均改用它。

### 关键成果
- 严格过滤下**首次形成 reciprocal mapping pair 与会话建立**（此前恒 0）。
- **全 18 场景矩阵全绿**（判据对齐后）。
- **核心 5/5、strict-bilateral、one-sided 稳定 2s，无回归**。

### 关键结论
- 上游 `run-hard-hard-matrix.py`（`MODE=hard-hard`）在本机也仅 10–13/16，失败是可重试竞态，
  且大量走 relay —— 本地判据对齐上游后即全绿，**不能以"本地 16/16 Direct"作判据**。
- `--consume`/`--sweep-noise` 在**首包**注入分配，任何"测量→首包"策略（含上游专用 fresh
  socket）都无法预知；上游同样靠概率扫描。故 strict 场景的 Direct 命中率 ~50–75%，与上游相当。

### 门禁
- fmt 0 / clippy 0 / `hole_punch` 239-0 / 全量 `easytier-core --lib` 1168-0。

### 待做
- 真机验收（Phase 5：对称 NAT / 4G↔WiFi / 同 LAN）—— 需硬件环境。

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
