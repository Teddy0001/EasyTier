# 待办清单（TODO）

> 执行计划见 `docs/execution-plan.md`；每项完成的验收门见 `test/CHECKLIST.md`。

## 代码移植（进行中）

- [x] **T1** 量级旋钮：常量组 + `punch_intensity` 预设（conservative/balanced/aggressive，默认 balanced）—— `8dd2d945`
- [x] **T2** HardSym↔HardSym（默认开，失败回落 relay）—— 见下（决策矩阵 + 分发 + sym_to_sym）
      - [x] `common.rs` 枚举 `SymToSym` + 决策矩阵（easy↔hard、hard↔hard 由 `None` → `SymToSym`）
      - [x] `connector.rs` 分发臂 + `sym_to_sym`（复用随机扫描，低 peer_id 发起）
      - [ ] ~~新协调 RPC~~（复用现有 listener/扫描机制，无需新 RPC）
      - [ ] `udp/hard_hard.rs` 独立状态机（暂缓，先用复用方案验证）
- [ ] **T3** rendezvous 同步开火（复用 peer RPC RTT）
- [ ] **T4** 判型三维：`NatCapabilities` + 移植 `detection`/`traversal`（不动 proto `NatType`）
- [ ] **T6** 收尾：`docs/progress.md` + CHANGELOG 汇总

## 每项固定验收门

- [ ] `bash punch-fusion/test/regression.sh`（A 静态 / B 单测 / C 构建）
- [ ] 交叉编译 aarch64-musl → 部署手机；x86_64 → PC
- [ ] `bash punch-fusion/test/net-regression.sh 5`（D1 打洞 / D2 数据通路）
- [ ] `test/results.md` 记录 + 独立 commit

## 待环境（用户后续提供）

- [ ] **对称网络真机实测（双对称）**：hard↔hard / easy↔easy 成功率、耗时、发包量
- [ ] IPv6 直连实测
- [ ] 随机硬对称 + 运营商掐 UDP 的 fallback 验证

## 明确不动（避免回归）

TCP 打洞、IPv6、UPnP/NAT-PMP、`peers/`、`gateway/`、native、proto `NatType`。
