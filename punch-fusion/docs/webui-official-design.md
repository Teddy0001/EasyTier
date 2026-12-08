# Web UI（复用官方 UI）实现设计

## 目标

给本机 `easytier-core` 一个**网页控制端**，界面**复用官方 `easytier-frontend-lib`**
（与桌面 GUI / 手机 App 同款 UI），只把数据通道从 Tauri 换成 HTTP。

## 事实基础（已核实）

- **官方 UI 组件库**：`easytier-web/frontend-lib`（Vue + PrimeVue），已成功构建
  （`dist/easytier-frontend-lib.js` 1.4MB + `style.css` 924KB）。
- **核心组件**：`RemoteManagement.vue`，props `{ api: RemoteClient, instanceId, ... }`。
  桌面 GUI `pages/index.vue` 就是 `<RemoteManagement :api="remoteClient" .../>`，
  `remoteClient = new GUIRemoteClient()`（Tauri 实现）。
- **接口**：`RemoteClient`（`frontend-lib/src/modules/api.ts`）15 个方法
  （validate_config / run_network / get_network_info / list_network_instance_ids /
  save_config / get_network_config / get_network_metas / vpn-portal 三连 / generate_config /
  parse_config / delete_network / update_network_instance_state）。
- **后端**：core 已内置 `api.manage.WebClientService`（`ProcessManagementRpc`），
  经 `rpc-portal` 可达；`easytier-core::management::full::remote_client::RemoteClientManager`
  已提供**全部 handler 的默认实现**（`handle_*`），桥只需实现 3 个抽象方法。
- **连接**：GUI remote 模式用 `runtime_rpc_dialer(url).connect()` 拿 tunnel，
  再 `ApplicationClient::connect_or_reconnect(&mut slot, tunnel, repository)`
  （`easytier/src/proto/rpc/standalone.rs` + `easytier-core/.../application_client.rs`）。

## 架构

```
浏览器 ── HTTP/JSON ──▶ easyweb（新 Rust 桥, axum）
                          ├── 静态托管前端 dist（rust-embed）
                          └── 每个方法 → ApplicationClient/RemoteClientManager ──▶ core rpc-portal
```

- **桥必须 Rust**：core 的 RPC 是 protobuf over 自定义 tunnel，Python 无法直说。
- 桥 = `RemoteClient` 的 15 个方法 → `ApplicationClient` 的对应调用。
- 前端 = **只取 `RemoteManagement`**（单机模式），**不含** DeviceList/Dashboard/Login
  （那些是服务器侧"多设备控制台"）。

## 实现步骤

1. **新 crate `easytier-web-lite`**（或加入 easytier 的 bin），依赖 `axum` + `rust-embed`。
2. **`ManagementHost` 实现**：`emit`（可无操作/SSE）、`shared_tun=false`、`observe_instance`（no-op）。
3. **连 core**：`runtime_rpc_dialer(tcp://127.0.0.1:15888)` → `ApplicationClient::new`。
4. **HTTP 路由**：`POST /api/v1/<method>`（与前端 `RemoteClient` 一一对应），
   body/返回用 JSON（serde）。
5. **静态托管**：`rust-embed` 打进 `frontend dist` 的"单机版"页面
   （新建 `web-lite/` 前端：只挂 `RemoteManagement`，vite 构建）。
6. **部署**：桥自带静态托管，直接浏览器打开（早期设想的 `panel.py` 反代已作废）。

## 前端（单机版页面）

新建 `punch-fusion/web-lite/`（vite + vue），内容：
```ts
// remote client: fetch 实现 RemoteClient（和前端 HTTP 桥对应）
<RemoteManagement :api="httpClient" v-model:instance-id="instanceId" />
```
- 复用 `easytier-frontend-lib`（pnpm link 或 workspace 依赖）。
- 不含路由/登录，单页。

## 兼容与回退

- ~~现手写面板（`punch-fusion/web/panel.py` + `index.html`）保留，作为轻量/备用。~~
  **已删除**：现只保留官方 UI 桥（`easytier-web-lite`）一套。
- 新桥失败不影响 core 本身。
