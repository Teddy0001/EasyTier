# Web UI（复用官方 UI）—— 实现与验收

## 结论

本机 `easytier-core` 有了**和桌面端 / 手机端同款的网页面板**：界面来自官方
`easytier-frontend-lib`（`RemoteManagement` 组件），不是手写 UI。

## 架构

```
浏览器 ── HTTP/JSON ──▶ easytier-web-lite（Rust 桥, axum）
                          ├── 静态托管 web-lite/dist（官方 UI 构建产物）
                          └── /api/<method> → ApplicationClient ──RPC──▶ easytier-core:15888
```

- **桥必须 Rust**：core 的 RPC 是 protobuf over 自定义 tunnel，脚本语言说不了。
- 桥复用 core 的 `RemoteClientManager`（已提供全部 `handle_*` 默认实现），
  只需 3 个抽象方法就能拿到 `RemoteClient` 的 15 个能力。

## 组件

| 文件 | 作用 |
|---|---|
| `easytier/src/easytier-web-lite.rs` | Rust 桥（bin `easytier-web-lite`） |
| `punch-fusion/web-lite/` | 单机版前端（只挂 `RemoteManagement`，vite+vue） |
| `punch-fusion/web-lite/src/httpClient.ts` | HTTP 版 `RemoteClient`（对齐官方 `WebRemoteClient`） |

## 与前端的契约

桥端点 `/api/<method>` 与 `RemoteClient` 方法一一对应，**config 必须先经
`NetworkTypes.toBackendNetworkConfig()`**（前端 `httpClient.ts` 已做；否则会带
proto 未声明的 flags 字段导致 422）。

## 构建

```bash
# 1) 官方 UI 组件库
cd easytier-web/frontend-lib && pnpm install && pnpm build
# 2) 单机版前端
cd punch-fusion/web-lite && pnpm install --ignore-workspace && pnpm build
# 3) Rust 桥
cargo build --release -p easytier --features web-lite --bin easytier-web-lite
```

## 运行

```bash
easytier-core --no-listener --no-tun true --rpc-portal 127.0.0.1:15888 &   # 先起空白 core
easytier-web-lite --bind 127.0.0.1 --port 8919 \
  --rpc-portal tcp://127.0.0.1:15888 \
  --static punch-fusion/web-lite/dist \
  --state punch-fusion/web-lite/preset-pc.json
# 浏览器打开 http://127.0.0.1:8919
```

参数：`--bind` / `--port` / `--rpc-portal` / `--static` / `--state`。

## 预设（方案 B）：会合节点 + 高级默认勾选

`punch-fusion/web-lite/preset-{pc,phone}.json` 是持久化 state 文件的**预设种子**：
桥启动时按 `desired_enabled` 自动重放该网络，**无需手点"运行"**。两端各一份：

| 项 | 值 |
|---|---|
| 初始节点 `peer_urls` | `tcp://183.230.36.171:11010`（社区会合节点） |
| `listener_urls` | `tcp://0.0.0.0:11010` + `udp://0.0.0.0:11010` + `wg://0.0.0.0:11011`（**必须**，否则实例 `listeners=[]`，对端"no valid listener"） |
| `enable_quic_proxy` | **开**（主通道） |
| `enable_kcp_proxy` | **开**（兜底） |
| `latency_first` | **开** |
| `enable_udp_fec` | 关 |
| `disable_tcp_hole_punching` | **关**（不要开！见下） |
| `no_tun` | true |
| 虚拟 IP | PC `10.99.5.2` / 手机 `10.99.5.1`（同网 `webcreated`/`web-7788`） |

> 在网页"高级设置"里这些开关会**默认勾选**（取自 state 文件），可在 UI 里改并保存。
> 类似"低延迟+高带宽"依据见 `docs/web-console-guide.md` §4.1、`test/results.md`。

> **不要开 `disable_tcp_hole_punching`**：真机 A/B 实测（PC↔手机，锥↔锥）里，
> TCP 打洞**正是建立 p2p 的那条路径**——开=2/2 p2p，关=0/2 全卡 relay。
> 想"避免慢的 TCP 直连"不能靠这个开关（它会连带让 UDP 打洞也打不通）。

## 实测（已验收）

- 页面渲染官方 `RemoteManagement`：**选择网络 / 创建新网络 / 编辑网络**
  （基础设置、DHCP、网络名称、安全模式、初始节点、高级设置、端口转发、访问控制、运行网络）。
- `list_network_instance_ids` / `get_network_config` / `save_config` 等经桥到 core **全通**。
- 中文界面（lib 语言码为 `cn`）、**零 console/page 错误**。
- 已知踩坑：前端 config 必须 `toBackendNetworkConfig()`；`/api_meta.js` 需返回空 origin；
  Vue 需装 `primevue/{toastservice,dialogservice,confirmationservice}` + `<Toast/>等`。

## 重启自动恢复

core 空白启动时网络为空。桥在**启动**与 **reconnect** 时按状态文件的
`desired_enabled` 重放网络（`App::restore_desired()`，`load_configs` 幂等），
故 **core/桥重启后网络自动恢复，无需手点"运行"**（PC x86_64 + 手机 aarch64 已实测）。

## 配置项说明

各面板配置项（基础/高级开关注解、KCP vs QUIC、ACL、三种入口对比）见
`docs/web-console-guide.md`。

## 与旧手写面板的关系

~~`punch-fusion/web/panel.py`（手写简化面板）保留作备用~~ —— **已删除**（`a2c17dd4` 之后），
现只保留本官方 UI 版一套。
