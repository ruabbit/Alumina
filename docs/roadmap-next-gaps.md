# Alumina 下一阶段未收尾目标与缺陷清单

2027-01-01 · 基线版本：`main@80e9ae5236bccc6a7fa9f4a10c548d56539a5d84`（已安装签名包 `candidate274`）。

本清单承接已结项的[四阶段性能/开发/MCP 路线图](roadmap-perf-dev-mcp.md)与[设备管理与硬件模拟改进清单（第 01–10 项）](roadmap-device-emulation.md)，完整保留上述两份历史文档及既有结论不做改写，仅用于梳理下一阶段尚未收尾的缺陷、证据缺口、可选增强项与客观不可验证边界。

---

## 一、全局纪律与验收门控

1. **逐项单线推进与独立审计**：Wave 1 内各项严格按既定顺序逐项实现、提交脱敏证据并由独立审计复核通过（PASS）后，方可进入下一项；未通过不得跳过或提前开工下一项。
2. **后台隔离无头红线**：Wave 1 的 `M1` / `M2` / `M3` 仅允许后台隔离副本与无头/离屏验证；严禁拉起可见桌面窗口、抢占焦点、操作用户鼠标键盘、重测触摸板、触碰真实用户数据卷或真实 Donor 记录、修改真实宿主网络配置。
3. **空间与保留红线（`AGENTS.md`）**：全项目测试产物以 **60 GB** 为日常目标、**120 GB** 为硬上限，整机空闲低于 **100 GB** 暂停非必要批量测试与大型构建。`00` 受控清理仅允许回收可重建临时缓存与已淘汰候选包，严格保护全部已通过验收证据、`candidate273`、`candidate274`、当前已安装包、唯一只读官方镜像/IPSW、用户卷、Donor 记录与源码。
4. **暂缓与显式放行项**：
   - `M4`（可见窗口 60 FPS 终验）暂缓至 Wave 1 结项后，单独向用户/审计请求放行；
   - `O3` 中的公网蜂窝数据实测与宿主 `HostMac`（CoreWLAN）模式暂缓，公网访问与宿主系统权限不可默认使用。
5. **脱敏要求**：所有对外文档、路线图与验收报告均不得包含真实设备序列号、UDID、IMEI、ICCID、真实手机号或真实 Donor 凭证。

---

## 二、分批推进顺序（Wave 1 – Wave 4）

| 批次 | 编号 | 事项 | 分类 | 状态 / 门控 | 验证方式与边界 |
|---|---|---|---|---|---|
| **Wave 1** | `00` | 受控清理（将测试产物压回 `<= 60 GB` 日常目标） | 纪律前置 | **已完成（独立审计 PASS）** | `work/` `65G -> 50G`、`target` `12G -> 6.0G`，合计 `56G`；孤儿进程 PID 32634 干净退出 |
| **Wave 1** | `M1` | 动态关闭蜂窝数据时主动刷新状态栏旧 `3G` 图标 | A · 必须修复 | **已完成（独立审计 PASS，`candidate275`）** | 全后台隔离无头，同实例零重启 7 态实测通过 |
| **Wave 1** | `M2` | `SCNetworkReachabilityFlags` 的 `IsWWAN (0x40000)` 定位与修复 | A · 必须修复 | **已完成（独立审计 PASS，`candidate276`）** | 全后台隔离无头，`iPhone4,1` 6.1.3 同实例 5 态实测通过 |
| **Wave 1** | `M3` | iOS 5 实时 GPS 回放 + 开启 Baseband 的蜂窝定位补证 | A · 必须修复 | **已完成（独立审计 PASS，`candidate277`）** | 全后台隔离无头，iOS 5.1.1 GPS 8/8 + iOS 6.1.3 Baseband `cl_type=6`/`4` 8/8 全过 |
| **Wave 2** | `M4` | 60 FPS 可见窗口目标实测与交互长尾收尾 | A · 必须修复 | **进行中（基线 + Opt-1–Opt-5 验收通过，`candidate286` 已安装；60 FPS 与 Safari/Spotlight 长尾仍未完成）** | Opt-1 消除 144 Hz 空转、Opt-2 消除每片无线/定位锁、Opt-3 保留非代码映射变更 JIT 快查表、Opt-4 稀疏 Mach 队列与无状态有界端口集探测、Opt-5 4 路组相联 JIT 快查表与分发组合优化；60 FPS 待续 |
| **Wave 3** | `O1` | 原版 `Messages.app` 原生 MO SMS 协议链路打通 | B · 可选增强 | 待逐项立项 | 全后台隔离无头（不绕过系统 entitlement 校验） |
| **Wave 3** | `O2` | 其他机型（`Mav5` → `ICE3` → `Phoenix`）多开语音短信矩阵 | B · 可选增强 | 待逐项立项 | 全后台隔离无头，按协议族分步推进 |
| **Wave 3** | `O3` | 外部 DNS 抓包证据、公网蜂窝数据与 `HostMac` CoreWLAN | B · 可选增强 | **公网/宿主权限暂缓** | 本地可控 DNS 可无头测；公网蜂窝与 `HostMac` 须单独放行 |
| **Wave 4** | `O4` | `iPhone 3GS` 与 `iPhone 3G` 适配（强制拆项） | B · 可选增强 | 待独立立项 | 先评估 `iPhone 3GS (ARMv7)`；`iPhone 3G (ARMv6 + MBX)` 单独预研 |
| **Wave 4** | `O5` | 宿主 / Guest 真实音频硬件接入 | B · 可选增强 | 待独立专题立项 | 保留默认合成 PCM，显式开关才接宿主硬件 |

---

## 三、A 类 · 必须修复与核心待收尾项

### `00` · 受控磁盘清理（Wave 1 前置）
- **现状**：只读盘点 `work/` `65 GB` + `rust-runtime/target` `12 GB` = **`77 GB`**（未超 120 GB 硬上限，略超 60 GB 日常目标；主机空闲 `308 GiB`）。
- **目标**：先产出精确删除清单与前后占用估算并经审计批准后再执行，确保压回 `<= 60 GB`，不误删任何已通过验收证据、回退包、官方唯一镜像、用户卷或 Donor 数据。
- **验证要求**：清理前后 `du -sh` 对比、进程核查、保留项完整性抽检。
- [x] **验收**：2027-01-01 独立审计 PASS。31 项前置复核与删后核验全部通过，孤儿进程 `PID 32634` `0.3s` `SIGTERM` 退出；`work/` `65G -> 50G`、`rust-runtime/target` `12G -> 6.0G`（合计 `56G <= 60 GB`），`~/Applications/Alumina.app`（`candidate274`）签名与双哈希不变，全部保留项 31/31 完好。证据见 `work/perf-opt/reclaim-plan-wave1-00.md`、`work/perf-opt/reclaim-exec-wave1-00.log`。

### `M1` · 动态关闭蜂窝数据时状态栏旧 `3G` 未主动刷新
- **现状**：[control_socket.rs](../rust-runtime/src/control_socket.rs) 的 `cellular_set(enabled=false)` 在运行中立即关闭 `pdp_ip0` 并阻断蜂窝外发流量（`ENETUNREACH`），但未通过 [modem_usb.rs](../rust-runtime/src/modem_usb.rs) 向已注册 QMI NAS / WDS 客户端推送主动 indication，导致 Guest 状态栏仍残留旧 `3G` 图标。
- **证据缺口**：运行中不重启实例执行 `cellular_set(enabled=false -> true)` 的 QMI NAS / WDS 主动报文记录、`SpringBoard` 状态栏前后截图对比、以及 `locationd` 4/4 无基带复位证据。
- **验证边界**：全后台隔离无头验证；不得破坏第 09 项蜂窝断连重连及第 10 项“蜂窝数据关闭下语音/短信解耦可用”的既定行为。
- [x] **验收**：2027-01-01 独立审计 PASS（`candidate275`：`armv7-runtime` `35dc2cf3fc72d6ea69e73fb0be75d4ea8c03cdaab412d667b0c04d3c8c57c2a7` / `alumina-mcp` `62693d2ea9cba6cc6fe0aacb82546a8e63d8a11dedaead6123923d0f8244d38b`）。全量发布版单测 **463 passed / 0 failed / 5 ignored**；`iPhone4,1` 6.1.3 同实例零重启连续 7 态验证通过（状态栏 `3G` 实时消失/恢复、`CTRegistrationGetDataAttached` `1 ↔ 0`、`DataIndicator` `3G ↔ None`、HTTP `200 ↔ ENETUNREACH`、`voice_sms_ready=true` 保持解耦、6 次 QMI live refresh、`locationd` 4/4、`0` 基带复位、`exit=0`）。证据见 `work/perf-opt/wave1-m1/REPORT.md`、`SHA256SUMS`（15/15）、`cargo-test-m1.log`、`headless-e2e/results.json`、`headless-e2e/statusbar_compare.png`。保留边界：`iPhone5,1`/`5,2` MDM9615 H5 UART 同步逻辑已实现并通过单测，尚未单独跑 iPhone 5 实时切换截图。

### `M2` · `SCNetworkReachabilityFlags` 的 `IsWWAN (0x40000)` 标志位缺失
- **现状**：Wi-Fi 关闭且蜂窝开启时，[cellular_net.rs](../rust-runtime/src/cellular_net.rs) 在 `NET_RT_IFLIST` 中返回 `IFT_CELLULAR (0xff)`，[netconfig.c](../rust-runtime/guest-network/netconfig.c) 将 `pdp_ip0` 注册为 `Type=PPP / SubType=PPPSerial / Hardware=Modem`，但 iOS 6 Guest `SCNetworkReachabilityGetFlags` 返回 `0x3`（`Reachable | TransientConnection`，`is_wwan=0`）。依赖 `kSCNetworkReachabilityFlagsIsWWAN` 识别蜂窝网络的第三方 App 无法将其识别为 WWAN。
- **证据缺口**：使用 [netinfo_trace.rs](../rust-runtime/src/netinfo_trace.rs)（`ALUMINA_TRACE_NETD`）定位 `configd` `reach_get_flags` / `nwi_update` 对 `IsWWAN` 的确切判定依据；修复后提供 Wi-Fi OFF（置位 `0x40000`）与 Wi-Fi ON（清零 `0x40000`）的双向探针原始输出及 `MobileSafari` 回归。
- **验证边界**：全后台隔离无头验证，仅使用宿主机可控本地测试服务，不依赖外网。
- [x] **验收**：2027-01-01 独立审计 PASS（`candidate276`：`armv7-runtime` `c632bbf6a49ff6aab7cfb79c3d1a927c4a699e39468215cd314a5576391cd3a8` / `alumina-mcp` `aa5e8ec0164db3cdefe7f3e4f1dc184d531f37aab2004473a4dff0b087377594`）。经 `ALUMINA_TRACE_NETD=1` 与 iOS 6.1.3 `SystemConfiguration.framework`（`0x32f3f3a4`）反汇编定位：`SCNetworkReachability` 需在 `SCDynamicStore` 中检测到 `Setup:/Network/Service/<serviceID>/com.apple.CommCenter` 才置位 `0x40000 | 0x1`。已在 `netconfig.c` 改为 `com.apple.CommCenter` 并由 `maintain_link()` 持续保活，同步在 `macho.py`/`build.py` 预留 `tail_pad=256` 重编全部 26 份 `netconfig.macho`；全量发布版单测 **464 passed / 0 failed / 5 ignored**；`iPhone4,1` 6.1.3 同实例零重启 5 态实测全过（蜂窝 `0x40003` / Wi-Fi `0x2` / 离线 `0x0`、`MobileSafari` 零 Wi-Fi 字节渲染、`configd` 14 次 `reach_got_flags=0x40003`、`locationd` 4/4、0 基带复位、`exit=0`）。证据见 `work/perf-opt/wave1-m2/REPORT.md`、`SHA256SUMS`（13/13）、`cargo-test-m2.log`、`netd-trace-before.log`、`headless-e2e/results.json`、`headless-e2e/guest-m2-netd-trace.log` 及 `01..06.png`。保留边界：其余 25 份固件 `netconfig.macho` 已全量重编并通过静态键与 `patch_network_helper` 单测，未逐机启动实测。

### `M3` · iOS 5 实时 GPS 回放与开启 Baseband 时的蜂窝定位实机补证
- **现状**：第 07 项实测仅覆盖 iOS 6.1.3（`iPhone4,1` 基带关、`iPod5,1` Wi-Fi）；iOS 5.1.1（`9B206`）仅静态确认 `com.apple.locationd.simulation` MIG ID 区间（`854683..854703`）；蜂窝定位仅由 [location_sim.rs](../rust-runtime/src/location_sim.rs) 单测覆盖，未在开启 `--baseband-emulation` 的独立 Guest 中实测回调。
- **证据缺口**：
  1. `iPhone4,1` iOS 5.1.1（`9B206`）隔离无头实测 `locationd` 4/4 服务、MIG `RetCode=0` 与 `AluminaLocProbe` 固定点/GPX/信号丢失回调日志及截图；
  2. `iPhone4,1` iOS 6.1.3 开启 `--baseband-emulation` 下 `source=cellular` 触发真实蜂窝定位回调，且基带切为 `no_service` 时如实降级 `unavailable` 并停止回调的原始证据。
- **验证边界**：全后台隔离无头验证；若实测暴露 iOS 5 MIG 或基带耦合问题则按实测根因最小修复。
- [x] **验收**：2027-01-01 独立审计 PASS（`candidate277`：`armv7-runtime` `95dd703bf69fe986705337a22f949bd312bd3810aa6741ebddeafa31affd0745` / `alumina-mcp` `0e302372af680d554419b048be522e39bf9de381eba44ca22d36ac2335e6c892`）。实测并反汇编原版固件 `/usr/libexec/locationd`（`9B206` `0x1b0fea`、`10B329` `0x1fa740` `subs r0, #1; tbb [pc, r0]`）证实 `cl_location_type()` 存在真实 off-by-one 枚举错位（`cl_type=5` 为 iOS 6 遗留未订阅 `CLSkyhookLocationProvider` 导致丢点、`3` 为 `CLAccessoryLocationProvider`），已在 [location_config.rs](../rust-runtime/src/location_config.rs) 修正为 `Gps=1` / `Wifi=4`（`CLWifiLocationProvider`）/ `Cellular=6`（`CLUnifiedCellLocationProvider`），并在 [machine.rs](../rust-runtime/src/machine.rs) 改用 `sim_is_present()` 判定蜂窝驻网。全量发布版单测 **465 passed / 0 failed / 5 ignored**；后台隔离无头端到端 **16/16 PASS**：`iPhone4,1` iOS 5.1.1（`9B206`）真实 `locationd` 4/4、MIG `853/0`、权限弹窗、北京→东京固定点、GPX 4 航点、信号丢失（0 条）与恢复（7 条）、`0` 基带复位；`iPhone4,1` iOS 6.1.3 开启 `--baseband-emulation` 下 `locationd` 4/4、MIG `1028/0`、蜂窝 `cl_type=6` 真实回调（上海 6 条）、`no_service` 如实降级 `unavailable` 且 0 条回调、恢复 `registered`（深圳 8 条 `cl_type=6`）、Wi-Fi `cl_type=4` 回归（7 条）、`0` 基带复位、`exit=0`。证据见 `work/perf-opt/wave1-m3/REPORT.md`、`SHA256SUMS`（23/23，SHA-256 `cf742b93e74e5b2e1ed3aa0989524f63791bf9c79ccffe8cdeb8be1ddc8a802d`）、`cargo-test-m3.log`、`headless-e2e/results.json`、`ios5_loc_probe.log`、`ios6_loc_probe.log` 及 `01..07` / `10..15.png`。保留边界：`iPod5,1` 未另行启动实测（`cl_type=4` Wi-Fi 回归在 `iPhone4,1` 6.1.3 完成）；iOS 5.1.1 实测为默认无基带 GPS 回放（静态反汇编确认 `0x1b0fea` 跳转表一致）；蜂窝与 Wi-Fi 定位回调的 `speed=-1, course=-1` 为原版 iOS 6 Provider 真实行为。

### `M4` · 60 FPS 可见窗口目标实测与交互长尾收尾
- **现状**：P1（`candidate244`）仅证实单核吞吐与无头首用流畅度提升，60 FPS 目标仍未证实，且保留“返回桌面变慢、Safari 尾部波动”待解决；第 04 项仅做离屏 `egui` CPU 布局计时与无头 framebuffer 采样。
- **已完成阶段 1（基线剖析 + Opt-1 宿主按需重绘，独立审计与装后冒烟 PASS）**：
  - [x] **严格 `en_US` 可见窗口基线与根因剖析**（`candidate277` / `main@35e5d4f`）：在 `1920×1080 @ 144 Hz` 隔离 `iPod5,1` iOS 6.1.3 严格 `AppleLocale == "en_US"` 快照上分口径采集 `ui_frame`（精确 `changed_rows > 0`）、`window-frame` 提交、`guest-frame` 稀疏哈希及 10s 静止 vs 动画 CPU + 原生 `sample`，并完成符号级因果反查：
    1. **宿主 144 Hz 静止空转**：[ui.rs](../rust-runtime/src/ui.rs) `worker_alive()` 在 `Running` 态无条件调用 `ctx.request_repaint()`，导致 10s 静止（`seq_delta=0`）主线程 CPU 高达 `14.2%–18.0%`、总 CPU `25.6%–31.2%`（无头模式 4.7×–5.0×），`sample` 主线程 `99.8%` 停在 `Desktop::draw()`、`41.0%–44.5%` 阻塞在 `glBufferSubData -> flushContext`。
    2. **Guest 侧长尾根因**：`MobileSafari` 每次按 Home 均干净 `exited 0`（R2 实为热 JIT + 冷进程），地址栏 440 ms 首帧冻结主导热点为 `libobjc.A.dylib :: fixupMethodList`（`0x38e4ba00`, 95 采样，`30.8M` 条 ARMv7 指令 @ ~83 MIPS）；Spotlight 首用热点为 `libicucore.A.dylib :: icu::UnicodeSet::add`（66 采样）+ `23,475` Sleigh lift miss + 触摸瞬间 `assetsd` 抢占 `269.2 ms`（已纠偏 `calaccessd`/`mediaserverd` 属动画结束后静止运行、`webbookmarksd` 系 Safari 依赖服务不可盲目节流）。
    - 基线证据：`work/perf-opt/wave2-m4/REPORT.md`、`SHA256SUMS`（54/54）。
  - [x] **Opt-1 单变量优化与装后验收**（`candidate278`，已安装至 `~/Applications/Alumina.app`，保留 `candidate277` 回退）：
    - 仅修改 [ui.rs](../rust-runtime/src/ui.rs) 新增 `SessionController::needs_continuous_repaint(now)`，正常 `Running` 态改为事件驱动按需重绘（由 `display::present()`、`Event`、`machine.rs` 500ms HUD、`io_service`、`AliveGuard` 与窗口输入唤醒），保留 `Stopping`、`relaunch_guard` 及非 `Running` 态 `worker_alive` 追踪语义并补齐全状态单测。
    - Release 全量单测：`cargo test --release -- --test-threads=1` **466 passed / 0 failed / 5 ignored**；`candidate278` `codesign --verify --strict --deep` PASS（`armv7-runtime` `c819b6d96dd3ed38c024f73c97f12fcd30cb5e1973dc0aac1b78d773aa8862f9`、`alumina-mcp` `524bc5817168992671e8302676da2a5996f1d750c597bf69feb2e950a79eec80`）。
    - 同卷严格 `en_US` 可见窗口 A/B（`A_clean`/`B_clean`/`A_full`/`B_full_rep1`/`B_full_rep2` + `B_liveness`）：10s 静止主线程 CPU `14.2%–14.4% → 0.5%–0.6%`（**-95.8% ~ -96.5%**），总 CPU `25.6%–26.1% → 5.8%–7.7%`（**-69.9% ~ -77.8%**），动画期 R1 主线程 `15.8% → 5.7%–6.3%`；`sample` 静止主线程 `nextEventMatchingMask` 休眠 `0.1% → 97.6%`、`glBufferSubData` `41.0% → 1.1%`；全部 10/10 场景宿主呈现延迟 `present→ui` p50 由 `4.5–8.3 ms` 降至 **`0.56–4.41 ms`**；20 场景段 `window_frame_commit == ui_frame` 100% 匹配，`B_liveness` 4 段真实 macOS 窗口截屏像素变化 `23.57% / 27.24% / 27.44%`（`no_freeze_verified=true`）。
    - 本机装后隔离冒烟 **5/5 PASS**：签名与双哈希一致、`candidate277` 回退完整、`alumina-mcp` 29 工具初始化、已安装包亮屏静止主线程 `0.7%` / `97.2%` `sample` 休眠 / 点击跳转 `Country or Region`（`seq 364→390`）/ 干净退出、`iPhone4,1` iOS 6.1.3 M1–M3（11/11）与 iOS 5.1.1 M3（5/5）全通过。
    - 证据：`work/perf-opt/wave2-m4/opt1/REPORT.md`、`SHA256SUMS`（44/44）、`post-install-smoke/results.json`、`post-install-smoke/SHA256SUMS`（11/11）。
  - [x] **Opt-2 单变量优化与综合验收**（`candidate279`，已安装至 `~/Applications/Alumina.app`，保留 `candidate278` 回退）：
    - 9 轮独立可见样本按 `[t_in, t_ui]` 切分证实首用 Spotlight 波动主要来自前台 `SpringBoard` 首启相位，放弃后台进程名单限流假设；改在 [location_sim.rs](../rust-runtime/src/location_sim.rs) 增加 O(1) `needs_sync()` 并在 [machine.rs](../rust-runtime/src/machine.rs) 新增 `RadioLocationPollGate`，用原子代号变更零延迟唤醒 + `50 ms` 稳态周期刷新替代每片 32k 指令无条件锁 `wireless`/`modem_usb`/`location_sim` 与堆克隆。
    - 单线程 release 单测：`cargo test --release -- --test-threads=1` **467 passed / 0 failed / 5 ignored**；`candidate279` `codesign --verify --strict --deep` PASS（`armv7-runtime` `d017227918bafa7cb268583e8d2e39029fdbbe014e39af6724e6e0433a38e677`、`alumina-mcp` `11b01d5e75bbb03134fee6996cc0748d0b3f913fbdb02df689be3bbec0927539`）。
    - **证据类别 1（同字节哈希 `candidate279` 严格 `en_US` 交错可见窗口 A/B，`A1 → B1 → A2 → B2`）**：两对交错一致同向改善——启动 `loop_ms` `-24.6%`（`562.6 → 424.0 ms`）、R1 `loop_ms` `-11.9%`、R2 温态 `loop_ms` `-14.8%`（`602.6 → 513.3 ms`）、全交互后 `loop_ms` `-13.5%`（`-334.1 ms` / `-1.03 pp` 活跃墙钟）、R2 活跃 MIPS `+2.0%`（`63.30 → 64.59`）、R1 总 CPU `-3.8%`；Opt-1 10s 静止收益完整保留（可见主线程 `0.6% / 0.8%`，总 CPU `0.91s → 0.84s`），40/40 场景段 `window_frame_commit == ui_frame` 100% 匹配；`candidate279` 隔离无头 `iPhone4,1` iOS 6.1.3 M1–M3 **11/11 PASS**、iOS 5.1.1 M3 **5/5 PASS**。
    - **证据类别 2（本机安装至 `~/Applications/Alumina.app` 后隔离冒烟）**：验签与双哈希一致、`candidate278` 回退完整、`alumina-mcp` 29 工具初始化 PASS、`iPhone4,1` iOS 6.1.3 M1–M3 **11/11 PASS**、iOS 5.1.1 M3 **5/5 PASS**、`iPod5,1` iOS 6.1.3 启动到亮屏语言页→10s 静止 `seq_delta=0`→点击跳转 `Country or Region`（`seq 371→398`）→干净退出 `rc=0` PASS；注：因冒烟期间桌面在用（`mouse_idle=0.53s`）自动切至 `headless_fallback`，GUI 专属检查未在安装路径执行（原始 `results.json` 保留 `all_passed=false`，因脚本将 GUI `<3%` 阈值误用于无头 VM 主线程），由同哈希 `B1/B2` 可见窗口证据覆盖静止按需重绘验收。
    - 证据：`work/perf-opt/wave2-m4/opt2/REPORT.md`、`SHA256SUMS`（34/34）、`post-install-smoke/results.json`、`post-install-smoke/SHA256SUMS`（9/9）。
  - [x] **Opt-3 单变量优化与 QMI BSP `0xE2/0xB003` `TLV 0x13` 根因修复**（`candidate281` 已安装至 `~/Applications/Alumina.app`，保留 `candidate279` 回退）：
    - **Opt-3 JIT 改动**（[icicle-vm/src/lib.rs](../rust-runtime/vendor/icicle-vm/src/lib.rs)、[kernel.rs](../rust-runtime/src/kernel.rs)、[machine.rs](../rust-runtime/src/machine.rs)）：`Vm::run()` 遇非已执行代码页映射变更时清除 `mapping_changed` 而不再清空 JIT 65,536 项快查表（已执行页变更仍由 `changed_code_ranges` → `invalidate_changed_code()` 失效，`Vm::restore()` 与 `shared_region_map_and_slide_np` 的 `restore_virtual_mapping` 显式清表），保持 `NativeImage::identity` 与预编译缓存完全兼容并新增正确性单测。
    - **Opt-3 严格 `en_US` 交错可见窗口 A/B（性能数字来自同 JIT/VM 代码的 `candidate280`）**：`A1 → B1 → A2 → B2` 两对交错一致改善——`post_boot_all` 纯 `vm_ms` `-13.7%`、`vm_mips` `+13.7%`、`active_ms` `-7.2%`；`round1` `vm_ms` `-16.3%`、`vm_mips` `+14.0%`；`round2`（温态）`vm_ms` `-12.2%`、`vm_mips` `+16.0%`（`103.0 → 119.5`）、`active_mips` `+8.5%`；`r1_safari_urlbar` `in->ui` `-5.4%`、`r2_return_home_warm` `ui_fps` `+8.5%`；硬件 `sample` 中 `lookup_fast` miss 占比由 `145/795 (18.2%)` 降至 `55/706 (7.8%)`（采样占比相对降约 `57.3%`，原始采样数降 `62.1%`）；`40/40` 场景段 `window_frame_commit == ui_frame_exact`，10s 静止主线程 `0.5% / 0.6%` 完整保留 Opt-1 收益。
    - **QMI BSP `0xE2/0xB003` 首启竞态根因修复**（[modem_usb.rs](../rust-runtime/src/modem_usb.rs)）：`candidate280` 装后冒烟发现 `iPhone4,1` iOS 6.1.3 首启偶发 `mcc=65535`/`sim_mcc=(null)`/`DataIndicatorNone`（已回退并完整保留 `opt3/post-install-smoke` 原件）。隔离对照证实未含 Opt-3 的 `candidate279` 也能复现同款失败（`1/8`，`c279_baseline_repro/c279_8runs_summary.json`）；反汇编 `10B329 CommCenter`（`sub_2A030C` → `0x2A4440` → `sub_2A5594`）与活体断点证实 `TLV 0x13`（8 字节高半字节优先 BCD）才写入 `ActivationInfo["InternationalMobileSubscriberIdentity"]`，原实现漏发 `TLV 0x13` 导致 `sim_before_nas` 顺序下 `updateHomePlmnFromCarrierBundle` 将 `HomeMCC/MNC` 覆盖为 `0xFFFF`。新增 `Sim::imsi_bsp_bcd()` 补发 `TLV 0x13` 与先败后过回归测试（`regression-before-fix.log` FAIL → `regression-after-fix.log` PASS），单线程 release 单测 **469 passed / 0 failed / 5 ignored**；`candidate281` 安装前复验 10/10 无追踪冷启全过、6/6 追踪冷启覆盖 `nas_before_sim`（1 次）与 `sim_before_nas`（5 次）全过（保留 `c281-reverify/results.json` 原 `all_passed=false` 及 `both_orders_audit.json` 解释）。
    - **本机安装至 `~/Applications/Alumina.app`（`candidate281`）后隔离冒烟 6/6 PASS**：严格验签与双哈希一致（`armv7-runtime` `604ded0c9809d5b485d3c01cfa4a5f67b4e9935f1f5c9bbdc2a6b1fb98025e7a`、`alumina-mcp` `022b58958c2c997c8a35430c95894086d2c35a9bca7dea9a9c60f929b917baa2`）、`candidate279` 回退完整、`alumina-mcp` 29 工具初始化 PASS、已安装路径空闲可见窗口实测（`mode=visible_window`、`main_cpu=1.3%`、`sample_sleep=98.2%`、点击跳转 `Country or Region`、干净退出 `rc=0`，无未执行项）、5/5 连续无追踪冷启 PASS（均 `460/01`、`3G`、`locationd 4/4`、`0` reset）、iOS 6.1.3 M1–M3 **11/11 PASS**、iOS 5.1.1（`9B206`）M3 **5/5 PASS**。
    - **保留边界**：① `candidate279` 也能复现首启 `65535`，但未排除时序影响；② `TLV 0x11` 仍沿用历史低半字节优先 IMSI 字节（`&sim.imsi[1..9]`）以维持 `0x202D06` 门控兼容，其 `IMEI` 语义待单独核对；③ Opt-3 交错 A/B 性能对比数字来自 `candidate280`（`candidate281` 未改 JIT/VM 代码）。
    - 证据：`work/perf-opt/wave2-m4/opt3/REPORT.md`、`SHA256SUMS`（34/34）、`post-install-smoke/SHA256SUMS`（10/10，历史失败原件）、`c281-reverify/SHA256SUMS`（36/36）、`c281-post-install-smoke/SHA256SUMS`（15/15）。
  - [x] **Opt-4 单变量优化（稀疏 Mach 队列 + 无状态有界范围探测）与装后验收**（`candidate283` 已安装至 `~/Applications/Alumina.app`，保留 `candidate281` 回退，`candidate282` 仅作历史对照）：
    - **量化归因与迭代**：Opt-3 非重叠拆解中 `switch_ms` 为全交互 #2 热点（`post_boot_all` `11.0%`，`round2` `8.3%`），硬件 `sample` 证实 `Ports::readable()` 占 `switch_thread` ~65%。首版 `candidate282` 因固定 `queues.len() <= 32` 反查导致启动期回退 `+12.2%`（计数证实启动期 96.6% 调用为 `M <= Q`，均值 `M=3.04` vs `Q=16.79`）；改在 [mach.rs](../rust-runtime/src/mach.rs) 采用零额外状态方案：保持 `Ports::queues` 稀疏非空（正常取件与 `TOO_LARGE` 丢弃均清零键、`devices.refresh` 先检后插），`Ports::readable()` 收缩至 `[min_q, max_q]` 移除冗余 `self.kind` 查找，`min_q == max_q` 直接 `contains_key`，一般情况在 `members.range((port, min_q)..=(port, max_q))` 内做上限 `queues.len()` 的有界探测，超预算时经 `iter.next()` 切至 `queues.range(next_member..=max_q)`，并补全 7 场景参考 oracle 等价性单测。
    - Release 单线程全量单测：**470 passed / 0 failed / 5 ignored**；`candidate283` 严格验签 PASS（`armv7-runtime` `2767c7b6bac77836897a9c0ff521c08e7c7c6f6ed6359f280519b87a15a13065`、`alumina-mcp` `bad56a3edf5e17d52372da3863b4b40a480fd624ecf2a1164612ddcc5c8bf729`），JIT 缓存 100% 兼容（`569,904 groups / 331,498 native`）。
    - **严格 `en_US` 交错可见窗口 A/B（`281` vs `283`，`A1 → B1 → A2 → B2`）+ 6 轮反序启动专项复测（`B1 → A1 → B2 → A2 → B3 → A3`）**：
      - 6 轮反序启动专项证实无启动回退：`seq 13` 严格锁定在 `guest_sum = 14,000 ms`，墙钟波动由 `lockdownd` 随机 RSA 密钥生成（356M–1550M 指令，`r=-0.996`）主导；`283` 较 `281` 在 `seq 1` 均值 `-276.5 ms`、`0–20s` `switch_ms` `-6.2%`、`seq 22` `switch_ms` `-7.4%`、`active_ms` `-287 ms`，解锁首响应 `in->swap` `66.6 → 30.3 ms`（3/3 对均更快）；
      - 全交互 `post_boot_all` `switch_ms` **-19.4%**（`2,906.0 → 2,343.0 ms`）、`active_ms` **-3.3%**；温态 `round2` `switch_ms` **-23.8%**（5/5 温态场景均降 `-15.1% ~ -28.0%`）、`active_ms` **-1.9%**（两对均降）、`active_mips` **+1.6%**；10s 静止总 CPU **-10.3%**；硬件 `sample` 中 `slice()` 内 `switch_thread` 采样由 `127/652 (19.5%)` 降至 `85/667 (12.7%)`（原始采样 `-33.1%`、占比相对降 `-34.6%`）；`40/40` 帧提交匹配。
    - **本机安装至 `~/Applications/Alumina.app`（`candidate283`）后隔离冒烟 6/6 PASS**：验签与双哈希一致、`candidate281` 回退完整、`alumina-mcp` 29 工具 PASS、可见窗口实测（`mode=visible_window`、`idle_seq=0`、`main_cpu=1.2%`、`tot=10.4%`、`sample_sleep=97.1%`、点击跳转 `Country or Region`、干净退出 `rc=0`，无未执行项）、5/5 无追踪冷启 PASS（`460/01`、`3G`、`locationd 4/4`、`0` reset）、iOS 6.1.3 M1–M3 **11/11 PASS**、iOS 5.1.1（`9B206`）**5/5 PASS**。
    - 证据：`work/perf-opt/wave2-m4/opt4/REPORT.md`（`candidate282` 对照）、`work/perf-opt/wave2-m4/opt4-c283/REPORT.md`、`SHA256SUMS`（36/36）、`boot-ab/SHA256SUMS`（29/29）、`post-install-smoke/SHA256SUMS`（15/15）。
  - [x] **Opt-5 VM 快查表与分发组合优化（`candidate286` 已安装至 `~/Applications/Alumina.app`，保留 `candidate283` 回退；`candidate284`/`285` 仅作历史对照且未合入）**：
    - **改动定性与范围（组合优化，非单变量归因）**：仅修改 [icicle-jit/src/lib.rs](../rust-runtime/vendor/icicle-jit/src/lib.rs)、[icicle-vm/src/lib.rs](../rust-runtime/vendor/icicle-vm/src/lib.rs) 与 [machine.rs](../rust-runtime/src/machine.rs) 三处源码，不改 `build.rs` / `ARMV7_COMPILER_BUILD` 以保持既有 `NAT2` 预编译缓存 100% 兼容：将 JIT 64K 1 路直映快查表改为同体积（2.0 MiB）128B 缓存行对齐的 4 路组相联 `FastSet`（`16,384 × 4`，合并 `gen_mode` 标签与 Way 1..3 命中晋升 Way 0）、合并 `entry_points`/`compiled_base`/`compiled_tier` 为单一 `EntryTable`、在 `run_block_jit` 外提 `isa_mode_offset` 并寄存器累加 `local_hits`、在 `get_or_compile_jit_block`（限 `breakpoints.is_empty()`）增加单一 `EntryTable` 的 `reload_fast_lookup` 热重填路径；新增 2 项 ARM/Thumb 端到端 4 路碰撞/升级/失效单测。
    - **装前语义复核 PASS**：确认 `native_accel::install` / `register_native_override` 全局仅唯一生产注册点（[kernel.rs](../rust-runtime/src/kernel.rs#L2361-L2364) `shared_region_map_np`，在 `dyld_shared_cache` 任何代码执行前一次性注册且无运行时动态更新/注销路径）；快查表逐出重填沿用 `EntryTable` 原 `(entry, base, tier)`，`invalidate`/`clear` 同步清表；断点路径受 `self.code.breakpoints.is_empty()` 与 `add_breakpoint` 内 `self.jit.invalidate(id)` 双重保护。
    - **构建、单测与严格 `en_US` 交错可见窗口 A/B（`283` vs `286`，无追踪 2v2 + 追踪 2v2）**：
      - Release 单线程全量单测：**472 passed / 0 failed / 5 ignored**；`candidate286` 严格验签 PASS（`armv7-runtime` `99f89f8a5ae9d90e13969bf124ae7a5a39b1ce129c2974660c03d63c1f4fe702`、`alumina-mcp` `91285a5f11c6548fde627766f30fb72ed37e4740711261ddaf7b7356b842a67c`）；
      - 无追踪 2v2：`R1 seq_delta` `+6.07%`（`346 → 367`）、`R2` 温态 CPU `-1.46%`（`11.30 → 11.13s`）、10s 静止总 CPU `-8.72%`（`0.98 → 0.89s`）、末期 RSS `-80 MB`（`-1.29%`）；硬件 `sample` 无追踪 `lookup_fast` miss 由 `52/677 (7.68%)` 降至 `6/621 (0.97%)`（`-88.5%` 采样）；
      - 追踪 2v2（两对交错同向改善）：`boot vm_mips` `+11.83%`、`post_boot vm_ms` `-7.41%` / `vm_mips` `+8.63%`、`R1 vm_ms` `-10.40%` / `vm_mips` `+10.03%`、`R2 vm_ms` `-7.25%` / `vm_mips` `+7.70%` / `active_ms` `-4.66%` / `R2 CPU` `-1.98%`；10/10 场景 `vm_mips` 全升；`r2_safari_urlbar_warm` 首个 `>500` 行变化延迟 `-12.2%`（`519.9 → 456.2 ms`）；`40/40` 帧提交一致；
      - **负面 / 未达标项如实披露**：无追踪 R1 总 CPU `+3.69%`（同期 `seq_delta +6.07%` 吞吐增加）、追踪 R2 stall 总墙钟 `+4.25%`；Safari 与 Spotlight 交互长尾仍显著低于 60 FPS。
    - **本机安装至 `~/Applications/Alumina.app`（`candidate286`）后隔离冒烟 6/6 PASS**：严格验签与双哈希匹配 `candidate286`、`candidate283` 回退完整、`alumina-mcp` 29 工具初始化 PASS、既有 `NAT2` 实测命中 `image_hits=203,632` / `sync_compiles=5` / `lift_hit_pct=99.0%`、已安装路径可见窗口实测（`mode=visible_window`、`hid_idle=20102.8s`、`144Hz`、`r1_seq=439`、`10s` 静止 `seq_delta=0` / `main_cpu=1.0%` / `tot=0.94s`、干净退出 `rc=0`）、3 次独立冷启 `iPhone4,1` iOS 6.1.3 均 `11/11 PASS`（`460/01`、`CHN-UNICOM`、`3G`、M1–M3、`locationd 4/4`、`0` reset、`exit=0`）、`iPhone4,1` iOS 5.1.1（`9B206`）GPS M3 `5/5 PASS`（`locationd 4/4`、`0` reset、`exit=0`）。
    - 证据：`work/perf-opt/wave2-m4/opt5-vm-audit/SHA256SUMS`（5/5）、`work/perf-opt/wave2-m4/opt5-c286/REPORT.md`、`SHA256SUMS`（44/44）、`work/perf-opt/wave2-m4/opt5-c286-install-smoke/results.json`、`SHA256SUMS`（18/18）。
  - [x] **Opt-6 单变量优化（延迟异步 PBO 预签发 + 正常观察与销毁清理严格分离）与装后验收**（`candidate289` 已安装至 `~/Applications/Alumina.app`，保留 `candidate286` 回退；`candidate287`/`288` 仅作历史对照且未安装）：
    - **单变量改动与安全边界**（仅修改 [gli.rs](../rust-runtime/src/gli.rs)、[gli/platform.rs](../rust-runtime/src/gli/platform.rs)、[gli/readback.rs](../rust-runtime/src/gli/readback.rs)、[gli/renderer.rs](../rust-runtime/src/gli/renderer.rs)、[shared.rs](../rust-runtime/src/shared.rs)、[display.rs](../rust-runtime/src/display.rs)、[io_service.rs](../rust-runtime/src/io_service.rs)、[camera_frame.rs](../rust-runtime/src/camera_frame.rs)、[vm_region.rs](../rust-runtime/src/vm_region.rs)、[mach.rs](../rust-runtime/src/mach.rs)、[remap.rs](../rust-runtime/src/remap.rs)、[kernel.rs](../rust-runtime/src/kernel.rs) 共 12 文件，不触碰翻译器与 `build.rs`，`NAT2` 预编译缓存 100% 兼容）：
      1. 在 FBO 切换、上下文切换、附件存储变更与关联纹理上传前通过 `readback::issue_pending()` + `glFlush()` 异步预签发 PBO 读回（跳过无关 `glTexImage2D`/`glTexSubImage2D` 同步冲刷），避免在提交点同步停顿等待 GPU 管线；PBO 分配失败时在原上下文同步回退 `glReadPixels` 并保留行填充与非零 offset。
      2. 严格区分**正常观察路径**与**上下文销毁路径**：`Readback::try_copy_into(&mut self, bytes) -> Result<()>` 与 `SharedBytes::try_borrow()`/`try_borrow_mut()` 在正常观察遇到 `CGLSetCurrentContext` 失败时不释放 PBO、零错上下文 GL 调用、保留可重试读回且写路径不写内存/不递增 `version`；`metadata+8..20` 正交头读写走 `borrow_metadata*()`（保证 `SurfaceUse::drop` 无 panic 且不干扰像素读回）；仅在 `Platform::drop -> readback::finish_context(ctx) -> SharedBytes::finish_for_context_drop()` 销毁路径下，上下文不可绑定时调用 `discard_for_destroyed_context` 零错上下文 GL 调用丢弃句柄并显式计数与打印日志。
    - **单测、故障注入与反序交错严格 `en_US` 可见窗口 A/B（`286` vs `289`，`B1 → A1 → B2 → A2`）**：
      - 故障注入修前必失败（`fault-injection-before-fix.log` `0/1 FAIL`, `EXIT_CODE=101`）→ 修后必通过（`fault-injection-after-fix.log` **3/3 PASS**，覆盖已签发 PBO、未签发 pending、写路径保护、元数据正交、PBO 失败同步回退及多上下文销毁显式丢弃）；Release 单线程全量单测：**476 passed / 0 failed / 5 ignored**；`candidate289` 严格验签 PASS（`armv7-runtime` `04a142439ff5522807b4b93ba9cabdda0ba9475a0ca8a96e4046de6570d7d06d`、`alumina-mcp` `4fe71cb3268b0ea60ebba4835fd4d7511dd0eff653e9f1af0dfc3d644d60dab4`）。
      - Traced 反序 2v2 双轮均值：R1 `gl_ms` **-51.53%**（`732.83 → 355.18 ms`）、净 `gl_ms + mach_ms` **-13.63%**（`1125.97 → 972.53 ms`）、`gl_reads` **-30.30%**（`488.5 → 340.5`）；R2 `gl_ms` **-49.95%**（`687.65 → 344.15 ms`）、净 `gl_ms + mach_ms` **-7.94%**（`1096.72 → 1009.60 ms`）、`gl_reads` **-15.52%**（`451.0 → 381.0`）、`active_ms` **-1.10%**；Boot `active_ms` **-2.44%**；40/40 场景 `ui_frame` 单调无冻结；硬件 `sample` `glGetBufferSubData_Exec` 无追踪 `41 → 28`（**-31.7%**）、追踪 `35 → 16`（**-54.3%**）；双证 6 屏扣除顶部 40px 状态栏后 `02_r1_home` / `03_r1_spotlight` / `04_r1_safari_open` / `06_r1_return_home` 均 **`0 / 701,440 (0.0%)`** 像素差，全部运行时日志零丢弃告警。
      - Untraced 反序 2v2：Boot `-0.87%`、R1 总 CPU `-1.34%`、静置 10s 主线程 `0.09/0.09 s` 无回退；**显式披露与边界**：① R2 无追踪总 CPU **`+0.58%`**（`11.14 → 11.21 s`，波动范围内未改善）；② 真实上下文销毁阶段（`Platform::drop`）若 `CGLSetCurrentContext` 失败，只能保证零错上下文 GL 调用与零悬空指针，无法补救读回像素，仅能显式计数并输出日志后丢弃。
    - **本机安装至 `~/Applications/Alumina.app`（`candidate289`）后隔离冒烟 7/7 PASS**：严格验签与双哈希匹配 `candidate289`、`candidate286` 回退完整、`alumina-mcp` 29 工具 PASS、`NAT2` 实测命中 `image_hits=207,909` / `sync_compiles=7` / `lift_hit_pct=99.0%`、已安装路径可见窗口 R1+静置+R2（`r1_seq=402`、`r2_seq=453`、`10s` 静止 `seq_delta=0` / `main_cpu=0.9%` / `tot=0.97s`、6 屏截图像素校验全过）及同隔离 HOME 卷连续两次干净停止与重启（`boot #1/#2` 均 `rc=0`、`Home` 屏相对基准 `0.0%` 像素差、重启后 Spotlight 画面逐像素一致）、3 次独立冷启 `iPhone4,1` iOS 6.1.3 均 `11/11 PASS`（`460/01`、`CHN-UNICOM`、`3G`、M1–M3、`locationd 4/4`、`0` reset、`exit=0`）、`iPhone4,1` iOS 5.1.1（`9B206`）GPS M3 `5/5 PASS`（`locationd 4/4`、`exit=0`）、全 11 份日志扫描 `0` 绑定失败 / `0` discard / `0` panic。
    - 证据：`work/perf-opt/wave2-m4/opt6-c287/`（历史对照）、`work/perf-opt/wave2-m4/opt6-c288/`（历史对照）、`work/perf-opt/wave2-m4/opt6-c289/REPORT.md`、`SHA256SUMS`（51/51）、`work/perf-opt/wave2-m4/opt6-c289-install-smoke/results.json`、`SHA256SUMS`（27/27）。
  - [x] **Opt-7 单变量优化（受限路径敏感 Thumb-2 解析器变体校验，打通 redacted `libsystem_c` 内存原语接管）与装后验收**（`candidate291` 已安装至 `~/Applications/Alumina.app`，保留 `candidate289` 回退；`candidate290` 仅作历史对照且未合入）：
    - **单变量改动与健全性约束**（仅修改 [native_accel.rs](../rust-runtime/src/native_accel.rs)，不触碰翻译器与 `build.rs`，既有 `NAT2` 预编译缓存 100% 兼容）：针对 `dyld_shared_cache` 在 `LC_SYMTAB` 将 `$VARIANT$` 符号名涂抹为 `<redacted>` 导致既有 `native_memmove`/`native_memset`/`native_bzero` 被 dyld 解析后绕过的问题，新增有界无环（`MAX_STATES = 256`、严格前向分支）路径敏感抽象校验器 `resolve_stub_variants`（仅允许 Apple commpage 解析器基础 Thumb 指令子集，仅在 `bx lr` 出口且 `r0` 确证为经 PC-relative GOT 解引且落入本镜像 `__TEXT` 的 `Candidate` 时收录，任意路径存疑则整函数返回空列表回退原模拟）、仅限 libc 内存函数的白名单 `supports_resolver_variants`（`_memcpy`/`_memmove`/`_memset`/`_bzero`/`___bzero`）、`walk_export_trie` 严格 `&trie[pos..term_end]` 终端切片防越界读、以及冲突全丢弃去重 `dedup_drop_conflicts`。
    - **先败后过单测、全本地镜像模拟验证与语义核对**：
      - 改前反例测试在未修复 `candidate290` 上必败（`before-fix-tests.log` `0/1 FAIL`, `exit=101`）→ 改后 `native_accel::tests` **8/8 PASS**（覆盖 10 类反例与内存/重叠/`r0` 语义）；Release 单线程全量单测：**10 + 469 = 479 passed / 0 failed / 6 ignored**；
      - **26 个本地系统镜像模拟验证**（`local-images-semantic-audit.log`，覆盖 iOS 4.1–6.1.3 共 8 机型 armv7/armv7s）：125 个内存解析器、362 个变体项静态校验集合与 `icicle_vm` 模拟执行解析器在各 CPU family 下的返回集合 100% 双向一致（0 冲突丢弃）；
      - **4 个代表镜像 278 例语义核对**（`iPod5,1-10B329`、`iPhone5,1-10B329` armv7s、`iPhone3,1-10B329`、`iPhone4,1-9B206`）：原版客机机器码解释执行对比 `native_memmove`/`native_memset`/`native_bzero`（含零长、未对齐、512B 大块、正/反向重叠 `memmove`、`memset` 高位掩码、`bzero` 保护字节），278/278 例 4KB 内存、`r0` 返回值与 Apple iOS ARMv7 callee-saved（`r4-r8/r10/r11/sp`）逐字节一致。
    - **严格 `en_US` 交错可见窗口 A/B（`289` vs `291`，无追踪 2v2 + 追踪 2v2）**：
      - `candidate291` 严格验签 PASS（`armv7-runtime` `9c9a7d5bfb39c41d747ce0229fbb8def724bf041373e955014e50a1a6696830b`、`alumina-mcp` `7fdaae7ffe44468ef79124a34fc711c8b5192de6f28b9df76d5b3cc392eb3638`），`NAT2` 复用（`overrides 17 → 27`、`image_hits=204,618`、`sync_compiles=8`）；
      - 目标 `$VARIANT$` 热点（`0x392ae100`、`0x392ae400`）100% 归零；Traced R1 busy hitches `busy_ms` **-5.12%**（`7214.24 → 6844.82 ms`）/ `vm_ms` **-5.78%** / `icount` **-6.76%**，R2 busy hitches `busy_ms` **-2.72%** / `vm_ms` **-3.93%**，R1/R2 `active_ms` **-1.54% / -1.08%**、`vm_ms` **-1.38% / -1.06%**；Untraced R1/R2 `main_cpu` **-4.53% / -3.00%**、R2 `tot_cpu` **-1.37%**、静置 10s 主线程 ~0.8–1.1% 无回退；**追踪四轮各 10 场景合计 40/40**（无追踪四轮各 10 场景同样 40/40）`window_frame_commit_delta == ui_frame_delta` 一致；双份截图 4/6 屏 `0 / 701,440 (0.0000%)` 像素差；
      - **显式披露与边界**：无追踪启动墙钟 `boot_to_r1_ms` **`+1.07%`**（`32211 → 32556 ms`）、追踪启动活跃 `boot_to_r1 active_ms` **`+2.29%`**（`21372 → 21862 ms`），不作启动提速宣称，亦不对启动波动做单因归因。
    - **本机安装至 `~/Applications/Alumina.app`（`candidate291`）后隔离冒烟 7/7 PASS**：严格验签与双哈希匹配 `candidate291`、`candidate289` 回退包完整（验签与双哈希匹配）、`alumina-mcp` 29 工具 PASS、旧 `NAT2` 实际命中（`image_hits=206,807`、`sync_compiles=7`、`lift_hit_pct=99.0%`）且同一快照确认 **27** 个接管入口、已安装路径隔离 `en_US` 可见窗口两轮交互（`r1_seq=403`、`r2_seq=447`、`10s` 静置 `seq_delta=0` / `main_cpu=1.0%` / `tot=0.93s`、6 屏像素校验全过且 Home/Safari/Return-Home `0.0%` 差）及同隔离 HOME 连续两次干净停止与重启（均 `rc=0`、`Home` 屏 `0.0%` 像素差）、3 次独立冷启 `iPhone4,1` iOS 6.1.3 均 `11/11 PASS`（`460/01`、`CHN-UNICOM`、`3G`、M1–M3、`locationd 4/4`、`0` reset、`exit=0`）、`iPhone4,1` iOS 5.1.1（`9B206`）GPS M3 + `locationd 4/4` `5/5 PASS`、全 12 份日志 0 绑定失败 / 0 discard / 0 panic。
    - 证据：`work/perf-opt/wave2-m4/opt7-c290/`（历史对照，49/49）、`work/perf-opt/wave2-m4/opt7-c291/REPORT.md`、`SHA256SUMS`（52/52）、`work/perf-opt/wave2-m4/opt7-c291-install-smoke/results.json`、`SHA256SUMS`（29/29）。
  - [x] **Opt-8 单变量调度效率优化（`Ports::owns` 256-bit 内联 Bloom 过滤 + 每轮预过滤 `ActiveBoostTargets`）与装后验收**（`candidate292` 已安装至 `~/Applications/Alumina.app`，保留 `candidate291` 回退）：
    - **单变量改动与验收定性（按调度效率优化验收）**：仅修改 [mach.rs](../rust-runtime/src/mach.rs)、[machine.rs](../rust-runtime/src/machine.rs)、[threads.rs](../rust-runtime/src/threads.rs) 三处源码，不改同步语义、不改 guest 时钟、不触碰翻译器与 `build.rs`，既有 `NAT2` 预编译缓存 100% 兼容：将 `Ports.owns` 收窄私有并增加 256-bit 内联 Bloom filter（`owns_bloom: [u64; 4]`，4 处生产增删统一走 `insert_owned`/`remove_owned`，移除时重建 Bloom，查询走 `owns_port` 先 L1 拒绝、命中再回退精确 `BTreeSet::contains`），在 `Machine::run` 每轮循环预构造 `ActiveBoostTargets` 复用给当前任务与 `ready.iter().filter`，`mach_woke_any` 改走 `owns_port` 闭包；新增穷举对照单测 `owns_bloom_and_boost_targets_match_btreeset_oracle`。
    - **单测、语义补证与正反 4 对严格 `en_US` 可见窗口 A/B（`291` vs `292`，正序 2 对 `opt8-c292` + 反序 2 对 `opt8-c292-rev`）**：
      - Release 单线程全量单测：**10 + 470 = 480 passed / 0 failed / 6 ignored**；另在不改冻结源码前提下通过既有 4 项 `mach` 单测与隔离临时副本 2 项补充单测，确认 RPC 单独命中与到期（独立于 `dest`/`forwarded`/`hint.pid`）及 `MOVE_RECEIVE`（disposition `16<<16`）转移前/在途/接收后/backup 返还 4 阶段的 Bloom 归属、boost 与 `mach_woke_any` 唤醒语义；`candidate292` 严格验签 PASS（`armv7-runtime` `578bd46f965be0af0107f5541a6ea955abe169ef64e5e1b7c936448dc97f6a09`、`alumina-mcp` `559fd39f2ca218d1fab9fc504f04ecd1ed83c98fe648e02b64b055145da8ded1`），`NAT2` 复用（`overrides=27`、`image_hits=207,331`、`sync_compiles=6`）。
      - 硬件 `sample`（无追踪动画窗 `U_A1` vs `U_B1`）：VM 活跃采样 `1051/1463 (71.8%) → 1012/1479 (68.4%)`，3 处 `Ports::owns` 热点合计由 `55/1051 (5.23%)` 降至 `18/1012 (1.78%)`（不含 `<3` 尾部，约 `-67%`）。
      - **正反 4 对合并结果（无追踪 `seq` 与追踪内容帧严格分开统计）**：
        - Traced 调度开销（正序 2 对 + 反序 2 对均同向）：场景内 `loop_ms` R1 **-24.05%**（`751.8 → 571.0 ms`）、R2 **-20.18%**（`508.4 → 405.8 ms`），`>=33ms` 严格长帧内 `loop_ms` R1 **-38.66%**、R2 **-36.26%**；追踪内容帧无回退（R1 真实内容 `rows>40` `169.2 → 169.5` / 排状态栏稀疏有效帧 `201.2 → 203.5 (+1.12%)`，R2 真实内容 `rows>40` `164.2 → 164.2 (0.00%)` / 排状态栏稀疏有效帧 `212.5 → 213.0 (+0.24%)`，重复帧 `rows==0` R1 `-1.18%` / R2 `-1.08%`）；`r1_spotlight` `p99` 4/4 对均降（`944.1 → 834.7 ms`），`r2_safari_reopen_warm` `h33` 4/4 对均降；正反各 40/40 帧序精确一致。
        - Untraced（正反 4 对合并）：R1 总 CPU **-0.67%**（`26.55 → 26.38 s`）、R2 总 CPU **-0.81%**（`11.11 → 11.02 s`）、10s 静止总 CPU **-4.18%**（`0.96 → 0.92 s`）；无追踪 `R2 seq_delta` 4 对均值 `448.75 → 445.00`（`-0.84%`，正序 `451/450 → 446/444` 差异集中在 `r2_spotlight_warm`，反序 `r2_spotlight_warm` 两对均 `163 → 163`），因无追踪 `seq` 混含重复帧与光标/状态栏帧，不与追踪内容帧混算，亦不能将全部无追踪少帧归因于单一原因。
      - **显式披露与边界**：① 4 对合并 `>=33ms` 长帧总耗时在全量口径 `h33_all` 上持平（R1 `9458.5 → 9432.1 ms, -0.28%`；R2 `3737.2 → 3737.5 ms, +0.01%`），在严格口径 `h33_strict`（`idle_ms < 20`）上略升（R1 `6792.9 → 6851.5 ms, +0.86%`；R2 `1656.6 → 1675.4 ms, +1.13%`）；② 温态解锁 `r2_unlock_warm` 从输入到 `>40` 行真实内容变化延迟在 4/4 对均变慢（均值 **+6.3 ms**，`59.6 → 65.9 ms`）；③ `r2_safari_urlbar_warm` 输入到 `>40` 行变化延迟 4 对均值 **+20.9 ms**（`420.8 → 441.7 ms`），但各对方向不一致（2 慢 2 快/平）；④ 端到端长尾仍受 `vm_ms` 与 `lift_ms` 主导，不可据此宣称整机帧率大幅跃升。
    - **本机安装至 `~/Applications/Alumina.app`（`candidate292`）后隔离冒烟 7/7 PASS**：严格验签与双哈希匹配 `candidate292`、`candidate291` 回退包完整（验签与双哈希匹配）、`alumina-mcp` 29 工具 PASS、既有 `NAT2` 实际命中（`image_hits=204,033`、`sync_compiles=6`、`lift_hit_pct=99.0%`）且同一快照确认 **27** 个 native-accel 接管入口、已安装路径隔离 `en_US` 可见窗口两轮交互（`r1_seq=402`、`r2_seq=449`、`10s` 静置 `seq_delta=0` / `main_cpu=0.8%` / `tot=0.92s`、6 屏截图像素校验全过）及同隔离 HOME 连续两次干净停止与重启（均 `rc=0`、`Home` 屏 `0.0%` 像素差）、3 次独立冷启 `iPhone4,1` iOS 6.1.3 均 `11/11 PASS`（`460/01`、`CHN-UNICOM`、`3G`、M1–M3、`locationd 4/4`、`0` reset、`exit=0`）、`iPhone4,1` iOS 5.1.1（`9B206`）GPS M3 + `locationd 4/4` `5/5 PASS`、全 12 份日志 0 绑定失败 / 0 discard / 0 panic。
    - 证据：`work/perf-opt/wave2-m4/opt8-c292/REPORT.md`、`SHA256SUMS`（49/49）、`work/perf-opt/wave2-m4/opt8-c292-rev/REPORT.md`、`SHA256SUMS`（21/21）、`work/perf-opt/wave2-m4/opt8-c292-install-smoke/results.json`、`SHA256SUMS`（29/29）。
  - [x] **Opt-9 单变量输入首响优化（`TouchDelivery` 记录 `receive_msg` 真实消费时刻，消除空闲后首触额外等待）与装后验收**（`candidate293` 已安装至 `~/Applications/Alumina.app`，保留 `candidate292` 回退）：
    - **单变量改动与验收定性（按消除空闲后首触额外等待验收）**：仅修改 [input.rs](../rust-runtime/src/input.rs) 与 [mach.rs](../rust-runtime/src/mach.rs) 两处源码，不改 guest 时钟、不削弱发送与消费后 `16,667 us` 背压同步语义、不触碰翻译器与 `build.rs`，既有 `NAT2` 预编译缓存 100% 兼容：在 `Ports` 增加跨 `forked()` 共享的 `touch_target`/`touch_consumed`，`TouchDelivery::sent` 登记目标并清空旧消费时刻，`Machine::receive_msg`（正常接收与 `MACH_RCV_LARGE` 未置位丢弃）在消费完被跟踪目标的最后一条 `GSEvent` 时记录真实 guest 消费时刻（`backboardd -> SpringBoard` 转发端口不覆盖），`TouchDelivery::ready()` 优先使用该消费时刻（校验 `last <= at <= now`）并保留无记录时的既有回退。
    - **单测、超长消息两分支补证与平衡 ABBA 严格 `en_US` 可见窗口 A/B（`292` vs `293`，`A1→B1→B2→A2`）**：
      - Release 单线程全量单测：**10 + 472 = 482 passed / 0 failed / 6 ignored**（5 项既有 `touch_delivery_*` 全过，新增 2 项单测验证空闲即刻就绪、早/晚消费 `16,667 us` 间距、转发隔离及多条排队仅最后一条记时）；另在不改冻结源码前提下经 `/tmp` 隔离副本补证 `MACH_RCV_LARGE` 超长消息两分支（`isolated-mach-rcv-large-test.log` 1/1 PASS：`opts & 4 != 0` 保留队列且不记消费、背压不释放；`opts & 4 == 0` 丢弃且仅在最后一条出队时记消费）；`candidate293` 严格验签 PASS（`armv7-runtime` `09d23f627e6df64129d9be5349626e78f23d51bef4efc66f49777d3c936b823e`、`alumina-mcp` `8b31231fed3921a1da9ab5daa3cd831729e8e81c0444f205b800b4bf3698e35b`），`NAT2` 复用（`overrides=27`、`image_hits=205,125`、`sync_compiles=6`）。
      - **读取延迟与视觉首响严格区分**：
        - 全部 7 个后续指针场景的 **`input -> guest read`** 两对均下降 **-95% ~ -99%**（`r1_spotlight` `44.55 → 0.76 ms`、`r1_safari_launch` `17.24 → 0.92 ms`、`r1_safari_urlbar` `18.58 → 0.35 ms`、`r2_unlock_warm` `18.24 → 0.46 ms`、`r2_spotlight_warm` `18.34 → 0.59 ms`、`r2_safari_reopen_warm` `17.98 → 0.79 ms`、`r2_safari_urlbar_warm` `17.96 → 0.25 ms`）；
        - **视觉首响（`input -> r>40` / `sparse`）**：单击触发类 4 场景两对同向显著缩短（`r1_safari_launch` sparse `-20.8 ms`、`r1_safari_urlbar` `-31.9 ms`、`r2_safari_reopen_warm` `-15.8 ms`、`r2_safari_urlbar_warm` `-17.8 ms`，且 4 场景 `p99` 均两对下降）；多步滑动场景 `r2_unlock_warm`（`54.8 → 55.6 ms`）与 `r2_spotlight_warm`（`57.3 → 59.2 ms`）因视觉移动需等宿主 RPC 第 1 个 `kind=2` 移动点，视觉首响持平；
        - Traced 40/40 帧序一致、双套截图 **5/6 屏 `0.0000%` 像素差**；Traced R1 `h33_strict` `-4.90%`（两对降）、R1/R2 排状态栏内容帧 `+2.98% / +1.89%`；Untraced R1/R2/10s 静置 CPU 分别 `-0.68% / -0.73% / -5.18%`。
      - **显式披露与边界**：① Traced R2 `h33_strict` 上升 **`+10.23%`**（`1640.5 → 1808.4 ms`）、`h33_all` 上升 **`+2.06%`**（`3706.9 → 3783.2 ms`），且 R1/R2 场景内 `loop_ms` 分别上升 **`+8.48%`**（`537.8 → 583.4 ms`）/ **`+7.85%`**（`390.3 → 421.0 ms`），除 `T_B1 r2_safari_reopen_warm` 首帧阈值跨界与 `r2_spotlight_warm` 同窗多渲染内容帧外，不将长帧变化全部归因于阈值效应；② 无追踪 R1 `seq_delta` 下降 **`-2.52%`**（`377.5 → 368.0`，单轮 `U_B2=362` 偏低，同期追踪 R1 内容帧上升，无追踪 `seq` 与追踪内容帧分开统计）；③ 端到端 Safari 地址栏读取后约 `424 ms` 主耗时与 Spotlight/重开长帧留待 Opt-10 量化攻关。
    - **本机安装至 `~/Applications/Alumina.app`（`candidate293`）后隔离冒烟 7/7 PASS**：严格验签与双哈希匹配 `candidate293`、`candidate292` 回退包完整（验签与双哈希匹配）、`alumina-mcp` 29 工具 PASS、既有 `NAT2` 实际命中（`image_hits=207,703`、`sync_compiles=6`、`lift_hit_pct=99.0%`）且同一快照确认 **27** 个 native-accel 接管入口、已安装路径隔离 `en_US` 可见窗口两轮交互（`r1_seq=400`、`r2_seq=444`、`10s` 静置 `seq_delta=0` / `main_cpu=0.9%` / `tot=1.00s`、6 屏截图像素校验全过；**触摸专项审计**：连续点击/拖动抬指 `downs=10/ups=10`、`pointer_state_order_violations=0`、`edge_events_exact_match=True` 零漏触零重复，10 场景含 10s 空闲后首触 `input->read` 均 `0.08–1.67 ms`）及同隔离 HOME 连续两次干净停止与重启（均 `rc=0`、`Home` 屏 `0.0%` 像素差、两启 Spotlight 差一致）、3 次独立冷启 `iPhone4,1` iOS 6.1.3 均 `11/11 PASS`（`460/01`、`CHN-UNICOM`、`3G`、M1–M3、`locationd 4/4`、`0` reset、`exit=0`）、`iPhone4,1` iOS 5.1.1（`9B206`）GPS M3 + `locationd 4/4` `5/5 PASS`、全 13 份日志 0 绑定失败 / 0 discard / 0 panic。
    - 证据：`work/perf-opt/wave2-m4/opt9-probe/QUANTIFICATION.md`、`work/perf-opt/wave2-m4/opt9-c293/REPORT.md`、`SHA256SUMS`（41/41）、`work/perf-opt/wave2-m4/opt9-c293-install-smoke/results.json`、`isolated-mach-rcv-large-test.log`、`SHA256SUMS`（32/32）。
- [ ] **尚未收尾边界（M4 未完成，继续按单变量量化推进 Safari 地址栏读取后耗时与 Spotlight/重开长帧）**：
  - 60 FPS 持续帧率目标仍未达成；Safari 地址栏读取后到内容变化仍有 ~424 ms（R2）/ ~667 ms（R1）`MobileSafari` 主耗时，Spotlight 与 Safari 重开仍存在显著 `vm_ms` / `lift_ms` 长帧，后续以 `candidate293` 为基线先量化上述主耗时，再按实测推进单变量 Opt-10。

---

## 四、B 类 · 可选增强项

### `O1` · 原版 `Messages.app` 原生 MO SMS 链路打通
- **现状**：[telephony_bus.rs](../rust-runtime/src/telephony_bus.rs) 与 [modem_usb.rs](../rust-runtime/src/modem_usb.rs) 已实现 QMI WMS `RAW_SEND (0x0020)` GSM-7/UCS-2 PDU 解码与单测；但无私有 entitlement 的第三方 CLI 调用 `CTMessageCenter sendSMSWithText:` 会被原版 iOS 6 拒绝（返回 `0`），且原生 `CommCenter` MO SMS 链路还查询 `QMI_WMS_GET_TRANSPORT_LAYER_INFO (0x0043)` 并由具备系统 entitlement 的 `Messages.app` / `imagent` 发起。
- **证据缺口**：在不破坏 iOS 6 权限校验的前提下，补齐 `0x0043` 与发送回调应答，获取通过真实 `Messages.app` 界面发送触发 `CommCenter -> QMI 0x0020 -> telephony_bus` 并落盘对端 `sms.db` 与 UI 的端到端证据。

### `O2` · 其他机型（`Mav5` / `ICE3` / `Phoenix`）多开语音短信矩阵
- **现状**：第 10 项双实例语音/短信仅在 `iPhone4,1`（MDM6610 USB-QMI，iOS 6.1.3）实测；
  - `Mav5`（`iPhone5,1` / `iPhone5,2`，[modem_mdm9615.rs](../rust-runtime/src/modem_mdm9615.rs)）复用 `modem_usb.rs` QMI 主循环，优先度最高、改造量最小；
  - `ICE3`（`iPhone3,1` / `iPhone3,2`，[modem_ice3.rs](../rust-runtime/src/modem_ice3.rs)）尚未实现语音/短信 AT 命令集（`ATD`/`ATA`/`ATH`/`AT+CLCC`/`RING`/`AT+CMGS`/`+CMT`）；
  - `Phoenix`（`iPhone3,3`，[modem_phoenix.rs](../rust-runtime/src/modem_phoenix.rs)）尚未接入 `telephony_bus` 的 SPI-QMUX VOICE/WMS 请求与主动 indication。
- **证据缺口**：各协议族对应的协议单测 + 隔离双实例语音/短信实测日志、`call_history.db` 与 `sms.db` 证据。

### `O3` · 外部 DNS 抓包证据、公网蜂窝数据与 `HostMac` CoreWLAN（公网与宿主权限暂缓）
- **现状**：第 06 项自定义 DNS 已核对写入 `SCDynamicStore` 但缺实际 UDP/TCP 53 查询报文证据；第 09 项蜂窝数据仅在宿主机局域网 HTTP 闭环验证，无公网样本；[wifi.m](../rust-runtime/macos/wifi.m) 的 `HostMac`（CoreWLAN）因系统定位权限未做实机验证。
- **证据缺口**：
  1. 指向本地可控测试 DNS 监听端的实际查询报文与切换对比证据（无头可测）；
  2. **暂缓项**：公网蜂窝连通样本与 `HostMac` 实机扫描（必须等待明确授权，默认禁止访问公网或触碰宿主网络/TCC 权限）。

### `O4` · `iPhone 3GS` 与 `iPhone 3G` 适配（强制拆项）
- **现状**：[pack.rs](../rust-runtime/src/pack.rs) 当前支持 8 款 ARMv7/ARMv7s 机型（`iPhone3,*`–`5,*`、`iPod4,1/5,1`），CPU 翻译目标默认 `armv7-none`（[cpu_config.rs](../rust-runtime/src/cpu_config.rs)）。
  - **`iPhone 3GS`（`iPhone2,1` / `N88AP`）**：S5L8920 Cortex-A8（ARMv7）+ SGX535（GLES 2.0）+ Infineon ICE2 UART 基带 + 320×480 非 Retina 屏，与现有引擎底座兼容度高，建议单独先行立项；
  - **`iPhone 3G`（`iPhone1,2` / `N82AP`）**：S5L8900 ARM1176JZF-S（**ARMv6**，无 Thumb-2/NEON）+ PowerVR MBX Lite（**GLES 1.1**）+ iOS 2.0–4.2.1，存在架构断层，必须单独立项做可行性预研，不与 3GS 捆绑。
- **证据缺口**：3GS 官方 IPSW 清单、非 Retina 显示/触控缩放清单与 ICE2 基带差异调研；3G ARMv6/MBX 架构可行性报告。

### `O5` · 宿主 / Guest 真实音频硬件接入
- **现状**：[Cargo.toml](../rust-runtime/Cargo.toml) 未接入宿主音频后端，Guest `mediaserverd` / `IOAudio2Device` 音频帧未桥接至宿主 CoreAudio；当前语音流为本地总线 8 kHz 16-bit 合成 PCM。
- **证据缺口**：`mediaserverd` / `IOAudio2Device` 音频帧出入口设计、延迟与回声处理方案；未来若实现须保留默认合成 PCM（零硬件依赖、兼容无头自动化），仅在显式开关下桥接宿主麦克风/扬声器。

### `O6` · 其他低优遗留（备查，不纳入 Wave 1）
- 跨平台滞后：[windows_ui.rs](../rust-runtime/src/windows_ui.rs) 面板同步、Windows/Linux 预编译翻译产物更新、`.planning/app-qa/findings.md` Windows QA 挂起项（按 `AGENTS.md` 当前仍以 macOS 为先）；
- 多实例压测：3+ 实例或低内存宿主场景、双 `usbmuxd` 真实 `libimobiledevice` 并发流量；
- 历史杂项：同卷重启 `lockdownd` 基带就绪二次评估、原生相机 H4ISP 传感器预览、加速度计/陀螺仪、`stack_snapshot`（syscall 365）。

---

## 五、C 类 · 外部服务下线与客观边界导致的不可验证 / 受限项

1. **iOS 6 原生 Maps 矢量瓦片与 2012 Yahoo Weather 远端接口已永久下线**
   - 本地 `locationd` 授权、状态栏定位箭头与追踪状态已验证；原版远端底图瓦片空白与天气 `Unknown Location / Weather unavailable` 属外部服务下线所致，不可验证且不为旧外站伪造内容。
2. **Apple 设备级云服务（iCloud / iMessage / FaceTime / APNs 真实签发）**
   - 合成虚拟身份无工厂私钥与官方激活证书，且旧版 iOS TLS 协议栈与现行 Apple 服务端不兼容，属客观不可验证项。
3. **无头自动化下的 `HostMac` CoreWLAN 授权流程（关联 `O3`）**
   - [wifi.m](../rust-runtime/macos/wifi.m) 读取宿主 SSID/BSSID 依赖 `kCLAuthorizationStatusAuthorizedAlways` 弹窗授权；在禁止抢桌面/操作 GUI 的自动化约束下不可自动完成授权，仅能自动验证未授权降级路径，或在用户预先授权后执行只读核验。
4. **无私有 entitlement 的第三方 Guest CLI 直调 `CTMessageCenter` 发短信（关联 `O1`）**
   - 返回 `0` 是原版 iOS 6 的安全权限边界，不得通过破坏系统权限校验来绕过；MO SMS 验证应走具备系统 entitlement 的 `Messages.app` 或合法测试签名路径。
5. **可见窗口 60 FPS 终验与宿主真实音频硬件验收的自动化边界（关联 `M4`、`O5`）**
   - 在禁止拉起可见窗口/抢焦点、不触碰宿主音视频硬件的纪律下，后台无头测试仅能产出前置证据，最终窗口帧率与宿主音视频体验需经用户/审计单独放行或人工复核。
