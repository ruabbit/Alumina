<p align="center">
  <img src="docs/images/logo.png" width="144" height="144" alt="Alumina 图标">
</p>

<h1 align="center">Alumina</h1>

<p align="center">
  <strong>面向经典 32 位 iOS 的 ARMv7 / ARMv7s 二进制翻译与 Darwin 用户态兼容层。</strong>
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

---

Alumina 在桌面端直接从 `/sbin/launchd` 启动原版 32 位 iOS 用户态系统。项目结合 **Icicle**（ARM / Thumb / ARMv7s 解码与提升）、**Cranelift** JIT 即时编译、Rust 实现的 Darwin / Mach / BSD / IOKit 兼容运行时以及 OpenGL ES 2.0 渲染后端，在桌面环境中流畅运行 SpringBoard 与经典 iOS 4–6 原生应用。

<p align="center">
  <img src="docs/images/ios6-iphone5-home.png" width="186" alt="Alumina 中运行的 iPhone 5（iOS 6.1.3）4 寸桌面">
  <img src="docs/images/ios6-iphone5-settings.png" width="186" alt="iPhone 5（iOS 6.1.3）设置页显示模拟 Wi-Fi 与运营商">
  <img src="docs/images/ios6-ipod5-home.png" width="186" alt="iPod touch 5（iOS 6.1.3）4 寸桌面">
  <img src="docs/images/ios5-iphone4-home.png" width="210" alt="iPhone 4（iOS 5.1.1）经典水滴桌面">
</p>

## 核心特性

- **多机型 32 位 iOS 覆盖**：支持 **iPhone 4**（`iPhone3,1` / `3,2` / `3,3`）、**iPhone 4s**（`iPhone4,1`）、**iPhone 5**（`iPhone5,1` / `5,2`）、**iPod touch 4**（`iPod4,1`）与 **iPod touch 5**（`iPod5,1`），完整适配 **3.5 寸（`640×960`）** 与 **4 寸（`640×1136`）** Retina 屏幕。
- **ARMv7 / ARMv7s JIT 与持久化缓存**：支持 ARM、Thumb-2、NEON 与 Apple Swift（`ARMv7s`）指令集翻译，提供按固件隔离的磁盘 JIT 缓存、跨固件只读回退共享池以及离线预编译加速。
- **虚拟配置与免激活（Hactivation）**：默认使用虚拟设备身份开箱即用，无需真机记录即可完整走通激活引导进入桌面；同时也支持导入真机出厂身份与激活记录，每个设备档案均拥有独立隔离的用户数据卷。
- **可选离线基带模拟**：支持通过 `--offline-baseband` 或界面 **Device** 面板按需启用各机型对应的离线基带协议栈——Infineon ICE3（`iPhone3,1`/`3,2`）、Qualcomm Phoenix（`iPhone3,3`）、Qualcomm Trek（`iPhone4,1`）与 Qualcomm MDM9615（`iPhone5,1`/`5,2`），覆盖运营商注册、信号格显示与 `CommCenter` / `locationd` 协作（默认关闭）。
- **原生 macOS 桌面工作台**：窗口默认 **Fit** 自适应 3.5 寸与 4 寸屏占比并随窗口高度实时缩放，支持触控板双指滚动/双指缩放旋转、宿主 Wi-Fi 桥接、虚拟蓝牙控制器、实时性能监控条与自动折叠噪音日志的来宾控制台。

## 支持机型与固件矩阵

以下所有在界面中提供的机型与系统版本均已在 Apple Silicon macOS 上通过首启、重启与内置应用验收：

| 机型 | 标识符 | 屏幕规格 | 支持的 iOS 版本 | 可选离线基带 |
| --- | --- | --- | --- | --- |
| **iPhone 4 (GSM)** | `iPhone3,1` (`N90AP`) | 3.5 寸 `640×960` | 5.0 (`9A334`)、5.1.1 (`9B206`)、6.0 (`10A403`)、6.1.3 (`10B329`) | ICE3 (AT / DLCI) |
| **iPhone 4 (GSM Rev A)** | `iPhone3,2` (`N90bAP`) | 3.5 寸 `640×960` | 6.0 (`10A403`)、6.1.3 (`10B329`) | ICE3 (AT / DLCI) |
| **iPhone 4 (CDMA)** | `iPhone3,3` (`N92AP`) | 3.5 寸 `640×960` | 5.0 (`9A334`)、5.1.1 (`9B206`)、6.0 (`10A403`)、6.1.3 (`10B329`) | Phoenix (QMI / MUX) |
| **iPhone 4s** | `iPhone4,1` (`N94AP`) | 3.5 寸 `640×960` | 5.0 (`9A334`)、5.1.1 (`9B206`)、6.0 (`10A403`)、6.1.3 (`10B329`) | Trek (DLOAD / Sahara / QMI) |
| **iPhone 5 (GSM)** | `iPhone5,1` (`N41AP`) | 4.0 寸 `640×1136` | 6.0 (`10A405`)、6.1.3 (`10B329`) | MDM9615 (HSIC / QMI) |
| **iPhone 5 (Global)** | `iPhone5,2` (`N42AP`) | 4.0 寸 `640×1136` | 6.0 (`10A405`)、6.1.3 (`10B329`) | MDM9615 (HSIC / QMI) |
| **iPod touch 4** | `iPod4,1` (`N81AP`) | 3.5 寸 `640×960` | 4.1 (`8B118`)、4.3.5 (`8L1`)、5.0 (`9A334`)、5.1.1 (`9B206`)、6.0 (`10A403`)、6.1.3 (`10B329`) | — |
| **iPod touch 5** | `iPod5,1` (`N78AP`) | 4.0 寸 `640×1136` | 6.0 (`10A406`)、6.1.3 (`10B329`) | — |

> **平台说明**：当前主要在 Apple Silicon macOS（`aarch64-apple-darwin`）持续开发与验收；仓库内同时保留 Linux（`x86_64`）与 Windows（`x64`，基于 ANGLE）移植。来宾应用可通过宿主网络发起 TCP/UDP 连接，但经典 Apple 线上服务受限于原始客户端 TLS 版本与上游服务端可用性。

## macOS 快速开始

### 环境要求

- Apple Silicon Mac
- Rust 工具链（`cargo`）
- Python 3.11 及以上
- Xcode Command Line Tools
- Apple 签发的代码签名证书（可通过 `security find-identity -v -p codesigning` 查看）

### 构建并启动

将 `ARMV7_MACOS_SIGNING_IDENTITY` 设为你的证书指纹（或写入 `~/Library/Application Support/Alumina/signing-identity`），在仓库根目录执行：

```sh
python3 rust-runtime/tools/run-local.py
```

脚本会自动编译、签名并安装到 `~/Applications/Alumina.app`，随后启动桌面端：

1. 在顶部工具栏选择目标 **机型** 与 **iOS 版本**，点击 **Run**。
2. 首次启动某一目标固件时，Alumina 会从 Apple 官方源下载对应 IPSW、校验 SHA-256、解包根文件系统并缓存到 `~/Library/Application Support/Alumina/systems/`。每个新固件提取期间建议预留约 5 GB 可用磁盘空间。
3. 后续启动直接复用已准备好的系统镜像、独立用户数据卷与热 JIT 缓存。

### 桌面端操作

- **触控与手势**：鼠标左键点击/拖拽模拟触摸；触控板双指滚动列表与主屏；照片和地图支持双指缩放与旋转。
- **硬件按键**：工具栏的 **Home** 与 **Lock** 按钮对应发送实体键事件。
- **画面缩放**：默认 **Fit** 模式（自动匹配当前窗口高度，3.5 寸与 4 寸屏均完整展示无裁切），也可切换 **50% / 75% / 100%** 固定比例或拖拽中线自由调整。
- **Device 面板**：管理多个虚拟或真机档案、切换或擦除独立用户卷、开关 **Offline baseband**、从 USB 连接的已越狱/SSHRD 设备只读导出身份与激活记录，或离线预编译 JIT 缓存。
- **Wi-Fi 面板**：桥接 Mac 网络连接；授予位置权限后可展示附近真实 Wi-Fi 名称，未授权时默认使用模拟网络 `ARMv7 Wi-Fi`。

## 工作原理与源码入口

SpringBoard、系统守护进程与内置应用均以未修改的原版 32 位 ARM Mach-O 二进制运行，直接加载固件自带的系统框架与 `dyld` 共享缓存：

| 模块 | 主要入口 |
| --- | --- |
| **CPU 与 JIT 翻译** | `rust-runtime/vendor/icicle-vm/`、`rust-runtime/vendor/icicle-jit/`、[armv7s.rs](rust-runtime/src/armv7s.rs)、[startup.rs](rust-runtime/src/startup.rs)、[aot.rs](rust-runtime/src/aot.rs) |
| **Mach / BSD / 加载器** | [mach.rs](rust-runtime/src/mach.rs)、[kernel.rs](rust-runtime/src/kernel.rs)、[macho.rs](rust-runtime/src/macho.rs)、[threads.rs](rust-runtime/src/threads.rs) |
| **IOKit 与图形渲染** | [iokit.rs](rust-runtime/src/iokit.rs)、[io_service.rs](rust-runtime/src/io_service.rs)、[display.rs](rust-runtime/src/display.rs)、[gli/](rust-runtime/src/gli/) |
| **离线基带模拟** | [modem_usb.rs](rust-runtime/src/modem_usb.rs)、[modem_ice3.rs](rust-runtime/src/modem_ice3.rs)、[modem_phoenix.rs](rust-runtime/src/modem_phoenix.rs)、[modem_mdm9615.rs](rust-runtime/src/modem_mdm9615.rs)、[modem_h5.rs](rust-runtime/src/modem_h5.rs) |
| **固件、档案与桌面界面** | [firmware.rs](rust-runtime/src/firmware.rs)、[pack.rs](rust-runtime/src/pack.rs)、[profiles.rs](rust-runtime/src/profiles.rs)、[hactivate.rs](rust-runtime/src/hactivate.rs)、[ui.rs](rust-runtime/src/ui.rs)、[guest-input.m](rust-runtime/macos/guest-input.m) |

## 开发与测试

在仓库根目录运行全量 Release 单元测试：

```sh
python3 rust-runtime/tools/stop-macos-runtime.py
cargo test --release --locked --manifest-path rust-runtime/Cargo.toml
```

打包独立的已签名 macOS 应用并安装到本机：

```sh
python3 rust-runtime/tools/build-host.py --output dist
python3 rust-runtime/tools/run-local.py --install-app dist/Alumina-0.4.5-macos-arm64/Alumina.app
```

反馈兼容性问题时，请附上目标机型、iOS 版本与构建号、宿主系统与架构、复现步骤以及相关的来宾控制台日志。
