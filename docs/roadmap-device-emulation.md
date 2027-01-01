# Alumina 设备管理与硬件模拟改进清单

2027-01-01 · 上一轮 P1–P5 已结项（`main@f415cf08`）；本清单第 01–10 项（`candidate255`–`candidate274`）已全部由独立审计复核通过，`candidate274` 已完成本机原子安装与隔离无头装后冒烟。

全阶段 10 项均已完成并收口。触摸板滚动已由用户确认修复，不再测试。上一轮能力与验收记录见[四阶段路线图](roadmap-perf-dev-mcp.md)。

## 推进顺序

优先级只用于本清单。按表中顺序逐项开发和独立复核，通过后勾选并附上证据。P0 先解决现有用户容易误判或误操作的问题，P1 补齐设备配置与并行测试能力，P2 在前八项收尾后再评估和实施。

| 顺序 | 优先级 | 事项 | 依赖与交付结果 |
|---|---|---|---|
| 01 | P0 | Profile 身份归组 | 区分设备身份、测试环境与系统数据卷，保留原数据 |
| 02 | P0 | iPhone 4s 运营商 | 基于 01 区分 SIM 来源，修复 5.1.1 代码与名称显示 |
| 03 | P0 | Stop 状态反馈 | 让用户区分正在保存、已经停止和异常退出 |
| 04 | P0 | Device Inspector 交互审计 | 结合 01–03 整理布局和状态提示 |
| 05 | P1 | Baseband Emulation | 在 02、04 基础上配置 SIM、运营商与无线网络 |
| 06 | P1 | Wi-Fi 自定义 | 在 04 中独立配置接入点与设备网卡 |
| 07 | P1 | 定位与 GPS | 结合 05、06 和硬件能力验证定位来源 |
| 08 | P1 | 多实例 | 按 01 隔离身份与卷，按 03 独立控制生命周期 |
| 09 | P2 | 蜂窝数据 | 验证无 Wi-Fi 时的实际联网和切换 |
| 10 | P2 | 语音和短信 | 用 08 的两个实例验证本地双向通信 |

## P0 · 现有问题

### 01 · Profile 身份归组与安全迁移

本机两条 iPhone 4s Donor 的 UDID、序列号和名称相同，Profile ID 与创建时间不同。一条关联 iOS 5.0、6.0，另一条关联 5.1.1。[导入逻辑](../rust-runtime/src/profiles.rs)每次生成独立 ID。默认名称已含序列号，列表又在右侧绘制一次，窄窗口下发生重叠。

同一设备身份显示为一组，展开后列出系统版本、测试环境和活动数据卷。重复导入时提示复用身份或另建独立环境。若同一版本已有多个卷或激活记录不同，分别保留并允许命名。不要仅凭序列号删除或覆盖记录。

- [x] **验收** 用副本测试重复导入、同身份跨版本、同版本多环境和迁移回退。核对原卷与激活记录完整，每个环境均能选中、重启并找回原数据。序列号只显示一次。（2026-12-31 独立审计 PASS，`candidate255`：`armv7-runtime` `53aebcd8fcb5416ccb1a7fe29c42a4684c2952d3c5027ebaa0c05b43e31364bf` / `alumina-mcp` `85acab2ca25aeececa393cdc56f64991b72c8b5a83be13c86e8786b20537f4d2`；证据见 `work/perf-opt/item01-profile-grouping/REPORT.md`、`SHA256SUMS`、`cargo-test-item01-r2.log`、`e2e-result-c255.json`；注：正式 USB 重复导入交互以合成导出数据与离屏 `egui` 验证，未接物理真机。）

### 02 · iPhone 4s iOS 5.1.1 的 SIM 来源与运营商名称

在 9B206 上，右栏填写 46001，状态栏显示 46007。对应 Donor 的记录含 46007。[sim_for_launch](../rust-runtime/src/modem_usb.rs) 优先读 Donor 导出的 SIM，读取失败才回退到测试运营商。这个顺序能解释代码差异。运营商名称未加载的原因仍待调查。

界面同时显示配置值、生效值和来源。保留现有自动选择，允许显式使用测试 SIM 或自定义覆盖，并能恢复 Donor。分别核查 SIM 身份、注册网络、运营商名称来源和 iOS 显示规则。

- [x] **验收** 同一隔离环境依次使用 Donor、覆盖为 46001、恢复 Donor，并验证每次重启。对照基带报文、状态栏、设置和应用读值，分别记录网络代码与名称。覆盖不得改写导出记录。验证 locationd 正常工作。（2026-12-31 独立审计 PASS，`candidate256`：`armv7-runtime` `6d74271c2d67070a03caeac8e4fee8ceeb143298165b25fc520a9bccaeb2f90e` / `alumina-mcp` `ea8d4944722323611a482a874c5d9ee88631258dc276fd8961649160e26ccd8d`；证据见 `work/perf-opt/item02-carrier-9b206/REPORT.md`、`SHA256SUMS`、`cargo-test-item02.log`、`accept-c256-full/acceptance-summary.json`；同时保留早期 `accept-c256` 中第 1 轮 `USB: Select failure: interface 11` / 3 条 `CL reset` 原始记录，不归因于 `swipe` 参数且不宣称根治该瞬态竞争。）

### 03 · Stop 操作与停机反馈

用户连续点击 Stop 后仍不确定实例是否已停。[工具栏](../rust-runtime/src/ui.rs)当前单击即发出请求。保留最右侧单击操作，不要求双击。首次点击立即反馈，重复点击不得触发第二次停止或误启动。

| 状态 | 工具栏 | 设备画面与输入 |
|---|---|---|
| Running | Stop 可用 | 正常显示，接受输入 |
| Stopping | 显示正在停止及实际保存进度或活动指示 | 渐暗并停止接收输入 |
| Stopped | 显示 Run | 最后一帧灰度化，居中显示已停止及重新运行入口 |
| Error | 显示原因和可用操作 | 区分异常退出、超时和状态未知，进程仍存活时避免重复启动 |

- [x] **验收** 覆盖单击、快速双击、慢保存、正常退出、异常退出、超时和再次启动。只有确认正常退出后才显示 Stopped。核对工具栏、状态栏、画面与真实实例状态一致。（2026-12-31 独立审计 PASS，`candidate257`：`armv7-runtime` `64817844ff918e38058d38f44a67bc913dbb0962799f4284b811e2b0ec93f5fc` / `alumina-mcp` `af2d2a945ccc7523a7219ebee759c3170d6e644551a063f6c6fda0f7c3f8dcef`；证据见 `work/perf-opt/item03-stop-feedback/REPORT.md`、`SHA256SUMS`、`cargo-test-item03.log`、`visuals/01_running.png`–`06_error_unknown_state.png`、`headless-e2e/e2e-summary.json`；注：GUI 六态视觉与交互采用离屏 `egui` 渲染验证，停机保存与重启采用后台无头隔离运行验证，未在桌面拉起可见窗口。）

### 04 · 按 unslop 重新审计 Device Inspector

以设备画面为视觉重点。侧栏按设备身份、Profiles、Baseband Emulation、Wi-Fi、Location & GPS、Developer Options、Advanced 分组，按机型显示并支持折叠。iPod 隐藏整个基带区域。运行中可查看生效值，无法编辑时解释原因，区分立即生效和重启生效。保留 Cydia 设置入口及启停说明。

- [x] **验收** 核对窄窗口、长名称、中英文、双侧栏、切换机型和运行状态变化。文字无重叠、隐藏项无空白，运行状态不只靠颜色表达。宿主与 Guest 分别测量画面更新，未核实的 60 FPS 目标继续保留。（2026-12-31 独立审计 PASS，`candidate259`：`armv7-runtime` `4f5b03b477d77b4d0606291471d4bf177c520346d50f379c7c09f326254afa6e` / `alumina-mcp` `88b3bbb18fed96a73684a5100836b46be3f416c3ffac7254c886eb5d1a0ae442`；证据见 `work/perf-opt/item04-inspector-unslop/REPORT.md`、`SHA256SUMS`（24/24）、`cargo-test-item04-r2.log`（413 passed / 5 ignored）、`before/`、`after/`、`after-r2/`、`after-r2/host-ui-metrics.json`、`guest-headless-metrics.json`；注：宿主侧为离屏 `egui` CPU 布局与三角化计时，Guest 侧为 `candidate258` 隔离无头 framebuffer 更新采样，未拉起可见窗口，60 FPS 目标仍待验证。）

## P1 · 设备配置和多实例

### 05 · Baseband Emulation

界面将 Offline Baseband 统一改为 Baseband Emulation，保留旧命令行参数与配置兼容性。按机型限制网络选项，例如 iPhone 4s 不提供 LTE。沿用既有默认开关策略。

| 配置组 | 可调内容 |
|---|---|
| SIM | Donor、虚拟、自定义，已插入、未插入、PIN 锁定 |
| 运营商 | MCC、MNC、长短名称、SPN，保留 MNC 前导零 |
| 制式与注册 | GSM、GPRS、EDGE、UMTS、HSPA、CDMA、LTE，注册、搜索、无服务、漫游 |
| 信号与小区 | 信号格、RSSI、RSCP、ECIO、LAC、Cell ID、区域 |
| 数据 | 数据开关、APN、数据漫游，实际联网按 09 验收 |

预设包括中国移动 46000、46002、46007，中国联通 46001、46006，中国电信 46003、46005，AT&T 310410、Verizon 311480，并允许自定义。

- [x] **验收** 覆盖两位和三位 MNC、无卡、无服务、漫游、非法制式及旧配置升级。核对模拟设备、系统查询和界面三方读值，确保 locationd 不受影响。（2027-01-01 独立审计 PASS，`candidate267`：`armv7-runtime` `0b4eba484bce32ba49a895215a57ca59f75c24a36322512626b641dddc8cb4ea` / `alumina-mcp` `f95f63461e7e241704fa69b3ea93e8b927d6c170d7d2a88238a9c061b3f13210`；证据见 `work/perf-opt/item05-baseband-emulation/REPORT.md`、`SHA256SUMS`（53/53）、`cargo-test-item05-r2.log`（421 passed / 5 ignored）、`apn-region-rat-readback.log`、`ui-r2/`、`headless-e2e/results.json`（r1 12/12，`candidate266`）、`headless-e2e-r2/results.json`（r2 6/6，含 6.1.3 预设名称、UMTS/HSPA/LTE 协商制式与 `ct_probe_v2` 读值、`iPhone4,1` 5.1.1 同卷 Donor 回归）；保留历史失败样本。边界说明：`signal.region` 仅为宿主元数据（Guest 由 MCC 推导 ISO 国家码）；`data.apn` 已接通 QMI WDS `0x27/0x28/0x2D` 与 ICE3 `AT+CGDCONT?` 协议回读，实际蜂窝 IP 联网按第 09 项验收；Mav5 LTE `CTIndicatorsGetSignalStrength` 读值为 `raw:0,graded:100,bars:5` 且 `CTRegistrationGetCurrentMaxAllowedDataRate` 返回设置层 `3G`；ICE3/Phoenix 与 2G/CDMA/Searching 由单测覆盖，宿主界面为离屏验证。）

### 06 · Wi-Fi 接入点与设备网卡

允许修改当前固定的 Wi-Fi 名称。独立设置 SSID、接入点 BSSID、设备 Wi-Fi MAC、RSSI、信道、安全类型（开放、WEP、WPA、WPA2）和连接状态（连接、断开、搜索）。支持可选 IP、网关和 DNS。标明哪些是模拟属性，哪些影响实际流量。

- [x] **验收** 验证中文 SSID、同名不同 BSSID、非法地址提示、断开重连与重启。修改 BSSID 不改变设备 MAC。对照 iOS 设置及应用查询，验证不同环境互不覆盖。（2027-01-01 独立审计 PASS，`candidate269`：`armv7-runtime` `ea181bf3bcfc512e90f67202b80903e34bdb3353edc1b7b4ee71d6f927dc40c5` / `alumina-mcp` `d5c021cb23767fcd605f8f0c31b5c5c7c34962f2b7482afa12f977f2719fe770`；证据见 `work/perf-opt/item06-wifi/REPORT.md`、`SHA256SUMS`（45/45）、`cargo-test-item06.log`（430 passed / 5 ignored）、`ui/01..04.png`、`headless-e2e/results.json`（8/8 场景与 3/3 干净退出）、`ios-settings/` 真机设置截屏及 `headless-e2e-c268-ssh-disconnect-bug/` 历史失败样本。未测边界：`Host Mac` 模式因涉及宿主 CoreWLAN 权限未在无头脚本中实测；外部 DNS 服务器未做实际报文抓包；Guest E2E 限 `iPhone4,1` 6.1.3，iOS 5 与其他机型仅单测/全 26 固件补丁单测/离屏 UI 覆盖；WPA1 仅单测与 UI 覆盖；宿主 UI 为离屏验证。）

### 07 · Location & GPS

提供固定位置、地图选点、GPX 路线回放和信号丢失模拟。支持经纬度、高度、水平及垂直精度、速度和方向。按设备能力选择 GPS、Wi-Fi 或蜂窝定位，在 iPod 上保留可用的网络定位。

- [x] **验收** 经 locationd 和系统权限流程验证允许、拒绝、撤销、信号丢失及恢复。核对测试应用的位置回调、时间和路线变化，并在地图或天气中验证实际效果。单有服务启动日志不足以通过。（2027-01-01 独立审计 PASS，`candidate271`：`armv7-runtime` `77e31bf4262359cc333ed6318f3e044f554236d411d914007885b02da0d91a37` / `alumina-mcp` `531accf3cb44acd5a27ae5589d77ee16484f0cbc768fb98377c6b00c70150cae`；证据见 `work/perf-opt/item07-location/REPORT.md`、`SHA256SUMS`（35/35）、`cargo-test-item07.log`（440 passed / 0 failed）、`ui/01..04.png`、`headless-e2e/result.json`（`all_passed: true`）、`iphone_loc_probe.log`、`ipod5_loc_probe.log` 及 `01..13.png` / `ipod_01..03.png`。已验证 `iPhone4,1` 与 `iPod5,1` 真实 `locationd` PID/4 服务/MIG 回执、系统权限拒绝/设置允许/设置撤销、北京→东京切换、GPX 四航点、信号丢失与恢复、Wi-Fi/基带耦合、Maps 授权与状态栏/追踪箭头、Profile 隔离与零卷改动。保留限制：iOS 5 实时回放未测；开启 `--baseband-emulation` 的 `cl_type=5` 蜂窝定位实机回调未测；iOS 6 Maps 瓦片与 2012 Yahoo Weather 远端服务已下线。）

### 08 · 多实例运行

支持不同机型、同机型不同系统，以及同身份独立测试环境并行运行。每个实例可独立开窗或无头运行，列表显示机型、系统、Profile、实例名和状态。

- 系统镜像仅共享只读数据。兼容的 AOT/JIT 缓存可共享读取，隔离写入。禁止两个实例同时写同一卷，提供创建副本入口。
- 独立管理 SSH 端口、MCP 控制通道、USB 路由、调试端口、日志和输入焦点。停止、重启、崩溃恢复只影响目标实例。
- 前台交互优先，后台并发量随实际 CPU 和内存余量调整。记录单实例与并行运行的总内存、CPU、完成时间和前台延迟。

- [x] **验收** 至少两个实例并行执行不同任务，验证同卷冲突、独立保存、端口分配、定向输入、单实例退出和异常恢复。比较串行与并行耗时，披露资源增长和前台退化。（2027-01-01 独立审计 PASS，`candidate272`：`armv7-runtime` `eac926dc6f6af298ea86a6b380980dff794ca5d97b8f6931f2384add95569de6` / `alumina-mcp` `d145d72b622a497ff1c67e5ed984e11399f5d9ece5810f420b674ed34b824c58`；证据见 `work/perf-opt/item08-multi-instance/REPORT.md`、`SHA256SUMS`（58/58）、`cargo-test-item08.log`（448 passed / 0 failed / 5 ignored）、`ui/01..04.png`、`e2e-results.json`（5/5 PASS，含同卷冲突与持锁者提示、复制卷、端口/活体 socket 冲突不劫持、单 MCP 双设备定向输入/截屏/停启与 SIGKILL 崩溃恢复、同设备不同 iOS 并行、单实例 vs 串行 `138.63s` vs 并行 `77.60s` 1.79× 与峰值 RSS 1.93× / 前台退化实测）。保留边界：未开多个可见窗口、未测 3+ 实例/低内存宿主、未用真实 Donor 卷多开、双 `usbmuxd` 真实 `libimobiledevice` 流量未复跑。）

## P2 · 后续蜂窝能力

### 09 · 蜂窝数据网络

支持蜂窝数据连接和断开、网络注册、数据漫游、Wi-Fi 切换，以及 2G、3G、4G 的带宽和延迟模拟。为未来 iPhone 3G、3GS 适配验证关闭 Wi-Fi 后的蜂窝路径。两款真机均支持 Wi-Fi。

- [x] **验收** 关闭 Wi-Fi，用 Safari 和测试应用实际收发数据并核对流量路径。关闭蜂窝数据后请求按预期失败，重连后恢复。记录切换、漫游和不同网络条件的实测表现。（2027-01-01 独立审计 PASS，`candidate273`：`armv7-runtime` `d1fde9e48a6ccb1aeedb13d97909b56c1e4068e05138e708700281eb408fd978` / `alumina-mcp` `4046ad88e1dd10e1742f1a292ce99f919007260b7a120af2a22c96ce694230ac`；证据见 `work/perf-opt/item09-cellular-data/REPORT.md`、`SHA256SUMS`（20/20）、`cargo-test-item09.log`（456 passed / 0 failed / 5 ignored）、`ui/01..04.png`、`headless-e2e/results.json`（7/7 PASS）、`server_hits.json`、`01_boot_setup_3g_no_wifi.png`–`04_iphone5_lte_boot.png`。已验证 Wi-Fi 关闭下 `pdp_ip0`（`10.64.0.2`）双向真实 HTTP GET/POST、真实 `MobileSafari` 渲染与全程 Wi-Fi 零字节计数、蜂窝断连 `ENETUNREACH` 与重连、漫游与 APN 校验、Wi-Fi ↔ 蜂窝切换、2G/3G/4G 宿主机墙钟吞吐/时延单调排序、双实例并跑隔离及 `locationd` 4/4 无基带复位。保留边界：本次为宿主机局域网 HTTP 测试而非公网实测；`SCNetworkReachabilityFlags` 的 `IsWWAN` 位未置位（返回 `0x3`）；2G/3G/4G 各制式采用不同负载大小且含单次 SSH 启动开销，不可视为同负载纯链路性能；未来 iPhone 3G/3GS 硬件本身尚未接入。）

### 10 · 本地语音、短信与实例间通信

先模拟呼入、呼出、接听、拒接、挂断、忙线、未接、计时和通话记录，再验证本地语音流及短信收发。范围限模拟实例间通信。

- [x] **验收** 两个实例互拨，核对双向音频、双方状态、时长和记录。双向收发短信并核对内容与顺序，验证拒接、忙线、断网和单方退出。（2027-01-01 独立审计 PASS，`candidate274`：`armv7-runtime` `c5cc9761044ed2b1b8b55e61ce2a3a16fbb8dbbb3a654f9ec88c2ea451146b9d` / `alumina-mcp` `7e460828254df4dbfebe508fe46ef95995485faa884d86edb387b91c4f293338`；证据见 `work/perf-opt/item10-voice-sms/REPORT.md`、`SHA256SUMS`（19/19）、`cargo-test-item10.log`（462 passed / 0 failed / 5 ignored）、`ui/01..04.png`、`headless-e2e/results.json`（6/6 PASS）、`headless-e2e/01_b_incoming_ringing.png`–`04_b_messages_app.png` 及装后冒烟 `post-install-smoke/smoke-result.json`。已验证仅限本地模拟实例间通信、蜂窝数据关闭（`ENETUNREACH`）下语音/短信解耦可用、Guest `CTCallDial` 发起 QMI 呼出、双端 `CTCallCenter` 来电/接通状态与实时计时界面、双向 440/880 Hz 合成 PCM 与静音/取消静音能量检验、双端 `/var/wireless/Library/CallHistory/call_history.db` 落盘、拒接/未接/第 3 实例忙线/断网阻断恢复/对端退出 EOF、双端 `/var/mobile/Library/SMS/sms.db` 与 `Messages.app` ASCII/中文 UCS-2 保序送达、`locationd` 4/4 无基带恢复及已安装包装后冒烟。保留边界：未授权 CLI 调用 `CTMessageCenter` 发送 MO SMS 返回 `0`（当前双向短信由本地总线注入 QMI MT 事件并真实落盘 `sms.db`/`Messages.app`，未宣称原生第三方 MO 权限已实现）；运行中动态关闭蜂窝数据阻断 `pdp_ip0` 但不主动刷新状态栏旧 `3G` 图标；未测其他机型矩阵，且语音流为本地总线 8 kHz 合成 PCM 未接入宿主音频硬件。）

## 交接与证据

每次只交接下一项。记录所用提交或候选包哈希、机型和系统、复现步骤、修复前后证据、失败样本、未测范围与审计结论。对外文档不写真实设备标识。使用隔离卷和后台验证，不抢占用户鼠标、键盘或窗口焦点。需要验证宿主界面时优先使用离屏渲染。无法取得的证据标为未测。遵守仓库空间规则，当前测试产物硬上限为 120 GB。
