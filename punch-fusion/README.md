# punch-fusion — EasyTier 打洞融合改造（工作区）

本目录是 **打洞改造工程** 的自有产物（设计文档 / 测试清单 / 回归脚本 / 结果记录），
与上游 EasyTier 源码隔离，避免污染上游 `docs/`。

- 上游仓库：`/home/zxf/gitlabREPO/0_personnal_repos/EasyTier`
- 开发分支：`feat/p2wlan-punch`（基线 `origin/main` = `dbd665d2`）
- 改造目标：**EasyTier 骨架 + P2WLAN 打洞算法 + OpenP2P 量级旋钮**
- 参照实现（只读）：
  - P2WLAN：`/home/zxf/gitlabREPO/0_personnal_repos/p2wlan`
  - OpenP2P：`/home/zxf/gitlabREPO/0_personnal_repos/openp2p`

## 目录

```
punch-fusion/
  docs/
    design.md        # 改造设计（阶段划分、改动点）
    design-full.md   # 完整移植方案（原稿备份）
    comparison.md    # 三版对比（本融合版 vs 原版 EasyTier vs P2WLAN）
    execution-plan.md # 执行计划（剩余任务 + 每项验收门）
    progress.md      # 进度日志（每阶段/每次改动）
    nat-profile.md   # 实测网络画像（手机 / PC）
    discovery-isolation.md # 会合节点隔离性实测（两端连不同社区节点能否互通）
    endpoint-config.md     # 端点配置：会合节点 vs STUN 判型服务器（默认值 + 可配入口）
    wiring-plan.md    # 执行清单：P2WLAN 全量接线 + 打洞提速（默认不变）
    webui-official.md     # Web UI（复用官方 UI）实现与验收
    web-console-guide.md  # 网页控制台配置项说明 + 低延迟/高带宽建议
    android-apk-github-actions.md # 安卓 APK 云端构建（GitHub Actions）
  test/
    CHECKLIST.md     # 回归测试清单（每次改动必看）
    regression.sh    # 自动化回归（cargo check/test/build）
    net-regression.sh# 真机回归（PC<->手机 打洞 N 轮）
    results.md       # 测试结果记录
```
