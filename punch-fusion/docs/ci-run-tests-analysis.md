# CI `Run tests` 失败定位（结论：并发 flaky，非代码回归）

> 日期：2026-12-05，代码 HEAD `35ebddaa`
> 方法：在本机用与 CI **完全相同的命令**复现

## 1. 复现命令（与 `.github/workflows/test.yml` 一致）

```bash
# 依赖（缺任何一个都会大量失败）
sudo apt-get install -y bridge-utils miniupnpd miniupnpd-iptables
sudo DEBIAN_FRONTEND=noninteractive apt-get install -y miniupnpd   # debconf 会卡
sudo systemctl disable --now miniupnpd
sudo modprobe br_netfilter tun
sudo sysctl -w net.bridge.bridge-nf-call-iptables=0
sudo sysctl -w net.ipv6.conf.lo.disable_ipv6=0
sudo ip addr add 2001:db8::2/64 dev lo

# 与 CI 相同的 nextest 调用
sudo -E env "PATH=$PATH" EASYTIER_LINUX_BPF_INTEGRATION=required \
  cargo nextest run -p easytier -p easytier-core --features full \
  --profile ci --no-fail-fast
```

## 2. 结果

```
Summary [ 358.781s] 2264 tests run: 2260 passed, 4 failed, 5 skipped
```

4 个失败：

| 用例 | 单跑结果 | 判定 |
|---|---|---|
| `common::dns::tests::test_socket_addrs` | ❌ 稳定失败 | **环境**：测试硬断言 `github-ci-test.easytier.cn` 有 **2 条 A 记录**；本机 DNS 只返回 1 条 |
| `tests::three_node::port_forward_with_inbound_default_drop_acl_test::case_2` | ✅ **PASS** | **并发 flaky** |
| `tests::three_node::dhcpv6_three_node_connectivity::case_1_ipv6_only` | ✅ **PASS** | **并发 flaky** |
| `tests::three_node::dhcpv6_three_node_connectivity::case_3_static_ipv4` | ✅ **PASS** | **并发 flaky** |

单独跑这 6 个（含 case_1/2/3 全部）：

```
Summary [  10.448s] 6 tests run: 6 passed, 923 skipped
```

## 3. 为什么判定是 flaky 而不是回归

1. **改动在 x86_64 上是逐字节 no-op**
   `5f3f57f3`(CI ✅) → `8c0d52a1`(CI ❌) 的唯一差异是
   `std::sync::atomic::AtomicU64` → `atomic_shim::AtomicU64`；
   而 `atomic-shim 0.2.0` 的源码在非 mips/powerpc 平台就是
   `pub use std::sync::atomic::{AtomicI64, AtomicU64};` —— 同一个类型，零差异。

2. **每次 CI 抽到的失败用例不同**
   run 6 / run 7 / run 9 都是 `Run tests` 失败，但本机复现的 4 个失败里
   有 3 个单跑必过 → 典型的并发时序竞争。

3. **`nextest.toml` 本身就承认这类问题**
   ```toml
   # These assertions require a reply within 100 ms, on the first ping, or a
   # minimum measured throughput. Competing tests can delay packet processing.
   [[profile.default.overrides]]
   filter = 'test(tests::three_node::p2p_only_test) | ... '
   threads-required = 'num-test-threads'
   ```
   已有若干用例被单独串行化来避免互相干扰，说明并发敏感是**项目已知问题**。

4. **打洞相关用例全部通过**
   - `tests::three_node::p2p_only_test`（8 个组合）全 PASS
   - `tests::upnp_test::instances_build_direct_connection_via_upnp_udp_hole_punch` PASS
   - `easytier-core` 的 `connectivity::hole_punch` 208 个单测全 PASS

## 4. 建议

CI 的 `Run tests` 红并不代表本分支有回归。若要让它稳定变绿，可选：

- **A（推荐，不改代码）**：在 fork 上只重跑失败的 job，多试几次通常能过；
- **B（改仓库配置）**：给这几个并发敏感用例加 `threads-required = 'num-test-threads'`
  或降 `--test-threads`（但这是上游仓库的配置，属于改动测试基建）；
- **C**：接受 `Run tests` 偶发红，以 `Run linters & check` + 打洞专项测试为准。

> 注意：`Run linters & check`（fmt + clippy `-D warnings`）在 run 6/7/9 **全部通过**，
> 这是代码质量的硬门槛，说明代码本身是干净的。
