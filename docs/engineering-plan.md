# ClipBridge 工程实施计划与工具链锁

> 本文是工程实施与工具链锁的**唯一事实源**，服务于 [ClipBridge项目文档.md](<../ClipBridge项目文档.md>)、[ClipBridge项目核心文档.md](<../ClipBridge项目核心文档.md>)、[ClipBridge项目Windows外壳文档.md](<../ClipBridge项目Windows外壳文档.md>)、[ClipBridge项目MacOS外壳文档.md](<../ClipBridge项目MacOS外壳文档.md>)、[architecture.md](<architecture.md>) 与 [ADR-012](<adr/012-architecture-reset.md>)。

## 1. 原地重置路线（M0 → M3）

仓库沿用 `main` 直推开发契约与 7-job / 5-task 日常 CI（`ci-config` / `rust` / `windows` / `android` / `macos`）。项目尚未发布，直接原地重置为新架构工作区，不做旧实现迁移或兼容：

1. **主干原地收敛**：
   - 工作区直接收敛为 `crates/cb_core`、`crates/cb_core_ffi`、`crates/cb_log_store` 三个 crate；
   - 不设双轨代码目录，不提供旧数据导入 crate 或一次性导入器；历史实现只保留在 Git 历史中；
   - 原地移除旧的 `cb_core/`、`platforms/{windows,android,macos}/core-ffi/` 实现与手写 `clipbridge_core.h`，同步更新根目录 `Cargo.toml`、平台构建入口与 `scripts/verify-ffi-surface.ps1`、`scripts/ci/plan.psm1`、`scripts/ci/arch-gates.ps1`。
2. **FFI 与交付形态**：
   - `crates/cb_core_ffi` 编译为**唯一原生交付库**（Windows `cb_core_ffi.dll`、Android `libcb_core_ffi.so`、macOS `libcb_core_ffi.a`），同时导出两个独立 UniFFI namespace：**`cb_core`** 与 **`cb_log_store`**（两 crate 之间零 Cargo 依赖），外加 `cb_data.h` 5 个 C 数据面原语；
   - Windows 只采用单一 **Unpackaged WinUI 3** 模式，公开产物为 MSI、用户 EXE 与便携 ZIP；不提供 MSIX 渠道，也不做 MSIX 首次启动数据导入。
3. **推进顺序**：
   - 先专注把 **Core + Windows** 做透，按 M0 → M1 → M2 → M3 收口，M3 以 Windows 安装/升级/卸载与发布回归为收口门禁；
   - Android 与 macOS 的功能开发暂缓，待 Windows 成型后再推进，对应工作随后续里程碑单独排期；当前 CI 中 `crates/*` 等共享 Rust/ABI 变更只路由到 `rust` + `windows`，`android` / `macos` 仅在改动各自平台目录或专用输入时触发（7-job / 5-task 架构保留），待 Windows 成型并重启这两端后再恢复共享传播。

## 2. 工具链与密码学依赖精确版本锁（单事实源）

| 组件 | 精确锁定值 | 说明 |
|---|---|---|
| Rust / Cargo | `1.99.1`（`rust-toolchain.toml` 锁死） | Workspace `edition = "2021"`，`--locked` 构建 |
| `uniffi` & 官方 `uniffi-bindgen` | `=0.31.0` | Swift / Kotlin 绑定生成与 Rust scaffolding 同源精确锁 |
| `NordSecurity/uniffi-bindgen-cs` | tag `v0.11.0+v0.31.0`（commit SHA `e10ce410eb3a10cc19c7928b93ea8d84e038c034`） | C# `.NET 10` 绑定生成；生成的绑定编入 `ClipBridgeShell_CS.Core`，保持零反射并通过 AOT / Trim Analyzer 0 警告；WinUI 3 主程序交付为 Release x64 Self-Contained + R2R |
| `opaque-ke` | `=4.0.1` | 仅用 64B `session_key`（无 `export_key`），自定义 `Argon2idKsf`（固定 16B 盐 `b"cb-opaque-argon2"`，`m=19456 KiB, t=2, p=1`） |
| `rand_chacha` / `postcard` / `argon2` / `curve25519-dalek` | `=0.3.1` / `1.1.3` / `0.6.0` / `4.1.3` | 与 `opaque-ke =4.0.1` 及 X25519 Sealed-Box 锁死一致 |
| `bao-tree` | `0.16.x`（`Cargo.lock` 锁） | `BlockSize(4)`（16 KiB 组），单合并 `ChunkRanges` 切片流 |
| SQLite / FTS5 | ≥ `3.50.4`（bundled `rusqlite`） | `seq_id` + `content_rowid='seq_id'` + 合并 `clipboard_items_au` |
| Windows SDK / .NET | `.NET 10`（实测基线 `10.0.403`） | WinUI 3 `x64`；主程序 Release Self-Contained + R2R 交付，`ClipBridgeShell_CS.Core` 过 AOT / Trim Analyzer 门禁（不虚标整应用 `PublishAot=true`） |
| Android 工具链 | JDK 21、AGP `8.13.2`、Gradle `8.13`、NDK `26.3.11579264`、JNA `5.18.1` | 全 `.so` 强制 `-Wl,-z,max-page-size=16384`（16 KB 页对齐）；功能开发暂缓，版本锁保留 |
| macOS 工具链 | CI 基线 Xcode `26.0.1` / SDK `26.0` / `aarch64-apple-darwin`（15.7）；正式发布 Universal（arm64 + x86_64，15.0+） | Swift 6 严格并发，真实 Xcode target；功能开发暂缓，版本锁保留 |

## 3. 全局 M0–M4 ↔ 平台里程碑映射

| 全局阶段 | Core 交付（[核心文档](<../ClipBridge项目核心文档.md>)） | Windows（[Windows 外壳文档](<../ClipBridge项目Windows外壳文档.md>) §5.0.5） | Android / macOS（暂缓） |
|---|---|---|---|
| **M0：骨架与 FFI 探针** | 建 3 个 crate；`cb_core_ffi` 单库双 namespace + 5 数据面函数 + `CallbackGate` + `arch.rs` | **M5.0**：生成 C# 双 namespace 绑定；`ClipBridgeShell_CS.Core` 零反射并通过 AOT / Trim Analyzer 0 警告，WinUI 3 主程序以 Release x64 Self-Contained + R2R 构建；5 原语与回调静默探针 | 功能开发暂缓；待 Windows 成型后推进 |
| **M1：安全组网 + 存储 + 剪贴板闭环** | `iroh 1.x` + OPAQUE/EKM + Trust + 离线改密/收敛 + Profile SQLite/FTS5 + OpLog + Lazy Fetch + `cb_log_store` | **M5.1–M5.5**（增量联调）：生命周期与 `CoreState`（`SetupRequired`/`Locked` + DPAPI 自动解锁）、Stores、剪贴板采集（跳过 Windows 隐私标记格式）、QuickPaste（`Alt+V` + 自动粘贴）、Devices/SAS/票据 | 同上 |
| **M2：统一 `bao-tree` 传输与定向任务** | `TransferRef`/`ByteSource`/`ByteSink`、单合并切片流、16 KiB 续传、ADR-011 任务调度与恢复 | **M5.6**：Transfers 任务页、6 状态、断点续传、系统挂起与托盘通知 | 同上 |
| **M3：Windows 收口** | 门禁全绿、`cb_data.h` 与绑定零 diff、发布前安全检查 | **M5.7–M5.8**：`cb_log_store` + 离线 Monaco 日志页（模块化瘦身）、Home 浏览与写入分离、系统集成、Unpackaged WinUI 3 发布回归（MSI / 用户 EXE / 便携 ZIP） | 同上 |
| **M4（后续）** | `SyncTransport` 适配器、`blob_dek`、多 `space_id`、多源下载 | 多 Space 与云同步设置 UI | Windows 成型后推进 Android（[ADR-006](<adr/006-android-notification-clipboard-send.md>)）与 macOS 外壳、App Group/书签、公证发布 |

## 4. 脱敏诊断包与发布前安全检查清单

### 4.1 脱敏诊断包硬规则（三端统一）
- **允许包含**：Shell/Core/绑定/协议版本、能力位、`CorePhase`、`health_snapshot`、活动 `profile_id` 摘要、脱敏路径（仅目录结构或 basename）、最近有界窗口脱敏日志（`LogRecord` 经脱敏）。
- **严禁包含**：任何口令、`AccountRootKey`、`DeviceKey` 私钥、`SpaceKey`、`RecoveryKey`、6 位 SAS、`cb-pair://` 票据原文、剪贴板正文/预览原文、用户文件内容。

### 4.2 发布前安全与门禁检查清单
- [ ] `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings -D clippy::disallowed_methods -D clippy::disallowed_types`、`cargo test --workspace --locked`、`cargo deny check advisories bans licenses sources` 全绿。
- [ ] G1–G17 结构与行为门禁全绿（含绑定零 diff、`cb_core_ffi` 符号白名单、`VACUUM` 后 `FTS5 integrity-check`、10k 并发回调静默闸门压测、16 KiB 篡改即拒、MITM/离线改密/离线收敛双节点实测）。
- [ ] Windows（`ClipBridgeShell_CS.Core` 零反射、AOT / Trim Analyzer 0 警告，WinUI 3 主程序 Release x64 Self-Contained + R2R + Unpackaged WinUI 3 干净环境安装卸载回归）、macOS（Universal 签名+Hardened Runtime+公证+staple）、Android（16 KB ELF 页对齐 + `allowBackup="false"` + Keystore 非交互 + SAF 两阶段导出）各平台专项门禁全绿。
- [ ] 确认未留存未脱敏日志或调试后门；旧 34 函数导出与手写头文件已从工作区移除，历史只在 Git 历史中。
