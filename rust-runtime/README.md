# Alumina 0.4.5

解压整个安装包，保留可执行文件旁的资源。macOS 预览首次启动会从 Apple 下载 iPhone 4s 的 iOS 5.0（9A334）恢复固件（835 MB）。窗口中的进度条显示下载、校验和安装阶段。已知总量的阶段按实际处理的字节显示百分比，展开和挂载系统卷时显示当前操作。首次安装请预留 5 GB，完成后本地系统数据约占 1.37 GB。下载中断后按 **Run** 可重试。安装完成后，SpringBoard 可以离线启动并绘制锁屏和桌面。用鼠标拖动锁屏底部的滑块解锁。窗口中的 **Home** 和 **Sleep / Wake** 按钮向来宾发送按键事件，可以在同一窗口查看运行日志。

macOS 窗口默认以 **Fit** 模式自适应当前窗口高度，画面比例随所选机型自动切换（3.5 寸 `640 × 960` 或 4 寸 `640 × 1136`）。也可在工具栏选择 `50%`、`75%`、`100%` 固定比例或拖拽分割线自由调整。

| 平台 | 启动入口 | 窗口与来宾图形 |
| --- | --- | --- |
| macOS Apple Silicon | `Alumina.app` | egui、miniquad、系统 CGL |
| Linux x86-64 | `./armv7-runtime` | egui、miniquad、X11；系统提供 EGL 和 GLES2 |
| Windows x64 | `armv7-runtime.exe` | Win32 控件、随包的 ANGLE |

## 核心与系统包

Rust 核心用 Icicle 解释 ARM/Thumb 指令，由 Cranelift 生成宿主机器码。Darwin 兼容层实现来宾使用的 BSD 系统调用、Mach 消息、IOKit 设备和图形接口。macOS ARM64 预览包随附 369,004 组 ARM 和 Thumb 基本块的预编译机器码，覆盖实测的启动、解锁和内置应用路径。运行时核对来宾指令字节、地址、解码上下文与执行权限，用各进程自己的基本块编号恢复异常和中途退出。未命中预编译记录的代码仍可由 Icicle 翻译。每个进程保留自己的寄存器、内存映射和文件描述符。

macOS 首次安装会校验 IPSW 的 SHA-256，从恢复卷读取系统文件和 dyld 共享缓存，并验证生成的系统数据。后续启动复用 `~/Library/Application Support/Alumina/systems/`。`--pack` 也可以直接读取原版压缩系统包。显式指定 `--pack` 时优先使用该目录。来宾通过虚拟文件系统访问该系统包，创建与修改的文件保存在本次运行的内存中。停止来宾后，选择 `/Developer/host/hello_dyn` 并按 **Run**，可在日志中看到 `sqrt(2)=1.414214` 和退出码 7。

## 内置应用

相机默认显示虚拟传感器的红、绿、蓝、黄校准条。可以用 `--camera-frame FILE` 选择一帧自己的 Y4M 图像。输入使用全范围 BT.601、8 位、居中采样的 4:2:0，支持 `C420` 或 `C420jpeg`，宽高均为偶数。原版媒体服务将画面旋转到竖屏，SpringBoard 在预览上合成相机控件。这条路径只读取所选文件。

macOS 版默认让来宾通过 Mac 的网络连接发出 TCP 和 UDP 请求。Safari 使用来宾自己的 DNS 解析器和 WebKit 加载网页。iOS 5 地图可以打开，实测画面显示网格，在线地图瓦片尚未验证成功。

macOS 窗口的 **Network** 菜单显示 Wi-Fi 来源、当前连接和信号强度。已有定位授权时，附近的 SSID 和当前连接取自 Mac。可通过 **Use Mac Wi-Fi names…** 请求授权。未授权时，iOS 设置中会看到模拟网络 `ARMv7 Wi-Fi`。扫描最多每分钟更新一次，来宾使用 Mac 当前的网络连接传输数据。 点按来宾「设置」中当前 Wi-Fi 旁的蓝色箭头，可查看模拟网卡的 IPv4 地址、子网掩码、路由和 DNS。

macOS 预览在来宾「设置 → 通用 → 蓝牙」提供虚拟控制器。开关状态由当前运行的模拟设备共享，原版设置页可以发起设备搜索。虚拟环境中的附近设备列表为空。关闭蓝牙会取消当前搜索，下次启动模拟器时恢复为关闭。该控制器独立于 Mac 的蓝牙硬件。

状态栏的 `SimNet` 表示虚拟蜂窝注册，信号格也由来宾绘制。蜂窝模拟覆盖注册状态，不提供电话、短信或真实的移动数据订阅。

## iOS 5 检查点

当 `fairplayd` 查询发送进程的权限时，`AppleMobileFileIntegrity` 会用 Mach 审计令牌中的进程编号和映像版本定位发件方。运行时在装载程序时校验整个可执行文件的 SHA-256，并从匹配的映像读取原始权限字典。索引来自 iPhone4,1 的 9A334 完整恢复卷，涵盖 209 个有嵌入签名的 ARM 可执行文件，其中 115 个声明了权限。

## 构建与验证

以下命令在私有源码包根目录执行。首次构建需要 Cargo 获取锁文件指定的依赖和宿主的原生链接器。Icicle 上游提交为 `ef9019a6673df43198d6af543f571c1dadd85296`，项目内的 Rust 和 ARM 语言定义包含本版本的修改。

```sh
cargo test --release --locked --manifest-path rust-runtime/Cargo.toml
python3 rust-runtime/tools/run-local.py
```

在 macOS 上，开发启动入口将签名应用安装到 `~/Applications/Alumina.app`，后续从这个位置更新和启动。已有候选包可用 `python3 rust-runtime/tools/run-local.py --install-app "/path/to/Alumina.app"` 安装，再打开 `~/Applications/Alumina.app`。

命令行支持 `--pack DIRECTORY`、`--run /guest/program`、`--interp`、`--limit INSTRUCTIONS` 和 `--ui-smoke`。例如，`--run /Developer/host/gles2` 会链接来宾着色器、绘制三角形并检查 RGBA 读回。设置 `ARMV7_TRACE=1` 可输出系统调用轨迹。`--check-display REFERENCE_DIR EVIDENCE_DIR` 在无窗口模式下启动系统，等待锁屏、自然息屏、Home 唤醒和滑动后的桌面，并保存匹配的帧。私有源码包的 `qa/` 提供锁屏、桌面、设置、Safari 书签、桌面第二页和工具文件夹六幅参考图。

在当前平台执行 `python3 rust-runtime/tools/build-host.py` 可生成 `dist/` 下的本机应用。macOS 打包时读取 `ARMV7_MACOS_SIGNING_IDENTITY` 或 `~/Library/Application Support/Alumina/signing-identity` 中的证书指纹。后续构建使用同一 Apple 签名身份和 Bundle ID，以便系统沿用本地网络授权。Windows 私有源码包的 `graphics/windows` 提供所需 DLL 和许可文件，自备 ANGLE 时可用 `--angle-dir PATH` 指定位置。打包已有的可执行文件请使用 `python3 rust-runtime/tools/package.py --help` 查看参数。

源码包随附编译器可读的指令记录。`build-host.py` 使用目标平台上的运行时生成宿主机器码并重新链接。记录新的启动路径时，设置 `ARMV7_TRAIN_LIFTS` 为一个尚不存在的文件，再运行完整的显示验收。用 `python3 rust-runtime/tools/build-startup-hints.py RECORDING` 重建记录，然后重新构建应用。

## 无卡离线基带

在项目根目录运行 `python3 rust-runtime/tools/run-local.py --offline-baseband`。安装包从可执行文件启动时也可加 `--offline-baseband`。macOS 使用 `open ~/Applications/Alumina.app --args --offline-baseband`，Linux 使用 `./armv7-runtime --offline-baseband`，Windows 使用 `.\armv7-runtime.exe --offline-baseband`。macOS 默认显示虚拟运营商。

开关适用于随包的 iPhone4,1 iOS 5.0（9A334）。虚拟 USB 接口通过 QMI 向原版 CommCenter 提供固件修订和空卡槽状态。lockdownd 报告 `BasebandVersion=1.0.11`、`SIMStatus=kCTSIMSupportSIMStatusNotInserted` 和 `BasebandStatus=BBRejectedTicket`。此模式仅支持离线查询。

## 界面选项

macOS 安装包的窗口顶栏提供 **Device** 面板，以上能力均可在界面中设置，不依赖命令行参数。

- **iOS 版本**：下拉列表包含 5.0、5.1.1、6.0 和 6.1.3。
- **Offline baseband**：随包的 iPhone 4s 无卡基带。iOS 6 默认开启，iOS 5 默认关闭。
- **Device identity**：真机出厂属性的 JSON 文件，面板显示序列号和由此推导的 UDID。
- **Activation record**：该真机导出的激活记录，可选 `Lockdown` 文件夹、`activation_records` 文件夹或单个 `activation_record.plist`。面板核对记录是否属于当前身份，属于其它设备时拒绝启动。记录只在数据卷首次创建时写入，更换记录前需要先擦除数据卷。
- **Data volume**：显示已保存的数据卷大小，可二次确认后擦除。

这些选择保存在 `~/Library/Application Support/Alumina/settings.json`。命令行 `--device MODEL`、`--ios VERSION`、`--offline-baseband` 以及环境变量 `ALUMINA_DEVICE_IDENTITY`、`ALUMINA_ACTIVATION_RECORDS` 继续可用，供无窗口验收使用。`--offline-baseband` 强制开启基带；界面未设置身份或记录时才读取对应环境变量。
