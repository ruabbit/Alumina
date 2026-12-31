# Alumina 四阶段演进与验收规划（P1 性能突破 · P2 开发联通 · P3 AI MCP · P4 生态扩展）

> 制定日期：2026-12-31
> 基线版本：`candidate242` / `main@f39789c`（安装包 SHA-256 `2b6f8439b35346c2298d7cf829524bdae0f370e76b8b444428f03e8724e5b9db`）
> 独立基线审计证据：`work/perf-opt/first-use/audit242-1231/README.md`（本地工作目录只读保留，不入库）

---

## 一、全局验收约定与纪律（适用于 P1–P4 全阶段）

1. **逐阶段独立审计门控**
   - 严格单线推进（P1 → P2 → P3 → P4），每阶段结束或遇阻塞时，向独立审计流程提交完整验收报告；
   - **必须等待审计会话明确复核通过（PASS）后方可转入下一阶段**；若未通过，先修复并复测直至通过。
2. **每阶段必备交付清单**
   - 原始目标逐项达成表（明确区分**已实测事实**与**前期预测/假设**）；
   - 代码差异摘要（`git diff --stat` 与关键改动路径）；
   - 最终安装包二进制 SHA-256 与 `codesign --verify --strict --deep` 结果；
   - 完整复现命令、缓存身份（`ARMV7_COMPILER_BUILD` / `NAT2` 身份与大小）与固定工作量说明；
   - 全部样本路径（**包含全部失败样本、负结果、回退记录**，严禁挑选最佳样本）；
   - 原始日志、CSV/JSON 统计与截图路径；
   - 已知剩余问题与风险说明。
3. **测试与保真红线**
   - 严禁通过跳过 guest 真实工作、篡改 guest 时钟模型或帧统计口径、牺牲后台/系统服务来制造虚假提速；
   - 宿主 UI 指标与 guest 内部执行指标分离验证；
   - 全程仅在隔离副本（独立临时 `HOME` / 克隆卷与克隆缓存）中运行测试，严禁触碰用户真实数据卷，严禁覆盖 `audit242-1231/`；
   - 严格遵守仓库磁盘预算（`work/` 60 GB 目标 / 120 GB 硬上限，每轮清理前核对占用与进程，禁止 `pkill -f`）。

---

## 二、基线实测事实（`audit242-1231`，`candidate242` 安装包）

以下均为 `audit242-1231` 同源克隆卷 + 同源预编译缓存（`iPod5,1 6.1.3 / 10B329`，断外网）两次独立复测（A / B 均为基线重复）实测结果：

- **六场景总吞吐**：1295.42 / 1342.01 百万条 guest 指令，忙碌 20.297 / 21.233 s，净 VM 15.653 / 16.397 s（VM 占 ~77%）；
  - 忙碌 MIPS：**63.82 / 63.20 MIPS**；
  - 净 VM MIPS：**82.76 / 81.84 MIPS**（单 guest CPU 全进程汇总，未绑核，不等同宿主指令吞吐或动画 FPS）。
- **静态机器码特征（`native.txt`）**：`NAT2` 共 1,695,817 有效槽（2.49 GB），相邻偏移中位数 992 B / P90 2976 B / P99 6768 B；固定种子 242 均匀抽样 2048 槽的 765,416 条 AArch64 解码指令中，load/store 442,458 条（57.8%）、以 `SP/X29` 为基址 350,683 条（45.8%）。*注：为未按热点加权的静态抽样，不可直接推演动态收益，须先动态实测。*
- **分场景瓶颈**：
  - `unlock`：两轮均出现 17 个无新帧忙碌窗口（合计 3821 / 3808 ms），`MobileMail` + `assetsd` 占 1760 / 1605 ms；
  - `spotlight`：无新帧忙碌窗口中 `SpringBoard` 占 1741 / 1319 ms（前台为主）；
  - `address`：无新帧忙碌窗口中 `MobileSafari` 占 1312 / 1248 ms（前台为主），同步编译 5 次均集中在此；
  - `safari`：两轮均出现 22 条 >100 ms 忙碌记录；
  - `restore` 849 / 900 ms，`lift` 222 / 221 ms，`jit compile+link` 22.81 / 24.76 ms，`switch+loop` 1975 / 2113 ms。
- **尚未证明项（待 P1 实测验证）**：`candidate242` 尚未证明可稳定达到 60 FPS，也尚未证明优化后可达到 1.8–3 倍提速。

---

## 三、四阶段详细规划

### Phase 1（P1）：单核 MIPS 与首用流畅度突破（性能至上，当前阶段）

#### 1.1 原始目标与量化承诺（区分目标/预测与事实）
- **核心目标**：在不牺牲正确性与保真度的前提下，利用多核后台编译与高质量代码生成（以及合理的调度策略），显著提升单核净 VM MIPS、忙碌 MIPS，并压低真实“输入到有效画面”延迟与帧间隔长尾。
- **前期预测（仅作方向假设，须以实测为准，不作先验承诺）**：此前估算结合 `opt_level="speed"` + `backtracking` + `optimize_block` + Superblock 块链可望带来 1.8x–3x 级 VM 提速；实际收益以 P1 实测交替对照为准，任何负收益或高风险项按单变量实测结果取舍或回退。

#### 1.2 执行步骤（先量准、再优化、逐项对照）
1. **阶段 1A — 定量诊断测量（先测再改）**
   - **热点动态分派计数**：测量六场景真实执行中 `jit_hit` / 总 JIT 块调用次数、平均每块执行 guest 指令数、跨块返回 Rust 循环的分派占比、热点 PC / 热点块 Top-K 集中度（确认 80%/95% 动态指令覆盖多少个块）。
   - **寄存器分配与 Cranelift 优化实测**：在相同热块集合上定量对照 `opt_level="none" + single_pass` vs `opt_level="speed" + backtracking`（及 `optimize_block: false vs true`、块链 Superblock）的：① 代码体积与栈溢出（`SP/X29` ld/st）变化；② 单块/批编译耗时；③ 真实动态 `vmMIPS` 与 `busyMIPS` 变化。
   - **后台调度画像**：针对 `unlock` 阶段 `MobileMail` + `assetsd` 占用 1.76 / 1.61 s 停顿窗口，核查其在用户交互/解锁动画期间为何抢占前台，确认是否可在**不跳过任务、不牺牲服务**的前提下，仅在交互动画窗口内让前台 UI 线程优先、后台非阻塞任务顺延至动画完成后继续跑完。
   - **输入到有效画面 & 有效帧间隔指标**：独立统计从每个输入事件发出到首帧像素真正变化、再到画面稳定/可交互的墙钟延迟，以及真实动画期间（剔除静态无变化页面干扰）的有效帧间隔分布（p50/p90/p95/p99/max），与原有 `metrics.csv` / `stalls.txt` 并行输出。
2. **阶段 1B — 按测量结果逐项实施优化**
   - 候选方向（逐项独立验证、负结果立即回退）：
     - **多核 Tier-1 后台优化 JIT**：升级 `AsyncCompilePool`（多核 worker），对热点块/热函数异步以 `opt_level="speed"` + `backtracking` 寄存器分配重编并原子替换；评估同步预编译热集（或磁盘缓存持久化 Tier-1）。
     - **P-code 块级优化（`optimize_block`）**：验证死标志计算消除与 ARM/Thumb 语义安全性（含异常/中断/信号恢复）。
     - **Superblock / 页内块链（Block Chaining）**：对同页直接跳转/循环合并编译为单个原生函数，消除块间返回 Rust 主循环的间接分派与 `lookup_fast` 开销（确保 fuel 检查与精确异常/信号语义严格等价）。
     - **热点指令/内存路径与前台调度精调**：根据 1A 诊断结果决定是否改进 TLB/访存生成及 `unlock` 期间前台优先调度（绝不跳过或丢弃后台任务）。
3. **阶段 1C — P1 严格验收验证**
   - **同条件交替 3v3 对照**：使用最终打包签名的 `candidate242` 安装包（基线）与 P1 最终打包签名候选包，严格按 **`B1, P1, B2, P2, B3, P3`** 交替各跑至少 3 轮（保留全部样本含失败样本），固定相同隔离卷、断外网、统一口径；
   - **分场景完整报告**：`unlock-abort` / `unlock` / `spotlight` / `back` / `safari` / `address` 及 `total` 的 `busyMIPS`、`vmMIPS`、绝对耗时（`busy`/`vm`/`swloop`/`restore`/`lift`/`jit`）、输入到有效画面延迟、有效帧间隔尾部、停顿窗口明细、进程峰值内存（RSS）、热编译线程 CPU/缓存体积；
   - **正确性与多机型回归**：全量 `cargo test --release --locked` 0 failed；`iPhone4,1 6.1.3 donor`、`iPod5,1 6.1.3 default (EXTRA_MAPS=1)`、`iPhone3,1 5.1.1 flag` 首启+重启全绿，目视核验截图；宿主 UI 与 guest 指标分验。

---

### Phase 2（P2）：OpenSSH + PTY + Host→Guest 端口转发 + App 开发安装

- **原始目标**：参考 `Legacy-iOS-Kit` 越狱包，在不改动只读规范 `system.raw` 的前提下，让本机能够通过 SSH 直连 Alumina 内的 iOS，并支持开发者快速安装、运行与排查自研 ARMv7 `.app`/`.ipa`。
- **核心交付**：
  1. `host_net.rs` / `inet.rs` 新增 Host→Guest 入站 TCP 端口转发桥（如 `127.0.0.1:2222 -> guest:22`）；
  2. `files.rs` / `syscalls.rs` 新增内存 PTY（`/dev/ptmx` + `/dev/ttysXXX`、`TIOCPTY*`、`TIOCGWINSZ`/`TIOCSWINSZ`）；
  3. 独立可写开发 Overlay（不污染规范只读 `system.raw`）集成 OpenSSH（基于 `Legacy-iOS-Kit/resources/jailbreak/openssh.tar.gz` + `openssl.tar.gz` 或轻量替代，宿主预生成 host key 与公钥，`/System/Library/LaunchDaemons` 常驻启动）；
  4. 宿主直装 `.app`/`.ipa` 命令行入口与 `uicache`/`installd` 刷新。
- **端到端验收**：本机 `ssh -p 2222 root@127.0.0.1` 非交互命令 + 交互式 PTY shell + `scp`/`sftp` 文件传输实测通过；示例 ARMv7 App 安装、桌面出现图标、启动运行与日志可见；默认非开发模式零回归。

---

### Phase 3（P3）：AI 控制闭环（`--control-socket` + `alumina-mcp`）

- **原始目标**：为 AI 提供标准 MCP 工具接口，让 AI 能像操作真机/模拟器一样操控 Alumina（看屏、点击、滑动、输入、装包、执行命令、读取日志与性能快照），且支持同时挂载于可见 GUI 窗口与 headless 实例。
- **核心交付**：
  1. `armv7-runtime` 新增 `--control-socket <unix.sock>`（JSON-RPC over Unix socket，统一支持 GUI 与 headless）；
  2. `alumina-mcp` 标准 stdio MCP Server：覆盖生命周期管理（`boot/stop/reboot/status`）、视觉与输入（`screenshot/tap/long_press/swipe/type_text/button`）、开发运维（`install_app/launch_app/exec/push_file/pull_file/logs/perf_snapshot`）。
- **端到端验收**：真实 MCP 客户端/脚本端到端调用全工具集完成“启动 → 截图 → 解锁 → 装包/开应用 → 执行命令 → 拉日志与性能快照 → 退出”，同时验证有头窗口与无头模式。

---

### Phase 4（P4）：USB 协议桥接、可选 Cydia 与 LLDB 调试桩

- **原始目标**：按需补齐完整 iOS 6 开发调试生态。
- **核心交付**：
  1. 用户态虚拟 `usbmuxd`（支持 `USBMUXD_SOCKET_ADDRESS`，桥接 guest 原生 `lockdownd:62078` 与任意端口，端到端验证 `ideviceinfo` / `iproxy` / `ideviceinstaller`）；
  2. 可选 `--cydia` 开发 overlay 开关（集成 `Legacy-iOS-Kit` `freeze.tar.gz` 的 `dpkg`/`apt`/`Cydia.app`，隔离可写层）；
  3. `Vm` 层内置 GDB/LLDB Remote Serial Protocol (RSP) 调试桩，支持本机 `lldb` 直连断点、单步与寄存器/内存检查。
- **端到端验收**：逐项真实工具端到端验证，确保默认模式与全机型基线零回归。
