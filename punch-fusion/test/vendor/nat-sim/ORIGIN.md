# nat-sim 来源说明（vendor）

## 来源

| 项 | 值 |
|---|---|
| 上游仓库 | https://github.com/yhan-sun/p2wlan |
| 上游路径 | `scripts/nat-sim/` |
| 上游 commit | `e7346ca8` |
| 上游许可 | MIT License, Copyright (c) 2026 P2WLAN contributors |
| 引入日期 | 2026-12-05 |
| 引入原因 | 用 P2WLAN 官方的确定性双 NAT 模拟器，为 EasyTier 的打洞能力提供可回归的离线验证 |

## 文件清单

| 文件 | 上游原样 | 我们的改动 |
|---|---|---|
| `nat_sim.py` | `.orig` 保留 | **3 个补丁**，见 `PATCHES.md` |
| `udp_egress.py` | `.orig` 保留 | 无改动 |
| `udp_egress_shim.c` | `.orig` 保留 | 无改动 |
| `network_conditions.py` | `.orig` 保留 | 无改动 |
| `background_traffic.py` | `.orig` 保留 | 无改动 |
| `monotonic_clock.py` | `.orig` 保留 | 无改动 |

`.orig` 文件保留上游原样，便于将来同步上游时做三方对比。
补丁位置在源码中用 `# === PATCH n: ... ===` 标注。

## 为什么 vendor 而不是引用

- CI runner 上没有 p2wlan 仓库；
- 这套模拟器是**测试基建**，需要版本锁定以避免上游变动导致我们的门禁漂移；
- 体积极小（源码约 96KB，无第三方 Python 依赖）。

## 如何同步上游

```bash
SRC=/path/to/p2wlan/scripts/nat-sim
for f in nat_sim.py udp_egress.py udp_egress_shim.c \
         network_conditions.py background_traffic.py monotonic_clock.py; do
  diff -u "$f.orig" "$SRC/$f" > /tmp/$f.upstream.diff || true
done
# 若有上游更新：先更新 .orig，再按 PATCHES.md 重新应用我们的补丁
```
