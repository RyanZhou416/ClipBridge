# Project Status

- 单一 Rust 核心 `cb_core`；C ABI 只在 `crates/cb_core_ffi/src/exports.rs` 实现一次，三个平台 crate（Windows / Android / macOS）通过 re-export 复用同一份 **34 函数**导出面。
- Windows：WinUI/C# 外壳已完成（`CoreHostService`、事件泵、ViewModels、页面与诊断），MSTest 套件在 CI 中执行；构建时由 csproj 自动编译 `core-ffi-windows` 并把 `core_ffi_windows.dll` 复制到输出目录。
- Android：Java/AIDL/JNI 外壳已存在，APK 依赖交叉编译的 `libcore_ffi_android.so`；现有剪贴板读写与启动入口仍依赖 Shizuku。默认交互已决定采用 [通知栏手动发送](<docs/adr/006-android-notification-clipboard-send.md>)（短暂透明 Activity 获焦读取，不进入首页），**尚未实现与真机验收**；Android 功能开发仍暂停，当前仅按授权恢复 CI 实跑与失败修复。
- macOS：Xcode 目标的 `CoreBridge` 通过 `dlopen` 加载 `Native/libcore_ffi_macos.dylib`，是实际实现路径；SwiftPM 包内的同名 `CoreBridge` 仍是 `notImplemented` 桩，`swift build`/`swift run` 只会跑这个桩。
- CI：日常契约为 `schemaVersion=2` 的 **7 个 job / 5 个固定任务**（`changes`、`ci-config`、`rust`、`windows`、`android`、`macos`、`ci-result`）：普通 push/PR 只编译/测试受影响平台，**不构建 Windows 安装器**；MSI/用户 EXE/便携 ZIP 只在手动发布工作流中构建。版本机器人及其工作流/配置/生成清单不存在，CI 不创建分支或 PR，日常及版本修改直接推 main。契约与验收状态见 [CI 架构](<docs/ci-architecture.md>)。
- Windows 启动耗时测量脚本位于 `scripts/measure-startup.ps1`，方法学见 `scripts/README.md`；当前性能基线（启动/空闲/滚动帧口径）、测量方法与待办见 [Windows 外壳性能](<docs/windows-performance.md>)。
- 架构设计（当前代码实现态）：仓库现行代码处于 **v3 实现态**，其生命周期 / 执行模型 / 文件结构 / 能力归属与验证证据记录见 `ClipBridge项目核心文档.md` §4（§4.11.6–4.11.8）；`ClipBridge项目文档.md` §4 是一页指针，不再承载正文。
- **v4 目标架构（已拍板定稿，尚未开始代码迁移）**：无历史包袱的下一代终态设计（`iroh 1.x` 传输底座、`BLAKE3 + bao-tree` 流式校验、`UniFFI` 控制面 + 零拷贝数据面 + 剥离 `logs.db`、E2EE OpLog + 多表示 `Item→Blobs` + `space_id`、Profile 物理隔离与一次性 v3 导入）见 [ClipBridge v4 目标架构设计](<docs/architecture-v4.md>) 与 [ADR-012](<docs/adr/012-architecture-v4-reset.md>)。
