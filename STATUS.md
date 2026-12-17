# Project Status

- **Rust 工作区（3 crate）**：`crates/cb_core`（核心）、`crates/cb_core_ffi`（UniFFI 控制面绑定 + `cb_data_*` 零拷贝数据面）、`crates/cb_log_store`（与 Core 解耦的日志存储）。M0 与 M1-A/B/C/D 已完成：
  - M0：3 个 crate 骨架、`cb_core_ffi` 单库双 namespace、`CallbackGate` 与 G1–G16 架构门禁（`arch.rs`）。
  - M1-A：三层身份与双包裹 `SpaceKey`、`StateDb`/FTS5/`ProfilePolicy`、离线改密与恢复。
  - M1-B：剪贴板摄入/存储与 Lazy Fetch 的 `cb_data_*` 端到端。
  - M1-C：`iroh 1.7.0`（mDNS/QNT/自建 Relay/RFC 5705 EKM）+ OPAQUE 4.0.1、`KeyConfirmation`/SAS、`cb-pair://` 票据、`cb/blob/1`（`bao-tree 0.16`）、4 域 GC。
  - M1-D：ADR-011 定向文件传输任务、在线备份与加密 `.cbid` 身份迁移包。
  - 当前 Rust 测试 142 项（含 9 项 G1–G16 架构门禁），由 CI 的 `rust` job 与 Windows native 集成执行。
- **Windows 外壳（Unpackaged WinUI 3，M5.0–M5.9 已完成）**：DPAPI 解锁、EventPump/Stores、唯一 `ClipboardAdapter`、QuickPaste、Devices/SAS/QR、Transfers、随包离线 Monaco Logs、Settings/Maintenance、单实例/原生托盘/Close-to-tray/开机自启。交付渠道只有 MSI、per-user EXE 与便携 ZIP（无 MSIX/Store 渠道）。MSTest 套件在 `windows` job 中执行。
- **本地构建/更新**：`scripts/update-windows-app.ps1` 用一条 CLI 命令编译当前源码并更新已安装目录（`cargo build` + `dotnet publish` + `robocopy /MIR`，不需要 VS 2026、不需要 WiX；`-SkipRust` 可秒级更新纯 C# 改动）；安装器/便携包仍由 `scripts/build-windows-installers.ps1` 及其薄封装构建，只在手动发布工作流中产出。用法见 [scripts/README.md](scripts/README.md)。
- **Android / macOS**：仍按顺序暂缓，待 Windows 实机验收后开启新架构接入。Android 仍是旧 Java/AIDL/JNI 外壳（APK 依赖交叉编译的 `libcore_ffi_android.so`；通知栏手动发送方案见 [ADR-006](docs/adr/006-android-notification-clipboard-send.md)，尚未实现与真机验收）；macOS Xcode 目标仍通过 `dlopen` 加载 `Native/libcore_ffi_macos.dylib`，SwiftPM 包仍是 `notImplemented` 桩。共享 Rust/ABI 输入的 CI 路由当前只到 `rust` + `windows`。
- **CI**：日常契约为 `schemaVersion=2` 的 7 个 job / 5 个固定任务（`changes`、`ci-config`、`rust`、`windows`、`android`、`macos`、`ci-result`）：普通 push/PR 只编译/测试受影响平台，**不构建 Windows 安装器**；MSI/用户 EXE/便携 ZIP 只在手动发布工作流中构建。CI 不创建分支或 PR，日常及版本修改直接推 main。契约与验收状态见 [CI 架构](<docs/ci-architecture.md>)。
- **启动耗时测量**：脚本 `scripts/measure-startup.ps1`，方法学见 [scripts/README.md](scripts/README.md)；当前性能基线（启动/空闲/滚动帧口径）、测量方法与待办见 [Windows 外壳性能](<docs/windows-performance.md>)。
- **架构与实施规格**：架构重置已在 Core + Windows 落地（历史实现只保留在 Git 历史中，不保留旧运行时兼容）。权威规格见根目录 4 份主文档（[ClipBridge项目文档.md](ClipBridge项目文档.md)、[ClipBridge项目核心文档.md](ClipBridge项目核心文档.md)、[ClipBridge项目Windows外壳文档.md](ClipBridge项目Windows外壳文档.md)、[ClipBridge项目MacOS外壳文档.md](ClipBridge项目MacOS外壳文档.md)）与 [docs/architecture.md](docs/architecture.md)；工程实施与工具链锁见 [docs/engineering-plan.md](docs/engineering-plan.md)，决策锚点见 [ADR-012](docs/adr/012-architecture-reset.md)。开发顺序为先做透 Core + Windows，Android/macOS 功能开发暂缓，待 Windows 成型后推进；Windows 只采用 Unpackaged WinUI 3（MSI / 用户 EXE / 便携 ZIP）。
