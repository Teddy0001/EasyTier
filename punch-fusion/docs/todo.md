# 待办清单（TODO）

> 执行计划见 `docs/execution-plan.md`；每项完成的验收门见 `test/CHECKLIST.md`。

## 代码移植（进行中）

- [x] **T1** 量级旋钮：`punch_intensity` 三档预设（默认 balanced=现值）—— `8dd2d945`
- [x] **T2** HardSym↔HardSym：决策矩阵 `SymToSym` + 分发 + `sym_to_sym`（复用随机扫描，低 peer_id 发起）—— `005c2da9`
- [x] **T3** rendezvous 同步开火：`SendPunchPacketHardSym` 加 `start_delay_ms`（两端共享 lead）—— `f163c723`
- [x] **T4** 判型三维：`NatCapabilities`（mapping/filtering/allocation），从现有 `NatType` 推导，不动 proto —— `f163c723`
- [x] **T6** 收尾：`docs/progress.md` + CHANGELOG 汇总 —— `e42c77c3`
- [x] **T7** 本机 Web 控制面板（手写简化版）—— 后被官方 UI 取代，文件已删除（见 T8）
      - [x] `easytier-core --punch-intensity`（+ `ET_PUNCH_INTENSITY`）
      - [x] ~~`punch-fusion/web/{panel.py,index.html,README.md,deploy.sh}`~~（已删除）
      - [x] 双端部署 + 全功能实测
- [x] **T8** 官方 UI 网页版（复用 `easytier-frontend-lib`）—— `b009b66c`
      - [x] Rust 桥 `easytier-web-lite`（HTTP → core rpc-portal）
      - [x] `punch-fusion/web-lite/`（单机版前端，挂官方 `RemoteManagement`）
      - [x] 实测：官方「编辑网络」表单渲染 + 创建/运行网络成功 + 零错误
      - [x] 双端部署（PC + 手机 PRoot）

## 每项固定验收门

- [x] T1/T2/T3/T4：`regression.sh`（A/B：静态+单测）通过
- [x] 交叉编译 aarch64-musl；x86_64（最终构建）
- [x] 最终 `net-regression.sh`：D1 硬门 5/5 ✅（D2 no-tun 环境性 WARN）
- [x] `test/results.md` 记录

## 待环境（用户后续提供）

- [ ] **对称网络真机实测（双对称）**：hard↔hard / easy↔easy 成功率、耗时、发包量
- [ ] IPv6 直连实测
- [ ] 随机硬对称 + 运营商掐 UDP 的 fallback 验证

## 明确不动（避免回归）

TCP 打洞、IPv6、UPnP/NAT-PMP、`peers/`、`gateway/`、native、proto `NatType`。
