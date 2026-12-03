# 安卓 APK 构建（GitHub Actions 云端）

本文说明如何用官方 `mobile.yml` workflow 在 **GitHub 云端**编译出**含打洞改造
（`feat/p2wlan-punch`）的安卓 APK**，并说明它与官方 App 的互联关系。
本地无需安装 Android 环境（JDK/SDK/NDK 由 GitHub runner 现场安装）。

> 结论先行：**跑官方 `mobile.yml`，触发条件是 `workflow_dispatch` 或
> `releases/**` 分支**；签名 keystore 已在仓库，**开箱即用**。

---

## 1. 与官方 App 的互联关系

- **协议层向后兼容**：本改造仅新增 `peer_rpc.proto` 的
  `optional uint32 start_delay_ms = 6`（rendezvous）。官方旧版会**忽略该未知
  字段**，缺省即旧行为（`rpc.rs` `unwrap_or(0)`）→ **官方 App ↔ 改造 core
  可正常组网、打洞、互通**。
- **官方 App 内嵌的是官方 core**（构建时把 Rust 静态库编进 APK，见
  `gen/android/app/build.gradle.kts` 的 `rust {}`），**不含本改造**。
- 想让**手机也跑改造 core**，必须按本文重编 APK。

---

## 2. 背景事实（源码/CI 实证）

| 项 | 值 / 结论 |
|---|---|
| workflow | `.github/workflows/mobile.yml` |
| 触发 | `workflow_dispatch`、push 到 `develop`/`main`/`releases/**`、PR |
| **完整构建** | `full_build = (workflow_dispatch) OR (分支名以 releases/ 开头)`；**普通 push 只 `cargo check`，不出 APK** |
| **签名** | `upload-keystore.jks` **已在仓库并被 git 跟踪**；`keystore.properties` 也在 → **无需自备签名** |
| 产物 | `apk/*/release/*.apk`（已签名 release 包）→ Actions artifact `easytier-mobile-android-<arch>` |
| 默认矩阵 | `aarch64`（`full_build` 时额外 armv7/i686/x86_64） |
| 云端环境 | GitHub 免费 `ubuntu-latest` 虚拟机 + workflow 现场 `apt`/`setup-*` 装 JDK21、Rust1.95、protoc35.1、Node/pnpm、Android SDK34、NDK26 |
| applicationId | `com.kkrainbow.easytier`；`minSdk=24`，`targetSdk=34` |

---

## 3. 执行步骤

### 前置

- GitHub 账号；本仓库已 fork 到 `https://github.com/Teddy0001/EasyTier`；
- push 需认证（Personal Access Token 或 `gh auth login`）。

### 第 1 步：把改造分支推到 fork

```bash
cd <本地 EasyTier 仓库>

git remote add myfork https://github.com/Teddy0001/EasyTier.git   # 若已存在则 set-url
git push myfork feat/p2wlan-punch
```

### 第 2 步：触发**完整构建**（二选一）

**方式 ① 手动 `workflow_dispatch`（推荐）**

1. 打开 `https://github.com/Teddy0001/EasyTier/actions`；
2. 左侧选 **EasyTier Mobile**；
3. 右上 **Run workflow** → 选分支 **`feat/p2wlan-punch`**（必须选对！否则编的是
   fork `main`，不含改造）→ **Run**；
4. `workflow_dispatch` → `full_build=true` → 编译出 APK。

**方式 ② 推 `releases/**` 分支**

```bash
git push myfork feat/p2wlan-punch:releases/local
# 分支名以 releases/ 开头 → full_build=true → 编译
```

> ⚠️ 只 push 到 `main`/`develop` **不会出 APK**（只 `cargo check`）。

### 第 3 步：取产物

1. Actions → **EasyTier Mobile** → 最新 run → **build-mobile** job；
2. 等任务完成（云端现装环境 + 编译，较慢）；
3. 页面底部 **Artifacts** → 下载 `easytier-mobile-android-aarch64`；
4. 解压得 `*.apk`（已签名 release 包）。

### 第 4 步：装机

```bash
adb install -r easytier-*-aarch64-*.apk     # 现代手机用 aarch64
# 或把 apk 传手机手动安装
```

---

## 4. 注意事项 / 风险

1. **必须选对分支**：`workflow_dispatch` 时选 `feat/p2wlan-punch`，否则编出
   的是 fork `main`（不含改造）。
2. ⚠️ **签名为官方密钥**：`upload-keystore.jks` 来自官方仓库，用它产出的 APK
   **签名身份与官方一致**（package `com.kkrainbow.easytier`）。→ 能覆盖安装官方
   版，但**仅供自用/测试，切勿分发**（等同冒用官方签名）。
3. **私有仓库成本**：GitHub Actions 私有仓库有免费分钟数上限（Android 构建较
   重），公开仓库免费。
4. **fork workflow 首次运行**：GitHub 可能提示确认/授权，按页面指引操作。
5. **架构**：现代手机 **aarch64**；32 位老设备 armv7。

---

## 5. 相关文档

- 网页控制台配置：`docs/web-console-guide.md`
- Web UI 实现与验收：`docs/webui-official.md`
- 打洞改造实测：`test/results.md`
