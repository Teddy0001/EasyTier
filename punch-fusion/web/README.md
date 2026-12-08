# 本机 Web 控制面板（Web UI）

> 目标：**用浏览器替代桌面 App / 安卓 App**，无需 CLI，也无需账号或中心服务器。
> 位置：`punch-fusion/web/`（`panel.py` + `index.html`），零第三方依赖（Python 标准库）。

## 它是什么 / 不是什么

- ✅ **是**：管理**本机** `easytier-core` 的单机面板（状态、对端、路由、转发、安全、日志、设置 + 打洞强度）。
- ❌ **不是**：`easytier-web`（那是面向"集中管理多台设备/账号"的配置服务器，另一回事）。
- 面板像桌面 GUI 一样**托管一个 core 进程**：启动/停止/重启，改配置即时生效。

## 工作原理

```
浏览器 ──HTTP──> panel.py ──┬── 管理 easytier-core 进程（启动/停止/重启，含 --punch-intensity）
                            └── `easytier-cli -o json <cmd>` 读取所有状态
```

- 后端：`panel.py`（HTTP + 进程托管 + 转发 cli 的 JSON）。
- 前端：`index.html`（单文件，暗色、手机友好；仿 NatPiece 的 Tab 面板）。

## 快速开始

```bash
# 1) 确认二进制路径（core 与 cli 必须在同一版本）
ET_CORE=/path/to/easytier-core ET_CLI=/path/to/easytier-cli \
  python3 panel.py --bind 127.0.0.1 --port 8901

# 2) 浏览器打开
#    http://127.0.0.1:8901
```

参数（或环境变量）：
| 参数 | 环境变量 | 默认 |
|---|---|---|
| `--core` | `ET_CORE` | `easytier-core` |
| `--cli` | `ET_CLI` | `easytier-cli` |
| `--bind` | `PANEL_BIND` | `127.0.0.1` |
| `--port` | `PANEL_PORT` | `8899` |
| `--rpc-portal` | `ET_RPC_PORTAL` | `127.0.0.1:15888` |
| `--log` | `ET_LOG` | `/tmp/easytier-core-panel.log` |

## 面板能力

| Tab | 内容 |
|---|---|
| 状态 | core 运行状态（启动/停止/重启）、节点信息、对端列表（直连/中继/延迟） |
| 路由 | 路由表、连接器 |
| 转发 | 端口转发、映射监听、VPN Portal(WireGuard) |
| 安全 | ACL、白名单、统计 |
| 日志 | 实时日志 |
| 设置 | 网络名/密钥/初始节点/虚拟 IPv4/no-tun/**打洞强度**/**高级设置（方案 B 预设）**；保存或保存并重启 |

## 高级设置（方案 B 预设，默认勾选）

设置页新增四个高级开关，**默认按"方案 B（低延迟+高带宽）"预置**（依据 `docs/web-console-guide.md` §4.1、
`test/results.md` 真机实测）：

| 开关 | 默认 | 说明 |
|---|---|---|
| `enable_quic_proxy` | **开** | 主通道，跨隧道 TCP 转 QUIC（实测 ~20× 基线、延迟最低） |
| `enable_kcp_proxy` | **开** | 兜底（QUIC 不可用时退 KCP） |
| `latency_first` | **开** | 多跳时选总延迟最低路径（不会变慢） |
| `enable_udp_fec` | 关 | 实测低丢包线降速；仅高丢包网络考虑开 |

> 发起访问的一端必须开 `enable_*_proxy`，仅对端开无效（见 `docs/web-console-guide.md` §4.1）。
> 初始服务器节点默认 `tcp://183.230.36.171:11010`（社区会合节点）。

## 打洞强度（punch-intensity）

设置页可切三档，等价于 core 的 `--punch-intensity`：

| 档 | 含义 |
|---|---|
| `conservative` | 最小探测（易被限速的网络） |
| `balanced`（默认） | 历史 EasyTier 数值 |
| `aggressive` | 大扫描（OpenP2P 量级，硬对称成功率更高，但更易被识别） |

## API（供脚本/自测）

```
GET  /api/status            运行状态 + 当前配置 + 将执行的 argv
GET  /api/logs?n=300        日志尾部
GET  /api/cli?cmd=peer     透传 `easytier-cli -o json peer`（node/route/port-forward/… 同）
POST /api/config            {network_name,network_secret,peer,ipv4,no_tun,punch_intensity,
                             enable_quic_proxy,enable_kcp_proxy,latency_first,enable_udp_fec}
POST /api/control           {"action":"start"|"stop"|"restart"}
```

## 已知边界

- 面板托管的是**它自己启动的** core；若 core 由别处启动（如系统服务），面板只读不了它的状态（可改 `--rpc-portal` 指向该 core 的 RPC 以读取）。
- 默认只绑 `127.0.0.1`（安全）。要远程访问请自行加反向代理/鉴权，**勿直接暴露公网**。
