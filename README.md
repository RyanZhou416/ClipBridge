# ClipBridge

[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](LICENSE)

跨平台个人多设备数据交换项目（剪贴板实时同步 + 定向文件传输）；当前代码状态见 [`STATUS.md`](STATUS.md)。**架构与详细规格**：顶层总览见 [架构设计](<docs/architecture.md>)、[ADR-012](<docs/adr/012-architecture-reset.md>) 与 [工程实施计划](<docs/engineering-plan.md>)，完整可实施规格见根目录主文档（[项目总纲与线协议](<ClipBridge项目文档.md>)、[Rust 核心规格](<ClipBridge项目核心文档.md>)、[Windows 外壳规格](<ClipBridge项目Windows外壳文档.md>)、[macOS 外壳规格](<ClipBridge项目MacOS外壳文档.md>)）。

> 当前仓库代码正准备按目标架构原地重构（Core + Windows 先行；Android/macOS 功能开发暂缓）；下文构建前置记录的是当前仓库树的操作命令，重置后统一收敛为 `crates/cb_core_ffi`（`UniFFI` 生成多端绑定 + 零拷贝数据面）。

## 开发与版本流程

- 日常开发直接提交并推送到 `main`，由 [CI](<.github/workflows/ci.yml>) 验证；不要求先创建 PR，也不会因普通 push 自动创建版本 PR。
- 版本及变更日志由维护者明确修改并直接提交到 `main`。已移除 release-please 及其生成配置；CI 不创建版本分支或 PR，也没有手动运行该机器人的入口。
- Windows 二进制发布使用独立的 [手动发布工作流](<.github/workflows/release-windows.yml>)；普通 push、版本变更或合并均不代表发布授权。
- 日常 CI 只编译/测试受影响的平台，不构建 MSI/EXE/ZIP 安装器；Windows 安装器只在该手动发布工作流中按所选格式构建。本地打包脚本仍可由维护者手工使用。

## 本地构建前置

### Windows

- 日志页的交互、中英文本地化与实时显示验证见 [Windows 日志说明](<docs/windows-logging.md>)。
- 需要 .NET 10 SDK（目标框架 `net10.0-windows10.0.26100.0`）和 Rust 工具链。
- `ClipBridgeShell_CS.csproj` 的 `BuildCoreFfi` 目标会在构建前执行 `cargo build -p core-ffi-windows --release --target x86_64-pc-windows-msvc`，并把 `core_ffi_windows.dll` 复制到输出目录。
- `cargo` 不可用时 C# 构建只会告警并继续；Release 缺少 DLL 也会告警，但应用运行时会因找不到 DLL 失败。

### Android

> 剪贴板交互决策见 [ADR-006：通知栏手动发送](<docs/adr/006-android-notification-clipboard-send.md>)：默认采用通知按钮触发短暂透明 Activity，获焦后读取并关闭，再后台发送；无需进入首页或手工粘贴，不要求 Shizuku/Root。**这是已确定但尚未实现、未真机验收的目标；不承诺通知栏始终展开或零焦点切换，现有代码仍依赖 Shizuku。**

- 使用 `platforms/android/ClipBridgeShellAndroid/gradlew`，JDK 21。Gradle 8.13 无法解析 JDK 25 的版本号，`JAVA_HOME` 指向 JDK 25 时构建会在配置阶段直接失败。
- NDK 版本由 `app/build.gradle.kts` 固定为 `26.3.11579264`。
- 先安装 Rust Android 目标并交叉编译 `libcore_ffi_android.so`：

  ```powershell
  rustup target add aarch64-linux-android x86_64-linux-android
  cargo build -p core-ffi-android --release --target aarch64-linux-android
  cargo build -p core-ffi-android --release --target x86_64-linux-android
  ```

- Gradle 会把 `target/<triple>/release/libcore_ffi_android.so` 复制到 `jniLibs`；缺少 `.so` 时 JNI 链接会失败（`unable to find library -lcore_ffi_android`），APK 无法组装。

### macOS

- 先运行 `./scripts/build-macos-ffi.sh` 生成 `Native/libcore_ffi_macos.dylib`，再用 Xcode 打开 `platforms/macos/ClipBridgeShell_macOS/ClipBridge/ClipBridge.xcodeproj`。
- `swift build` / `swift run` 构建的是 SwiftPM 包内的桩，不会加载 dylib；详见 `platforms/macos/ClipBridgeShell_macOS/README.md`。

### Windows 启动耗时测量

- 使用 `scripts/measure-startup.ps1`；参数、A/B 方法与测量注意事项见 `scripts/README.md`。

## 许可协议

本项目采用 [MIT + NO CLAUDE License (`MITNC-1.0`)](LICENSE)（SPDX: `LicenseRef-MITNC-1.0`）发布。第三方依赖的许可声明见 [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt)。
