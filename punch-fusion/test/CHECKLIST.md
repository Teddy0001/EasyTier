# 回归测试清单（CHECKLIST）

> **每完成一个功能改动，必须按本清单从上到下跑一遍。**
> 全部通过才可提交；任何一步失败，先修复或补充对应 case 再继续。

## 约定

- 环境变量（构建所需）由 `test/regression.sh` 自动设置。
- 手机通路（natpiece）：`sshpass -p 1 ssh -p 2222 root@127.0.0.1`（PRoot）。
- 会合节点用社区节点（见 `docs/nat-profile.md`）。

---

## A. 静态检查（每次改动）

- [ ] A1 `cargo fmt --all -- --check`（或至少对本文件 `cargo fmt`）
- [ ] A2 `cargo check -p easytier-core` 无新 warning
- [ ] A3 若改了 proto/接口：`cargo check -p easytier`

## B. 单元测试（每次改动）

- [ ] B1 `cargo test -p easytier-core --lib connectivity::hole_punch` 全绿
- [ ] B2 新增功能必须有对应单测（**无测试不算完成**）
- [ ] B3 边界用例：端口上下界（1 / 65535）、饱和、去重、空输入

## C. 构建（每次改动）

- [ ] C1 `cargo build --release -p easytier` 成功
- [ ] C2 产物存在：`target/release/easytier-core`

## D. 行为回归（改动触及打洞逻辑时）

- [ ] D1 **PC↔手机 no-tun 打洞 N 轮**（`test/net-regression.sh`），成功率不下降
- [ ] D2 端到端数据通路验证（port-forward 拉一次真实 HTTP 内容）
- [ ] D3 日志中 **无** `panic` / `ERROR` 级异常（除已知可忽略项）

## E. 记录（每次改动）

- [ ] E1 `test/results.md` 追加一行：日期 / commit / 改动 / A-D 结果
- [ ] E2 `docs/progress.md` 更新阶段状态

## F. 未覆盖项（已知盲区，随环境补充）

- [ ] F1 **双端顺序对称** 场景（BothEasySym / HardSym↔HardSym）——**当前无合适环境，待用户提供**
- [ ] F2 IPv6 直连路径（需 v6 可达对端）
- [ ] F3 运营商掐 UDP / 随机硬对称（预期只能 relay，验证 fallback 正确）

---

## 失败处理

1. 定位失败属于 **代码缺陷** 还是 **测试用例问题**；
2. 缺陷 → 修复；用例问题 → 修正用例；
3. **任何未覆盖的失败路径，追加为新的 case（B 段或 F 段）**；
4. 重新全量跑一遍。
