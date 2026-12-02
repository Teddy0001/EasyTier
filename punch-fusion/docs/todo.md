# 待办清单（TODO）

> 执行计划见 `docs/execution-plan.md`；每项完成的验收门见 `test/CHECKLIST.md`。

## 代码移植（进行中）

- [ ] **T1** 量级旋钮：常量组 + `punch_intensity` 预设（conservative/balanced/aggressive，默认 balanced）
- [ ] **T2** HardSym↔HardSym（默认开，失败回落 relay）
      - [ ] `common.rs` 枚举 + 决策矩阵（两个对称 `None` → 新方法）
      - [ ] `connector.rs:445` 分发臂
      - [ ] `runtime.rs` / `rpc.rs` / `server.rs` 新增协调 RPC（两端 impl）
      - [ ] 新增 `udp/hard_hard.rs`（有界生日 256 + 端口洗牌）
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
