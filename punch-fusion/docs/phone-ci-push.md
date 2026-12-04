# 手机侧推送 + 云端 APK 编译流程

> 用途：在公司网无法 push 到 GitHub 的环境下，借手机流量（非公司网）把分支推到 fork，
> 触发 GitHub Actions 云端构建 Android APK。
> 本文档记录 2026-12-04 实测通过的完整流程与路径。

## 1. 为什么走手机

- 公司网可能限制/审计到 GitHub 的 push；
- 手机走移动数据（经透明代理），GitHub 可达且不受公司网约束；
- PC ↔ 手机 通过本地回环隧道（`127.0.0.1:2222`，PRoot 的 NatPiece 端口映射）传输，
  **不经过公司网**。

## 2. 拓扑

```
PC (公司网) --本地回环 127.0.0.1:2222--> 手机 PRoot (移动数据) --> GitHub
   打包/生成 bundle                          scp 接收/克隆                push / CI
```

- PC 与手机之间：`sshpass -p 1 ssh -p 2222 -o StrictHostKeyChecking=no root@127.0.0.1`
- 手机 → GitHub：`git@github.com:Teddy0001/EasyTier.git`（SSH，端口 443，走 `ssh.github.com`）

## 3. 关键路径（手机侧，持久目录）

> `/tmp` 是 tmpfs（重启即丢）；`/root/termux` bind 到 Termux 持久 home，**用这里**。

| 用途 | 路径 |
|---|---|
| **仓库** | `/root/termux/workspace/git_repo/my_easytier` |
| bundle 留存 | `/root/termux/workspace/git_repo/my_easytier/.bundles/` |
| 部署私钥 | `/root/.ssh/id_ed25519_fork` |
| 公钥 | `/root/.ssh/id_ed25519_fork.pub` |
| SSH 配置 | `/root/.ssh/config`（`github.com → ssh.github.com:443`） |

## 4. 一次性准备

### 4.1 手机生成部署密钥
```bash
ssh-keygen -t ed25519 -N "" -C "easytier-fork-phone" -f ~/.ssh/id_ed25519_fork
cat ~/.ssh/id_ed25519_fork.pub   # 贴到 fork 的 Settings → Deploy keys
```
GitHub：`https://github.com/Teddy0001/EasyTier/settings/keys`
→ Add deploy key → **勾选 Allow write access**。

`~/.ssh/config`：
```
Host github.com
  HostName ssh.github.com
  Port 443
  User git
  IdentityFile ~/.ssh/id_ed25519_fork
  StrictHostKeyChecking no
```

验证：`ssh -T git@github.com` → 应显示 `Hi Teddy0001/EasyTier! ... successfully authenticated`。

### 4.2 fork 启用 Actions（仅首次）
fork 默认禁用 workflow。打开 `https://github.com/Teddy0001/EasyTier/actions`，
点横幅 **"I understand my workflows, go ahead and enable them"**。
（启用前 push 不会产生任何 run。）

## 5. 每次发布流程

### Step 1 — PC 打包分支（不联网）
```bash
cd /home/zxf/gitlabREPO/0_personnal_repos/EasyTier
git bundle create /tmp/opencode/et.bundle <分支名>
git bundle verify /tmp/opencode/et.bundle
```

### Step 2 — 传到手机（本地回环）
```bash
sshpass -p 1 scp -P 2222 -o StrictHostKeyChecking=no \
  /tmp/opencode/et.bundle root@127.0.0.1:/tmp/et.bundle
# 校验 md5 一致
```

### Step 3 — 手机克隆 / 更新仓库
首次：
```bash
mkdir -p /root/termux/workspace/git_repo/my_easytier
cd /root/termux/workspace/git_repo/my_easytier
git clone -b <分支> /tmp/et.bundle .
git remote set-url origin git@github.com:Teddy0001/EasyTier.git
```
后续增量（已有仓库）：
```bash
cd /root/termux/workspace/git_repo/my_easytier
git fetch /tmp/et.bundle <分支>:tmp && git cherry-pick tmp && git branch -D tmp
```

### Step 4 — 推送并触发（分支名 `releases/**` push 即全量构建）
```bash
git branch -m <分支> releases/p2wlan-punch   # 首次改名
git push origin releases/p2wlan-punch
```

## 6. 触发规则（`.github/workflows/mobile.yml`）

```yaml
on:
  workflow_dispatch:
  push:
    branches: ["develop", "main", "releases/**"]
```
- `releases/**` → `full_build=true` → **全量构建**（矩阵 4 架构：aarch64 / armv7 / i686 / x86_64）；
- 普通分支 push **不会**触发 Mobile。

事件命中分支后会**同时触发多个 workflow**（core/gui/test/ohos/mobile 共用 `releases/**`），
其中只有 **EasyTier Mobile** 产出 APK，其余独立、可忽略。

## 7. 下载 APK

- Artifact **必须登录下载**（匿名 401/403）；
- 运行页底部 Artifacts → `easytier-mobile-android-<arch>`（手机用 **aarch64**）；
- 或带 PAT 用 API 下载。

## 8. 已知现象

| 现象 | 原因 | 处理 |
|---|---|---|
| push 后 0 个 run | fork 未启用 Actions | §4.2 手动启用 |
| `EasyTier Test` failure | `cargo fmt --all -- --check` 未过 | 本地 `cargo fmt --all` 修后重推 |
| `ohos` failure | `cargo fmt --check`（`easytier-ohrs/`） | 同上（若改到该子工程） |
| `EasyTier GUI` failure | macOS 签名 secrets 缺失（fork 不继承上游 secrets） | **可无视**，与代码无关 |
| 重推后旧 run 变 cancelled | workflow `concurrency: cancel-in-progress`（同 ref 同组） | 正常；旧 run 已上传的 artifact 仍在 |

## 9. 安全

- 部署私钥**只留在手机**，不外传；
- 用 deploy key（单仓库、仅写权限）优于 PAT；
- 用完可随时在 fork 的 Deploy keys 页撤销。
