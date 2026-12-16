# ClipBridge macOS 外壳详细实施规格

- 状态：**权威实施规格（目标基线；实现尚未落地）**
- 日期：2026-12-15
- 适用范围：macOS（仅 macOS，不含 iOS）；SwiftUI + AppKit / Swift 6
- 上游契约：[architecture.md](<docs/architecture.md>)、[ADR-012](<docs/adr/012-architecture-reset.md>)、[ADR-011](<docs/adr/011-directed-transfer-task.md>)、[ADR-003](<docs/adr/003-account-password-entropy.md>)
- 关联主文档：[ClipBridge项目文档.md](<ClipBridge项目文档.md>)、[ClipBridge项目核心文档.md](<ClipBridge项目核心文档.md>)、[ClipBridge项目Windows外壳文档.md](<ClipBridge项目Windows外壳文档.md>)；CI 约定见 [docs/ci-architecture.md](<docs/ci-architecture.md>)

> 本文是 macOS 外壳的唯一权威实施规格。Core 的领域语义、协议、密码学、存储与 FFI 定义以 [architecture.md](<docs/architecture.md>) 与 [ClipBridge项目核心文档.md](<ClipBridge项目核心文档.md>) 为唯一权威；本文只规定 macOS 宿主侧如何实现与消费，不另立第二口径。

---

## 0. 文档定位

### 0.1 目标

定义 macOS 外壳的：

- 技术方案与工程边界（不做选型讨论）
- AppKit/SwiftUI 分层、核心服务与数据流
- `UniFFI` 控制面、零拷贝数据面、Keychain 与日志层的接入契约
- 一等产品能力（多表示剪贴板、可信设备、配对票据、定向文件传输、有界搜索）的 macOS 实现
- 分阶段里程碑（对齐 `architecture.md` §9.2 的 M0–M4）与可验证的验收门禁

### 0.2 适用范围

- 平台：正式发布支持 macOS 15.0+ Universal（arm64 + x86_64）；CI 基线为 `aarch64-apple-darwin`（macOS 15.7，Xcode 26.0.1 / SDK 26.0，见 [工程计划](<docs/engineering-plan.md>)）
- 语言与运行时：Swift 6 语言模式；SwiftUI 承载界面，AppKit 负责窗口、菜单栏、面板、热键与系统集成
- 架构前提：Core 是网络、身份、加密、策略与文件字节搬运的唯一权威；Shell 不实现协议、会话状态机、校验或任务队列
- 分发形态：开启 App Sandbox，Developer ID 签名 + Hardened Runtime + Notarization 的直接分发（`.app`，以及 `.dmg`）

### 0.3 非目标

- 不在 Shell 中实现或复制网络、加密、信任判定、任务调度与内容校验
- 不使用 Electron / Tauri / WebView 作为主实现，不为跨平台统一牺牲 macOS 原生体验
- 不覆盖 iOS / iPadOS，不与 iOS 共享二进制
- 当前范围不以 Mac App Store 上架为目标；不因沙盒限制而关闭沙盒或改用壳侧搬运来绕过 Core
- 不提供绕过 Core 的“仅本机隐藏”删除语义；删除与缓存清理必须使用 §7.3 的统一语义

### 0.4 权威关系

本文只补充 macOS 宿主侧实现约束；凡与 Core/协议/存储相关的定义，全部引用上游文档，不在此重复展开。

---

## 1. 技术方案定稿

### 1.1 技术栈

| 面 | 选型 | 说明 |
|---|---|---|
| UI | SwiftUI | 承载页面、列表、表单与 QuickPaste 内容；使用 Observation 做状态投影 |
| 系统集成 | AppKit | `NSStatusItem`、`NSWindow`、`NSPanel`、`NSPasteboard`、Carbon 热键、`NWPathMonitor`、`NSWorkspace` 通知 |
| 窗口生命周期 | AppKit 控制器托管主窗口与面板 | 主窗口由 `NSWindowController` 延迟创建，SwiftUI 以 `NSHostingController`/`NSHostingView` 承载；避免登录项启动时自动弹窗 |
| 并发 | Swift Concurrency（Swift 6） | `async/await`、`Task`、`AsyncStream`；UI 更新固定在 MainActor |
| Core 控制面 | `UniFFI`（`uniffi = "=0.31.0"`）生成的 Swift 强类型绑定 | 来源单静态库 `libcb_core_ffi.a`（同时导出 `cb_core` 与 `cb_log_store` 两个独立 UniFFI namespace） |
| Core 数据面 | 极窄 `extern "C"` 零拷贝原语 | `cb_data_ingest_bytes`、`cb_data_ingest_file`、`cb_data_open_blob_path`、`cb_data_read_slice`、`cb_data_release_lease` |
| Keychain 与身份 | macOS Keychain + `KeyStoreProvider` | 每 Profile 独立 Ed25519 `DeviceKey`；服务名见 §12.1 |
| 剪贴板 | 唯一 `ClipboardAdapter` | `NSPasteboard.general` 的轮询/读/写、自写回环抑制、多表示采集 |
| 日志 | `OSLog` + 独立轻量日志层 `cb_log_store`（同库 `libcb_core_ffi.a` 导出独立 namespace） | Core 仅经 `LogSinkCallback` 输出结构化日志；`logs.db` 由日志层落盘，与 `cb_core` 零 Cargo 耦合 |
| 配置 | `UserDefaults`（仅宿主偏好）+ Core `profile_policy`（业务策略） | 两条边界不可混用 |
| 构建 | Xcode + Rust 静态库 + `uniffi-bindgen` | Swift 绑定由 Rust 权威定义生成；版本锁定，CI 做差异检查 |
| 发布 | `codesign` + Hardened Runtime + `notarytool` + `stapler` | Universal 二进制；`.app` / `.dmg` |

### 1.2 关键决策

1. **SwiftUI + AppKit 混合，而非纯 SwiftUI。** 菜单栏、全局热键、`NSPanel`、粘贴板、焦点恢复与窗口生命周期需要 AppKit 级控制；主窗口也由 AppKit 管理，以精确处理“登录项启动不弹主窗口”“关闭窗口只隐藏到菜单栏”等 macOS 语义。
2. **控制面使用 `UniFFI` 自动生成绑定，不手写 Swift 到 C 的业务映射。** 三端共用 `crates/cb_core_ffi` 的 Rust 权威定义；事件与错误全部强类型，不再经过字符串解析或手写字段拼装。
3. **数据面只做五条零拷贝原语。** 大文本、图片、文件与文件列表绝不通过控制面 DTO、JSON 或 Base64 搬运；所有字节通道在 `DataPlaneBridge` 一处收口。
4. **唯一 `ClipboardAdapter`。** 任何页面、ViewModel、日志页、配对票据页和诊断页都不得直接调用 `NSPasteboard`；写入粘贴板的行为（包括复制配对票据）一律经它，从而统一回环抑制与租约管理。
5. **事件泵 + Stores，而非回调直更 UI。** Core 回调线程不可控；回调只做复制与入队，解析、合并与 UI 更新在隔离的泵和 MainActor Store 中完成。
6. **领域策略归 Core，宿主偏好归 Shell。** 采集/共享开关、限额、设备规则、传输接收策略与目标目录等全部由 Core `profile_policy` / `trusted_peers` 持久化并热更新；Shell 只保存主题、快捷键、开机启动等宿主偏好。
7. **每 Profile 独立 `DeviceKey`，由 macOS Keychain 保管。** Shell 实现 `KeyStoreProvider` 并在启动时注入 Core；严禁自生成 UUID `device_id`，严禁壳侧删除密钥或 Profile 目录。
8. **日志从 Core 主契约剥离。** Core 只经 `LogSinkCallback` 输出有界批量日志；`logs.db` 的落盘、查询、tail、清理与统计由独立日志层完成，同时保留 `OSLog` 作为系统级诊断输出。
9. **不使用全局粗锁串行化 FFI。** Core 对象线程安全，允许并发查询与长操作；生命周期、粘贴板读写、日志写入和 UI 更新的串行化不等同于“给全部 FFI 调用加一把锁”。

### 1.3 平台与合规基线

- 部署目标 macOS 15.0+；Xcode 使用支持 Swift 6 语言模式的版本；App target 设置 Swift 6 严格并发检查。
- 正式发布产物为 Universal（arm64 + x86_64，macOS 15.0+），Rust 侧按双目标编译后 `lipo` 合并；日常 CI 基线构建 `aarch64-apple-darwin`（15.7）真实 Xcode target。
- App Sandbox 开启；权限、entitlements 与 Info.plist 项见 §8.6 与 §14.3。
- 发布必须经过 Developer ID 签名、Hardened Runtime、Notarization 与 staple；日常 CI 不执行公证与发布。
- 主窗口、菜单栏与 QuickPaste 面板的职责边界在第 8 节固定，后续不得用 Web 技术替代。

---

## 2. 总体架构与能力归属

### 2.1 进程边界

- **Shell（Swift）**：
  - UI 渲染、菜单栏、QuickPaste、全局热键、通知、窗口与焦点管理
  - 唯一的系统剪贴板读写（`ClipboardAdapter`）
  - Keychain 中的 `DeviceKey` 存取（`KeyStoreProvider`）
  - 宿主信号采集与上报
  - 宿主 UI 偏好、安全作用域书签、分享入口、日志显示
- **Core（Rust，静态链接于同一进程）**：
  - 网络、身份认证与信道绑定、设备信任状态机、加密与 OpLog、多表示内容、策略、任务队列、字节搬运与校验、缓存与 GC
  - 持久化 Profile 数据并持有 `.profile.lock`
  - 仅经回调输出事件与结构化日志；不拥有 UI 偏好
- **Keychain（系统服务）**：只保管密钥材料与（可选的）Shell 自管登录凭据，不参与信任判定与内容解密。

### 2.2 Shell 分层

#### A. Integration Layer（系统集成层）

- `MenuBarService`：`NSStatusItem` 的图标、菜单、状态派生
- `WindowCoordinator`：主窗口的延迟创建、显示/隐藏、Dock 行为、登录项启动策略
- `QuickPastePanelController`：`NSPanel` 的显示、键盘导航、焦点恢复
- `HotKeyService`：Carbon 全局热键、冲突检测与改键
- `ClipboardAdapter`：粘贴板轮询、读取、写入、回环抑制、租约保留
- `LaunchAtLoginService`：`SMAppService` 注册/状态查询
- `KeychainKeyStore`：实现 `KeyStoreProvider`，对按 Profile 命名的 Keychain 项做存取
- `HostSignalReporter`：`NWPathMonitor`、休眠/唤醒、窗口可见性上报
- `SourceAccessRegistry` / `TargetAccessRegistry`：`NSOpenPanel`/拖拽获得的安全作用域书签与访问持有
- `NotificationService`：`UNUserNotificationCenter` 授权、投递与响应
- `ShareInboxService`：消费 Share Extension 的 App Group 收件箱
- `AppTerminationCoordinator`：唯一退出流程
- `ClipboardLeaseKeeper`：数据面租约的延迟释放与回收

#### B. Core Bridge Layer（核心桥接层）

- `CoreBridge`：`UniFFI` 生成绑定的薄封装；只做参数映射、强类型错误包装与 `async` 桥接，不手写业务 FFI 映射
- `CoreHostService`：生命周期状态机、启动/退出、降级策略、启动对账
- `EventPumpService`：强类型事件入队、分类、合并与分发
- `DataPlaneBridge`：五条 `cb_data_*` 原语的唯一调用点，负责缓冲区生命周期、租约与错误转换
- `LogBridge`：`LogSinkCallback` 消费、宿主日志合并、写入独立日志层
- `CoreErrorMapper`：把生成的强类型错误映射为 UI 可呈现的 `CoreFailure`，不做字符串解析

#### C. Projection + UX Layer（投影与体验层）

- Stores：`HistoryStore`、`PeerStore`、`TransferStore`、`PolicyStore`、`StatusStore`、`LogStore`
- `AppPreferences`：仅宿主 UI 偏好
- ViewModels：页面状态、用户意图编排、异步动作生命周期
- Views：概览、历史、设备、传输、日志、设置，以及 QuickPaste 面板内容
- 数据源：所有业务数据显示来自 Stores，Views 不直接调用 Core 或剪贴板

### 2.3 能力唯一归属（macOS 视角）

| 能力域 | macOS 唯一归属 | 禁止越界 |
|---|---|---|
| 设备身份密钥的保管介质 | **Shell**（Keychain，经 `KeyStoreProvider` 注入） | Core 不得把明文私钥/裸口令写入普通配置；Shell 不得读写密钥材料以外的派生用途 |
| 身份认证、加密、信任判定 | **Core** | Shell 不得直接删改信任库、证书/密钥目录或绕过 Core 判定信任 |
| 设备身份生成与 `DeviceKey` 生命周期 | **Core**（通过 `KeyStoreProvider` 落盘） | Shell 不得自生成 UUID `device_id`，不得自行生成或替换 `DeviceKey` |
| 领域策略（采集/共享、限额、设备规则、接收策略、目标目录、GC 配额） | **Core** `profile_policy` / `trusted_peers` | Shell 不得保存影子开关、阈值或默认策略 |
| 系统剪贴板读写与回环抑制 | **唯一 `ClipboardAdapter`** | 页面/ViewModel/日志页/票据页不得直接调用 `NSPasteboard` |
| 字节搬运、校验、断点续传、任务队列 | **Core**（`transfer` 与任务域） | Shell 不得自行计算内容哈希用于业务去重、不得搬运任务文件字节、不得实现队列 |
| 诊断日志持久化与检索 | **独立轻量日志层**（`cb_log_store`，`logs.db`） | Core 不暴露日志查询/统计接口；Shell 不查询 Core 获取日志 |
| 宿主 UI 偏好 | **Shell**（`UserDefaults`） | 不进入 Core 数据库，不跨设备同步，不承载业务开关 |
| 宿主信号采集 | **Shell**（只上报） | Shell 不据此自行改写任务/策略状态；状态变更仍由 Core 决定 |
| 文件系统授权（面板/书签/分享副本） | **Shell**（`NSOpenPanel`、安全作用域书签、App Group 收件箱） | Shell 不因此拥有目标目录/内容校验的业务裁决权 |

### 2.4 架构约束（必须遵守）

- Core 的领域状态与策略是唯一真相；UI 严格执行 `UI Intent → Core Command → Core State/Event → UI Render`（UDF），不做乐观的业务状态写入。
- Shell 不构造、不解析、不拼接 Profile 内部路径（`state.db`、`blobs/`、`previews/`、`staging/`、`exports/`）；仅使用 Core 通过命令结果、事件或数据面返回的路径/句柄。
- Shell 必须在 `shutdown` 返回后停止使用回调；Core 保证该返回之后物理零回调。Shell 也不得在回调内调用 Core 或操作 UI。
- 不得在 Swift 侧用单把全局锁、全局串行队列或单一 `@MainActor` 桥接对象串行化所有 FFI 调用。
- 大文本、图片、文件内容与文件列表字节不得经控制面 DTO、JSON 或 Base64 过界。
- 所有 Core 策略修改都必须经命令；事件未到达前，控件显示“处理中”而不是提前切换业务值。
- 密钥与 Profile 目录的创建、替换、清理必须由 Core 的受支持流程完成；Shell 只提供 UI 确认与宿主侧的文件访问授权。
- 不记录剪贴板正文、预览文本中的敏感内容、口令、密钥、配对票据、分享文件内容或用户文件内容；日志只记录标识与元数据。

---

## 3. 工程结构与数据目录

### 3.1 工程结构

```text
platforms/macos/ClipBridgeShell_macOS/
├── ClipBridge.xcodeproj              # App + Share Extension + 测试 target
├── ClipBridge/
│   ├── App/                          # AppDelegate、激活策略、菜单栏生命周期
│   ├── Bridge/                       # CoreBridge、CoreHostService、EventPump、DataPlaneBridge
│   ├── Integration/                  # 菜单栏、热键、面板、剪贴板、Keychain、宿主信号
│   ├── Stores/                       # HistoryStore、PeerStore、TransferStore 等
│   ├── ViewModels/
│   ├── Views/                        # 概览、历史、设备、传输、日志、设置、QuickPaste
│   ├── Models/                       # 仅 UI 模型与命令意图模型
│   ├── Logging/                      # LogBridge、OSLog 封装、日志投影
│   ├── Generated/                    # UniFFI 生成的 Swift 绑定与桥接头（禁止手改）
│   └── Resources/
├── ClipBridgeShare/                  # Share Extension（只写 App Group 收件箱）
├── ClipBridgeTests/                  # XCTest：桥接、Store、适配器、集成
└── ClipBridgeUITests/                # 少量关键 UI 流程
```

- `Generated/` 同时容纳单静态库 `libcb_core_ffi.a` 导出的 `cb_core` 与 `cb_log_store` 双 UniFFI namespace Swift 绑定产物（含 C 桥接头/模块映射）；生成文件纳入版本控制，CI 校验无差异。
- Xcode 构建阶段只使用已生成的绑定，不在构建时隐式重新生成；更新绑定由专门脚本完成并提交。
- 静态链接唯一原生交付静态库 `libcb_core_ffi.a`；不动态加载、不手写业务函数映射。
- `ClipBridgeShare` 不链接 Core、不访问 Keychain、不打开 `logs.db`，只做系统分享入口的文件复制与收件箱清单。
- 单元/集成测试也通过生成的 `CoreClient` 调用，禁止另写一套测试专用 FFI 胶水。

### 3.2 目标目录与 Profile

以下为逻辑路径；App Sandbox 开启时，`~/Library/...` 由系统映射到 `~/Library/Containers/Ryan416.ClipBridge/Data/Library/...`，Shell 与 Core 始终使用同一逻辑路径语义，不硬编码容器绝对路径。

| 路径 | 归属 | 说明 |
|---|---|---|
| `~/Library/Application Support/ClipBridge/` | Core | `data_root`；Shell 只把该根传给 Core，不自行创建/写入业务文件 |
| `~/Library/Application Support/ClipBridge/profiles.json` | Core | 账号索引与当前活跃 `profile_id` |
| `~/Library/Application Support/ClipBridge/profiles/<profile_id>/` | Core | 一账号一目录；以下内容全部由 Core 独占管理 |
| `profiles/<profile_id>/.profile.lock` | Core | OS 级排他文件锁，Core 全生命周期持有；保护恢复与导入 |
| `profiles/<profile_id>/state.db`（含 WAL/SHM） | Core | 唯一业务 SQLite（WAL、FTS5） |
| `profiles/<profile_id>/blobs/`、`outboard/`、`previews/` | Core | CAS、bao-tree outboard、缩略图缓存 |
| `profiles/<profile_id>/staging/`、`exports/` | Core | CAS/任务暂存与 FileList 物化视图；Shell 不得直接读写 |
| `~/Library/Logs/ClipBridge/` | 独立日志层 | `logs.db` 及其 WAL；可查询、导出、按保留期清理；不属于 Core 数据根 |
| `~/Library/Caches/ClipBridge/` | Shell | 宿主展示缓存（如已解码缩略图的短期缓存）；不承载业务账本，可由系统清理 |
| App Group 容器（`group.<TEAM_ID>.clipbridge`） | Shell（Share Extension 与主应用） | 仅存放分享副本与清单；不存 Core 数据、不存密钥 |
| `UserDefaults`（标准域） | Shell | 仅宿主 UI 偏好；不存业务策略、密钥、口令、书签正文 |
| 宿主书签登记（Shell 私有持久化） | Shell | 安全作用域书签与任务/路径映射；不放入 Core Profile 目录 |

### 3.3 Profile 所有权与锁

- Shell 只能通过 Core 打开/关闭 Profile；`profile_id` 由 Core 管理，Shell 不生成、不猜测、不改名。
- Core 在初始化阶段获取 `.profile.lock`，直到 `shutdown` 完成才释放；Shell 绝不对 `.profile.lock` 加锁、解锁、删除或重命名。
- 同一 Profile 被另一实例占用时，Core 初始化失败；Shell 显示 Degraded 诊断（“该账号数据正被另一个 ClipBridge 实例使用”），不尝试抢占或终止对方进程。
- Shell 不读取、不写入、不备份 `state.db`、`blobs/`、`outboard/`、`previews/`、`staging/`、`exports/`；需要内容时只使用 Core 返回的租约路径。
- 多账号/多 Profile 的存在由 Core 的 Profile 索引管理；Shell 不直接枚举或清理目录。若产品流程允许切换账号，Shell 按 Core 流程完成关闭、切换与重新初始化；每个 Profile 使用各自的 Keychain `DeviceKey`，不跨 Profile 复用身份。
- Shell 不提供“清空本机数据/删除账号”这类直接删除 Keychain 项或 Profile 目录的按钮；受支持的清理只能由 Core 命令驱动，并经用户显式确认。
- 卸载应用不会由 Shell 自动删除 Profile、Keychain 项或日志；未安装时用户可在系统层面自行管理。重新安装后仍可由 Core 使用原有 Profile 与密钥。

---

## 4. FFI 接入

### 4.1 控制面：UniFFI 生成 Swift 6 绑定

- 权威定义位于 `crates/cb_core_ffi`；使用锁定 `uniffi = "=0.31.0"` 与同版本官方 `uniffi-bindgen` 生成 `{cb_core, cb_log_store}` 双 namespace Swift 6 强类型绑定，生成产物提交到 `Generated/`。
- `CoreClient` 按核心文档 §4.5.3 精确区分**同步方法**（`new`、`shutdown`、`health_snapshot`、`cancel_fetch`、`release_export`、`get_policy`、`on_host_signal` 及顶层 `list_profiles`/`delete_profile`/`core_error_code`）与 **`async` 方法**（I/O 与网络操作）；错误为强类型 `CoreError`（配 `CoreErrorCode`），事件与日志为强类型回调接口。
- Swift 侧只允许通过生成的 `CoreClient` 访问控制面；禁止手写辅助函数把 `CoreClient` 展开成字符串、字节缓冲或“通用命令”入口。
- 本文件中的方法名使用 Rust 权威定义中的 snake_case；Swift 生成绑定按生成器规则转换为 Swift 命名（例如 `health_snapshot` 对应 Swift 侧方法名），实际名称以生成结果为准。事件枚举的 Rust 变体名同理。
- 绑定不得手改；CI 锁定 `uniffi = "=0.31.0"`、官方 `uniffi-bindgen 0.31.0` 与 `uniffi-bindgen-cs v0.11.0+v0.31.0`（SHA `e10ce410eb3a10cc19c7928b93ea8d84e038c034`）版本并做生成差异检查。

### 4.2 `CoreClient` 方法全集（macOS 消费映射）

以下固定 macOS 对 `CoreClient` 全量方法与顶层控制面函数（`list_profiles`/`delete_profile`/`core_error_code`）的消费关系，与 [ClipBridge项目核心文档.md](<ClipBridge项目核心文档.md>) §4.5 逐项对齐：

| # | 方法 | macOS 语义与使用点 | 调用约束 |
|---:|---|---|---|
| 0 | `list_profiles` / `delete_profile` / `core_error_code`（顶层同步） | 枚举已有 Profile / 安全删除未持锁 Profile（联动删除 Keychain 项）/ 提取稳定 `CoreErrorCode` 供本地化 | 可在 `new` 前调用；Shell 不得绕过 Core 编辑 `profiles.json` 或删除 Profile 目录 |
| 1 | `new`（同步，非主线程） | 传入 `CoreConfig`（含显式 `CoreAuthMode`: `CreateProfile`/`Unlock`/`RecoverWithKey`，不含 `NetworkPolicy`）、`KeyStoreProvider`、事件与日志回调 | 生命周期由 `CoreHostService` 串行化；回调必须先就绪；不得并发创建多个活动实例 |
| 2 | `shutdown` | 统一退出流程、恢复/导入维护模式 | 等待返回；返回后零回调；Shell 停止新调用并停止使用回调 |
| 3 | `health_snapshot` | 概览/诊断的纯快照读取；降级原因、状态展示 | 零 SQL、零跨线程往返；不用于轮询，按需/事件驱动读取 |
| 4 | `ingest_clipboard_meta` | 先经数据面 `cb_data_ingest_*` 取 `CbBlobReceipt`，再提交 `ClipboardMeta`（含 `acknowledge_over_soft`） | 只带元数据/预览与 `lease_id`；超软限返 `CoreError::SoftLimitExceeded`，确认后以 `acknowledge_over_soft=true` 重提交 |
| 5 | `list_history` | 历史首屏与翻页；keyset 游标 `(sort_ts_ms, item_id)`、只读一致快照 | 只返回轻量元数据；不得在渲染时拉正文；不依赖外部序列号 |
| 6 | `search_history` | 历史/QuickPaste 的 FTS5 有界搜索 | 所有过滤条件交 Core；Shell 不做本地全文索引；最新查询胜出 |
| 7 | `ensure_representation_ready` | 粘贴/预览前确保目标表示就绪；返回 `FetchHandle { fetch_id, already_ready, .. }` | `already_ready==true` 时短路直读；`false` 时等待恰好一个 `RepresentationReady`/`FetchFailed` |
| 8 | `cancel_fetch` | 取消进行中的 Lazy Fetch | 用户取消或 QuickPaste 关闭时调用；最终状态以 Core 事件为准 |
| 9 | `set_item_pinned` | 条目置顶/取消置顶 | 只发命令；不写本地影子置顶标志 |
| 10 | `delete_item` | 默认删除语义：全设备同步删除（Tombstone） | 需明确确认；UI 不提供“仅本机隐藏”替代；删除结果以事件为准 |
| 11 | `evict_item_local_cache` | 仅清本机缓存；保留条目元数据 | 只清缓存，不删除历史记录；`local_source` 的保护由 Core 裁决 |
| 11b | `materialize_item_export` / `release_export` | 将就绪 `file_list` 物化到 `exports/<export_id>/` 并返回 `ExportLease` / 释放导出 | 粘贴板 `file-url` 回填使用，由 `ClipboardHold` 持有至被覆盖或退出 |
| 12 | `create_transfer_task` | 发送方创建定向文件任务；只传已授权源路径/句柄与展示元数据 | 不传文件字节、不做本地哈希；立即校验并入队，哈希与落库在后台 |
| 13 | `list_transfer_tasks` | 启动/重连/首次打开传输页时的 keyset 分页查询 | 不轮询；后续靠事件增量更新 |
| 14 | `control_transfer_task` | `accept` / `reject` / `pause` / `resume` / `cancel` / `retry`；幂等 | 动作合法性由 Core 校验；状态由 `TaskUpdated` 推进 |
| 15 | `list_peers` | 启动/重连时的设备列表基线 | 不轮询；后续靠 `PeerUpdated` 增量更新 |
| 16 | `approve_peer` | `ManualApprove` 下用户在确认 6 位短码后批准 `PendingTrust` 设备 | 只能由显式用户动作触发；不得自动调用；设备只首次确认 |
| 17 | `revoke_peer` | 拒绝待确认设备，或撤销已信任设备 | 需确认；不直接删除密钥/信任目录；状态以事件为准 |
| 18 | `set_peer_policy` | 每设备 `share_to` / `accept_from` 规则 | 只发命令；不保存影子副本；以 `PeerUpdated` 渲染 |
| 19 | `export_pair_ticket` | 生成跨网首次配对票据（文本 URI/二维码内容） | 不解析、不拼接票据；不写日志；到期时间由 Core 返回 |
| 20 | `import_pair_ticket` | 从文本或二维码导入配对票据 | 只接受用户主动粘贴/扫描；导入不等于信任；仍走准入审批 |
| 21 | `get_policy` | 设置页/概览的策略基线 | 显示前必须等 Core 返回；失败不得用本地默认值兜底 |
| 22 | `update_policy` | 设置页修改采集/共享、限额、信任策略、传输接收策略、目标目录、GC/中继配置等 | 只发命令；不得先改本地显示；以 `PolicyUpdated` 渲染 |
| 23 | `trigger_gc` | 设置页“立即执行维护/GC”或诊断动作 | 异步；结果事件/返回；不得用 Shell 文件操作代替 |
| 24 | `export_data_backup` | 导出 Profile 数据备份（支持可选加密口令 `passphrase`） | 明文导出（`passphrase=None`）前必须展示高风险提示；Shell 只给目标位置授权与确认 |
| 25 | `restore_data_backup` | **在运行中的 `CoreClient` 上直接调用**原子恢复数据备份 | Core 先校验再内部排空替换并切至 `Stopped`，Shell 随后重建 `CoreClient`；校验失败原会话不变 |
| 26 | `export_identity_bundle` | 导出“加密身份迁移包”（独立口令加密，含 `DeviceKey` + Profile） | 口令由用户输入且不保存、不写日志；由 Core 加密 |
| 27 | `import_identity_bundle` | **在运行中的 `CoreClient` 上直接调用**导入身份迁移包 | 需二次确认；Core 内部校验排空、经 `KeyStoreProvider` 写 `DeviceKey` 并切至 `Stopped`，Shell 随后重建 |
| 28 | `rotate_account_password` | 账号改密码：Core 重 Wrap 随机 `SpaceKey`，零全量重加密 | Shell 校验输入熵门槛并确认；不接触 `SpaceKey`；成功后更新自管凭据 |
| 29 | `on_host_signal`（同步） | 上报 6 项统一 `HostSignal`（`NetworkChanged` / `SystemSleep` / `SystemWake` / `WindowVisibility` / `AppForeground` / `AppBackground`） | 同步非阻塞入口；不据 Shell 判断改核心状态；映射见 §5.9 |

> 事件回调、日志回调和 `KeyStoreProvider` 为 `crates/cb_core_ffi` 生成的回调接口，与 `new` 一起注入。Shell 不得为它们另设手写 FFI 胶水。

### 4.3 数据面：五条零拷贝原语

| 原语 | 语义 | macOS 调用点 | 所有权与约束 |
|---|---|---|---|
| `cb_data_ingest_bytes` | 携带 `instance_id` 流式消费内存正文并落 CAS，返回 `CbBlobReceipt { lease_id, blake3[32], size_bytes, durable }` | `ClipboardAdapter` 在调用 `ingest_clipboard_meta` **之前**调用 | Swift 侧经 `withUnsafeBytes` 在同步调用期钉扎指针；返回前消费完毕；摄入租约 TTL 30s |
| `cb_data_ingest_file` | 携带 `instance_id` 流式读取受控本地文件并落 CAS，返回 `CbBlobReceipt` | 剪贴板 FileList 子文件在提交 `ingest_clipboard_meta` **之前**调用（在安全作用域内） | 只传路径；大文件在后台执行，不占 MainActor |
| `cb_data_open_blob_path` | 携带 `instance_id` 与 `flags`（`CB_DATA_OPEN_DEFAULT` / `CB_DATA_OPEN_PREVIEW` 缩略图）打开只读路径与读租约（TTL 300s） | 粘贴前读取正文或加载缩略图（FileList 粘贴走 `materialize_item_export` + `ClipboardHold`） | 路径只读；不得拼接 `blobs/`/`previews/`；受 `data_plane_in_flight` 关闭屏障保护 |
| `cb_data_read_slice` | 携带 `instance_id` 从有效读租约按偏移/长度返回 Core 拥有的只读 `CbSlice { ptr, len }` | 读取文本/HTML/图片字节构造粘贴板数据 | 仅在对应租约释放前只读拷贝，严禁跨 `cb_data_release_lease` 或 `shutdown` 持有 `ptr`；无 JSON/Base64 |
| `cb_data_release_lease` | 携带 `instance_id` 释放读/摄入租约（并使关联 `CbSlice` 失效） | 读取完毕、取消/失败、退出 | 幂等；释放后不得再访问路径或 `CbSlice` 指针 |

**硬性规则**

- 大载荷（图片、几十 MB 文本、文件列表、任务文件）严禁经控制面 DTO、JSON 或 Base64 跨 FFI；控制面单次负载软约束 ≤ 256 KiB，仅允许预览、摘要与标识。
- `DataPlaneBridge` 是五条原语的唯一调用点；其他层只能经由它的 Swift 封装。Swift 侧不得出现裸 `UnsafePointer` 释放或手写 C 内存 ownership。
- 指针传入后在调用返回前使用；Rust 侧必须复制/消费或采用同步流式读取，Shell 不允许把指针交给异步 Rust 后返回。
- 数据面调用全部在后台执行，不得在 MainActor 上阻塞；适配器对并发摄入设有界并发，避免同时复制多个超大载荷。
- 数据面失败转换为 Swift 强类型 `DataPlaneFailure`；不得通过字符串错误码猜测。
- 数据面不承载任务文件字节：定向文件传输由 Core 的 transfer 引擎按源路径与目标策略处理；Shell 只提供授权与 UI。

### 4.4 回调静默闸门与生命周期

- Core 在 `shutdown` 阶段排空在途工作、置回调闸门为关闭并释放回调引用；**`shutdown` 返回后物理保证零回调**（包括事件、进度与日志回调）。
- Shell 在 `shutdown` 返回前必须持有回调实现对象；返回后才允许释放。不得用“超时后提前释放”规避；退出流程与恢复/导入维护模式都遵守此顺序。
- `shutdown` 返回后 Shell 停止使用所有事件/日志回调；事件泵中此前已入队的事件不再驱动 UI（丢弃或记录后结束），因为它们不再是新回调。
- 不得在回调内调用任何 Core 方法、访问 Store、操作粘贴板或等待锁；回调只做值复制并入队。
- 回调实现必须是线程安全、`Sendable` 的；其生命周期由 `CoreHostService` 明确管理。若生成类型在 Swift 6 下需要隔离包装，只能在 `Bridge` 层做经审计的薄包装，不得修改生成文件。

### 4.5 并发与无粗锁规则

- Core 对象允许并发调用；Shell 禁止用一把全局 `NSLock`、全局串行队列、单一 actor 或 `@MainActor` 桥接对象包住所有控制面/数据面调用。
- 允许的串行化仅限：`CoreHostService` 的 init/shutdown 状态转换、`ClipboardAdapter` 对粘贴板的读/写序列化、日志写入队列、Stores 的 MainActor 更新。这些都不应阻挡无关 Core 查询。
- 长操作（导出、恢复、切换密码、创建大任务）使用独立异步任务；不得等待主线程，也不得阻塞健康检查与历史列表。
- 验收需要覆盖“长操作期间查询仍低延迟”，用于证明不存在全局 FFI 锁。

### 4.6 错误模型

- 控制面失败使用生成的强类型 Error；`CoreBridge` 将其映射为 `CoreFailure(kind, code, message, diagnostics)`，其中 `kind` 为 Shell 可穷举的分类，`code`/`message` 保留 Core 语义。禁止解析 JSON 字符串来获得错误。
- 数据面失败映射为 `DataPlaneFailure`（参数无效、租约失效、内容未就绪、已取消、I/O 失败等）。
- UI 将稳定错误码映射为本地化说明，原始信息仅写入诊断日志；不把口令、密钥、正文或票据 URI 放入错误消息。
- 临时性错误可重试；权限/密钥/Profile 锁类错误进入 Degraded 并给出修复指引，不自动重建身份或数据。
- 异步命令失败后，UI 恢复由 Core 状态决定；禁止在失败时保留乐观业务值。

### 4.7 版本与绑定一致性

- `uniffi`、生成器与 Rust 依赖在 CI 中锁定；生成绑定差异检查失败即阻断构建。
- macOS 静态链接唯一原生交付静态库 `libcb_core_ffi.a`（内含 `cb_core` 与 `cb_log_store` 双 namespace）；版本不匹配在链接/编译期暴露；运行期仅在 `health_snapshot`/诊断中展示 Core 与协议版本，不进行动态符号加载探测，也不手写版本探针函数。
- 绑定不匹配或核心库不可用导致的初始化错误进入 Degraded，并提示重新安装/升级应用；不得尝试调用不兼容方法。
- 版本展示位于设置/诊断页；协议版本协商由 Core 完成，Shell 不自行忽略版本或拼装能力位。

### 4.8 回调接口与事件消费

- **事件回调**：接收生成的强类型 `CoreEventEnvelope`（`CoreEvent` 权威变体：`PhaseChanged`、`ItemAdded`、`ItemUpdated`、`ItemDeleted`、`RepresentationReady`、`FetchProgress`、`FetchFailed`、`PeerUpdated`、`PeerPresenceChanged`、`PendingPeerApproval`、`PolicyUpdated`、`SpacesUpdated`、`SyncUpdated`、`TaskUpdated`、`TransferProgress`、`AccountKeyRotated`、`AccountPasswordRotated`、`StreamGap`；**无** `HistoryReset`/`ContentReady`/`CoreStateChanged`）。完整清单见 [ClipBridge项目核心文档.md](<ClipBridge项目核心文档.md>) §4.5.5。
- **关键事件**（条目、任务状态、策略、设备、获取终态）不得丢弃；**进度事件**可按实体合并，只保留最新值。日志事件不进入事件泵，走独立日志回调。
- **日志回调**：Core 只经 `LogSinkCallback` 输出有界批量的结构化日志；Shell 不向 Core 查询或分页日志，详见 §11。
- **启动对账**：回调在 `new` 之前就绪；`new` 返回后读取基线快照（历史首页、设备、策略、任务、健康）。事件与快照并发到达时，Store 以 Core 提供的序号/游标/实体版本判断新旧，不能据本地时间排序；无法判定时重新查询对应基线。Store 的应用操作必须幂等，删除与更新不得因重复投递而回退。
- **禁止轮询**：任务、设备、策略与历史刷新由事件与用户/窗口动作驱动；日志页的增量 tail 只读本地 `logs.db`，且仅在页面可见时进行。

---

## 5. CoreHost、事件泵与 Stores

### 5.1 生命周期状态机

```text
NotLoaded ──► Loading ──► Ready
                  │
                  └──────► Degraded ──(重试)──► Loading
Ready / Degraded ──► ShuttingDown ──► NotLoaded
```

- `Loading`：构造客户端、准备 Keychain/日志、注入回调并调用 `new`；期间 UI 不阻塞，显示“正在启动”。
- `Ready`：Core 可用；允许业务命令、剪贴板监听（按策略）与数据面调用。
- `Degraded`：初始化或运行中不可用（Keychain 不可用、Profile 锁占用、数据根不可访问、核心库/绑定异常、恢复失败等）。UI 仍可用；显示诊断、重试、日志与宿主设置；剪贴板监听停止；不自动创建新身份/新 Profile/明文回退。
- `ShuttingDown`：停止新命令、停止适配器、等待 `shutdown` 返回；期间不接受恢复/导入/改密等需要活动 Core 的操作。
- Shell 不把“用户关闭主窗口”视为 Core 关闭；Core 随应用退出或显式维护操作关闭。

### 5.2 启动流程（目标顺序）

1. App 启动；初始化 `OSLog` 与独立日志层；加载宿主偏好；创建事件泵与日志桥；此时回调实现已就绪。
2. 依据登录项启动标记决定是否显示主窗口：登录项启动默认只显示菜单栏；普通启动可显示主窗口。菜单栏图标始终常驻。
3. 取得账号凭据：若存在 Shell 自管的 Keychain 登录凭据则解锁；否则显示解锁/首次创建界面。凭据只交给 Core，Shell 不落盘明文。
4. 构造 `KeychainKeyStore`（`KeyStoreProvider`）与启动配置（`data_root`、账号信息、凭据等），在后台调用 `new`。
5. 成功后进入 `Ready`；请求基线：`get_policy`、`list_peers`、`list_history`（首页）、`list_transfer_tasks`（首页）、`health_snapshot`；恢复目标目录的安全作用域；按 Core 策略启动剪贴板轮询；上报初始宿主信号（网络状态、窗口可见性）。
6. 失败则进入 `Degraded`；保留菜单栏、日志与设置；解锁失败可重试；不得自动替换凭据或创建新 Profile。

- 不得在加载时让 UI 等待 `new` 或基线查询完成；先呈现可交互的壳层，数据可用后由 Store 更新。
- `KeyStoreProvider` 可能在 Core 线程被调用，必须线程安全且不依赖 MainActor。
- 启动期间若 Keychain 项缺失但 Profile 已存在，Core 必须报错，Shell 提示“设备身份缺失，请使用数据备份/身份迁移流程恢复”；禁止静默生成新身份。

### 5.3 统一退出流程

唯一入口为 `AppTerminationCoordinator`（菜单栏退出、`⌘Q`、系统退出请求都走它）：

1. 阻止新 UI 意图与新的数据面摄入；关闭 QuickPaste；停止剪贴板轮询。
2. 等待已发起的本地异步操作收尾，或将其取消到安全边界；停止上报宿主信号。
3. 调用并等待 `shutdown()` 返回；返回后保证零回调。
4. 释放回调对象与 `CoreClient`；事件泵停止消费，不再驱动 UI。
5. 刷新独立日志层写入队列（有界等待），停止日志桥；记录退出诊断。
6. 结束应用。整个过程不删除、不改名任何 Profile、Keychain 项或日志文件。

- 主窗口关闭、隐藏应用、失去前台都不触发退出。
- 退出时不强杀进程来绕过 `shutdown`；Core 的事务与下次启动对账负责崩溃一致性。若系统强制终止，由 Core 的 WAL/任务恢复机制保证安全。
- `applicationShouldTerminate` 返回 `.terminateLater`，完成后回复系统。
- 退出期间不发起恢复/导入/改密操作；这些操作自身也必须先走“进入维护模式 → 停止活动 Core”的流程。

### 5.4 回调线程规则与事件泵

- Core 回调线程不保证是主线程；回调中只允许：复制强类型值、写入线程安全队列、立即返回。
- `EventPumpService` 的入口使用轻量、线程安全的入队结构保持回调到达顺序；该结构不是全局 FFI 锁。
- 分类与投递：
  - 关键事件：进入无损队列，由独立异步任务顺序消费并更新 MainActor Stores；禁止丢弃。若队列深度异常增长，记录诊断并触发对应列表重新对账，但不得静默丢关键事件。
  - 进度事件：按 `transfer_id`/`task_id` 合并，保留最新；允许丢弃被覆盖的中间值。
  - 日志批次：走 `LogBridge` 专用路径，不占用事件泵；允许对 Trace/Debug 做有界丢弃并计数，Warn 及以上不得静默丢弃。
- 事件泵暴露 `queue_depth`、`events_per_sec`、`progress_coalesced`、`dropped_progress` 等指标，供诊断页使用；不以 UI 轮询方式采集。
- 回调实现必须在 `shutdown` 返回前保持存活；事件泵在停机时不访问 Core，不触发新 FFI。
- Swift 6 下，回调协议实现、事件值、日志记录必须可安全跨隔离域传递；不得把非 Sendable 的 AppKit 对象、ViewModel 或 `NSPasteboardItem` 放进事件流。

### 5.5 Stores（UI 唯一数据源）

| Store | 数据来源 | 更新方式 | 约束 |
|---|---|---|---|
| `HistoryStore` | `list_history`、`search_history`、条目/获取事件 | 分页合并、事件增量、搜索请求版本控制 | 只保存轻量投影与有界条目；不缓存正文；不自行过滤全量历史 |
| `PeerStore` | `list_peers`、`PeerUpdated` | 事件增量 upsert；待确认短码来自 Core | 不保存影子信任状态；不自动批准 |
| `PolicyStore` | `get_policy`、`PolicyUpdated` | 事件整体/字段更新 | 业务策略唯一真相；失败不回落本地默认值 |
| `TransferStore` | `list_transfer_tasks`、`TaskUpdated`、`TransferProgress` | 状态事件立即应用，进度合并 | 不轮询；不实现本地队列；不自行生成状态 |
| `StatusStore` | `health_snapshot`、生命周期状态、事件计数 | 状态变化/按需刷新 | 纯快照，不做持续轮询 |
| `LogStore` | 独立日志层查询/tail | 页面驱动；有界窗口 | 不来自 Core 日志 API；不调用 Core 查询日志 |
| `AppPreferences` | `UserDefaults` | 本地读写 | 仅宿主 UI 偏好，不含业务策略 |

- Stores 在 MainActor 上应用更新并持有只读投影；Views 只绑定 Stores，不直接查询 Core。
- 历史/任务/设备列表保持有界（页大小与内存上限在实现常量中固定）；离屏页可释放，但不得影响分页游标与事件增量。
- Store 的 apply 操作必须是幂等的；删除/撤销事件后，后续迟到的旧更新不得使实体复活。依赖 Core 的实体版本/序号或重新对账判定新旧。

### 5.6 UDF：单向数据流

- 所有业务变更：`UI Intent` → ViewModel 发出 `CoreClient` 命令 → Core 处理 → `CoreEvent`（或查询结果）→ Store 更新 → View 渲染。
- 设置开关、设备权限、任务按钮在等待事件期间只显示处理中状态，不提前改变业务显示值；失败则继续显示 Core 上次确认的状态。
- 示例：切换“暂停剪贴板监听” → ViewModel 调 `update_policy` → Core 更新并发出 `CoreEvent::PolicyUpdated` → `PolicyStore` 更新 → 菜单栏勾选状态与设置页同步变化 → `ClipboardAdapter` 依据策略停止/恢复轮询。Shell 不保存 `isListening` 业务布尔值。
- 设备审批：UI 展示 Core 提供的 6 位短码 → 用户确认 → `approve_peer` → `PeerUpdated` → 设备移入已信任区。UI 不计算短码、不自行把设备标为已信任。
- 写入失败、Core 降级、Keychain 不可用时，UI 保持上一可信状态并提示；不做“先显示成功、后回滚”的业务乐观更新。
- 允许本地立即生效的只有宿主 UI 偏好（主题、窗口位置、侧栏选择、QuickPaste 自动粘贴开关等）；它们不改变 Core 或对端行为。

### 5.7 降级、诊断与可解释失败

- 诊断页展示：Shell/Core 生命周期状态、`health_snapshot` 摘要（服务/网络/Profile 等信息）、Core 与协议版本、绑定期望、`data_root`、当前 `profile_id`（来自 Core）、`logs.db` 路径、Keychain 可用性（仅状态，不显示材料）、最近初始化错误、事件泵与日志队列指标。
- 诊断内容可复制到粘贴板，但必须经 `ClipboardAdapter` 写入（回环抑制生效），不发送到网络、不进入 Core 日志流。
- 降级时：
  - 菜单栏仍可打开主窗口、日志、设置与诊断
  - 剪贴板轮询停止，QuickPaste 显示不可用原因，历史以现有缓存只读展示
  - 恢复/导入/改密/设备审批等操作禁用并说明前置条件
  - 日志层独立工作；Core 日志暂停由 Shell 记录
- 任何降级都不得静默回退到明文密钥、临时数据库、自动重建身份或自动修改策略。
- 诊断信息不包含剪贴板正文、预览文本、口令、密钥、票据 URI 或用户文件内容。

### 5.8 启动对账与事件顺序

- 历史分页与快照读取使用 Core 的 keyset 游标 `(sort_ts_ms, item_id)` 与只读一致事务快照；Store 保留游标，不用本地时间戳充当顺序。
- 启动时的基线查询与事件泵并发：Store 按 Core 提供的序号/版本应用；无版本信息的事件只能作为“重新拉取基线”的提示，不能直接覆盖较新的快照。
- 任何事件流缺口（队列异常、Core 重连、应用唤醒后状态不明）都触发对应实体的重新查询；不通过本地推断补齐信任状态、置顶、删除或任务状态。
- 不接受“Shell 主动周期拉取”作为兜底轮询；对账由明确事件与用户动作触发。

### 5.9 宿主信号（Desktop 常驻模式）

Shell 通过 `on_host_signal` 上报以下信号；不得据此自行改变 Core 任务/策略，只提供观察事实：

| 信号 | 触发源 | 说明 |
|---|---|---|
| `NetworkChanged` | `NWPathMonitor` 路径更新 | 线上/离网、接口切换、计费/受限网络变化。路径 monitor 在后台队列运行；上报时不阻塞。Core 负责连接迁移与重试；Shell 不重建连接 |
| `SystemSleep` | `NSWorkspace.willSleepNotification` | 休眠前上报；Shell 不自行把任务写成暂停；是否回 `Paused{reason:"system_suspend"}` 由 Core 决定 |
| `SystemWake` | `NSWorkspace.didWakeNotification` | 唤醒后上报；由 Core 决定恢复策略；Shell 不自动 `resume` 任务 |
| `WindowVisibility` | 主窗口显示/隐藏/最小化/遮挡状态变化 | 仅用于 Core 的宿主调度信息；不改变菜单栏驻留与剪贴板监听策略 |
| `AppForeground` / `AppBackground` | 应用前后台切换（6 项统一 `HostSignal` 枚举对齐） | 同步非阻塞上报，不改变菜单栏驻留策略 |

- 信号在 Core `Ready` 后上报；进入 `Ready` 时发送一次当前网络与窗口状态。信号处理器只抓取快照并调度异步上报；相同值的连续重复可合并。
- 休眠/唤醒通知在主线程回调中只做轻量转发，不执行阻塞 FFI。
- 窗口隐藏不等于后台停止：菜单栏常驻应用继续轮询剪贴板并按 Core 策略同步；只有 Core 策略或用户显式操作才能暂停。
- 计费/受限网络是否暂停传输是 **Shell 的宿主判断**（Core 不读取网络成本）：Shell 可提供默认关闭的宿主偏好；启用时由 Shell 调用 `control_transfer_task(pause/resume)`，最终任务状态仍由 `TaskUpdated` 渲染。Shell 不因此改动 Core 策略。

---

## 6. 剪贴板适配器与多表示摄入

### 6.1 唯一 `ClipboardAdapter`

- 系统粘贴板的所有读取、写入与回环抑制只存在于 `ClipboardAdapter`；其他层只通过它的语义接口操作剪贴板。
- 底层使用 `NSPasteboard.general`；监听方案为 `changeCount` 轮询：
  - 默认 200ms（可配置范围 150–300ms），在 common run loop modes 下运行，避免拖拽/菜单跟踪期间停摆
  - 去抖 200ms；同一轮多次变化只处理最新快照
  - 轮询定时器只检查 `changeCount`；发现变化后进入适配器内部的异步快照流程
- `NSPasteboard` 的读取按 AppKit 要求在主线程执行；哈希、图像转码、文件流式摄入等耗时工作全部交由后台/数据面完成。主线程不得执行内容哈希、编码或网络/磁盘长操作。
- 轮询由 Core 策略与 `CoreHostService` 状态共同驱动：策略暂停或 Core 非 Ready 时停止；恢复时以当前 `changeCount` 建立新基线，不补采暂停期间的变更。
- 应用启动时以当前粘贴板建立基线，不自动摄入启动前已存在的内容；用户再次复制才产生条目。这样避免登录项启动或崩溃重启时误采旧内容。

### 6.2 多表示模型

`ClipboardAdapter` 识别并保留同一粘贴板快照中的多种表示；不因存在纯文本就丢弃 HTML，不因存在文件列表就丢弃其他可读表示。主类型由 Core 依据表示集裁决。

| 表示 | 粘贴板类型（优先） | 提交 MIME | 说明 |
|---|---|---|---|
| 纯文本 | `public.utf8-plain-text`、`public.plain-text` | `text/plain` | 去除首尾空串后为空则丢弃该表示；正文仍经数据面 |
| 富文本 | `public.html`（首选）；仅提供 `public.rtf` 时适配器尽力转为 HTML | `text/html` | 同时保留纯文本备选；转换失败则保留纯文本，不阻塞文本摄入 |
| 图片 | `public.png`（首选）、`public.jpeg`、`public.tiff` | `image/png`（规范化） | 在后台用 ImageIO/位图转换；优先保留原图质量，避免多次有损编码；不把图片写进控制面 |
| 文件列表 | 多个 `public.file-url` 项 | 文件表示（`rel_name` + 大小） | 只接受普通文件；目录不展开；在安全作用域内读取/提交路径 |

- 每个快照生成元数据：表示描述（MIME、相对名（如适用）、字节数）、主类型提示、预览文本（≤256 字符或按 Core 约定的更小上限）、宿主回环标记。正文不进入元数据。
- 元数据只包含轻量信息；大文本、图片与文件通过数据面。`preview_text` 只用于列表瞬间渲染与搜索代理，不替代正文。
- 图片规范化产生的 `image/png` 仍按普通数据面字节提交；缩略图与 `preview_thumb_hash` 由 Core 生成和维护，Shell 不写 `previews/`。
- 文件列表的 `rel_name` 只取文件名（不构造完整路径用于展示）；路径安全校验归 Core。Shell 不发送对端可指定的任意路径。
- 文件不可读（沙盒未授权、文件已删除、文件 promise 未提供等）时，跳过该文件表示并记录宿主日志；若没有任何可用表示则不产生条目。不得为了读取文件而关闭沙盒或使用越权路径。
- 预览文本截断不得拆断 UTF-8 字符；不要对正文计算业务哈希（内容哈希唯一出口在 Core）。

### 6.3 摄入流程（数据面取回执先行、控制面提交随后）

1. `ClipboardAdapter` 观察到变化并完成去抖与回环检查，在主线程抓取粘贴板表示并在后台做格式规范化。
2. **先调用数据面**：对每个表示调用 `cb_data_ingest_bytes`（文本/HTML/规范化图片）或 `cb_data_ingest_file`（已授权文件），由 Core 流式计算 BLAKE3、落 CAS 并返回 `CbBlobReceipt { lease_id, blake3, size_bytes, durable }`（租约 TTL 30s）。
3. **再调用控制面 `ingest_clipboard_meta`**：携带各表示的 `lease_id`、`blake3_hex`、元数据、预览文本与 `acknowledge_over_soft = false` 提交。Core 在单写者事务内校验采集开关、限额、去重并建立条目、消费租约并发出 `ItemAdded`。
4. **超软限确认**：若返回 `CoreError::SoftLimitExceeded`，Shell 保留租约弹出非阻塞确认（继续提交 / 取消）：用户确认后以 `acknowledge_over_soft = true` 重提交（若 30s 租约过期则重走步骤 2 取新回执）；用户取消或超时则立即调用 `cb_data_release_lease` 释放全部租约。
5. 其他错误（`TooLarge`、`PolicyDenied` 等）通过 `core_error_code` 映射本地化提示并立即释放全部租约；不在 Shell 侧计算内容哈希或补写数据库。

- 控制面与数据面解耦：`ingest_clipboard_meta` 的 DTO 不含正文；数据面不重复做业务策略判断。
- 同一快照的多次尝试必须关联同一摄入标识；竞态（如应用开始退出）时放弃未完成的数据面调用，遵循 `shutdown` 静默闸门。
- 不得为了把大文本塞进元数据而截断后冒充完整内容；超过控制面软约束的正文必须走数据面。

### 6.4 自写回环抑制

- `ClipboardAdapter.write` 在一次原子序列中：`clearContents()` → 写入全部表示 → 读取新的 `changeCount`，记录 `{writtenChangeCount, representationSignature}`。失败时清除登记、不抑制下一次外部变更。
- 轮询发现变化时：
  - 若 `changeCount` 等于/处于本次写入登记，且表示类型/长度/轻量样本签名匹配，则判定为自身回写，直接更新基线并清除登记，不调用 Core。
  - 若变化来自其他应用（`changeCount` 已前进、签名不同或登记已消费），按外部输入处理并清除旧登记。
- 所有 Shell 发起的粘贴板写入都必须走 `ClipboardAdapter`（包括 QuickPaste、配对票据复制、日志/诊断复制）。宿主生成的文本同样登记为自写，不进入 Core 摄入。
- 写入部分失败则视为写入失败：不留下“半份登记”来错误抑制真实的外部复制。
- 回环抑制不是业务去重；Core 仍按自身策略做去重与限额裁决。

### 6.5 写入系统剪贴板与租约

- 粘贴流程（QuickPaste 或历史页）先确保所需表示就绪，再经 `ClipboardAdapter` 写入：
  - 文本/HTML：通过 `cb_data_open_blob_path` + `cb_data_read_slice` 读取为字节，构造粘贴板数据；写入成功后立即释放该租约。
  - 图片：读取规范化 PNG 字节写入粘贴板；不写文件 URL。
  - 文件列表：通过 Core 物化的导出物打开只读租约，写入多个 `file-url` 项；租约在粘贴板被覆盖或应用退出前保持有效。`ClipboardLeaseKeeper` 采用延迟释放与上限保护，避免释放后外部应用仍引用文件导致失败。
- 禁止 Shell 通过 `NSPasteboard` 直接写入未验证内容；写入前必须确认 Core 已就绪（内容表示 Ready）。
- FileList 回填在 App Sandbox 下的接收方读取权限取决于目标应用与系统授权；当前不通过关闭沙盒或把文件复制到未授权共享位置来绕过。此平台限制不影响文本/HTML/图片回填；后续版本以延迟渲染/文件 promise 增强。
- 写入失败（被其他进程抢占、粘贴板不可用）时返回可重试错误；不把失败登记为自写回环。

### 6.6 延迟渲染粘贴（预留）

- 为未来实现“不等待内容就绪即可粘贴”的系统级延迟渲染，预留 `LazyPasteDataProvider`（实现 `NSPasteboardItemDataProvider`）：
  - 只对 Core 元数据已声明、但本机尚未就绪的表示注册 provider；不预先拉正文。
  - 系统请求数据时，provider 通过 `ensure_representation_ready` 走交互优先直通传输；成功后经数据面读取并调用粘贴板项的 `setData`/`setString` 填充分片/数据；失败则不填充并记录宿主日志。
  - provider 不得在系统回调线程阻塞，不得持有未验证内容；粘贴板被覆盖或应用退出时取消进行中的获取并释放租约。
  - 该能力必须由开关控制，默认不启用；启用前需通过交互优先级、超时与失败体验验证。当前基线采用“QuickPaste 显式确保就绪后写入”，不依赖 provider。
- 该预留不改变当前 `ClipboardAdapter` 作为唯一读写入口的事实。

### 6.7 验收

- 复制文本、富文本、图片、多文件分别产生正确类型的条目；HTML 与纯文本同时存在的快照不丢 HTML。
- 自写回填（QuickPaste/历史粘贴/复制票据）不产生新的历史条目；外部应用的复制正常摄入。
- 暂停监听后复制不产生条目；恢复后以新基线继续，不补采暂停期间内容。
- 大图/大文本不进入控制面；数据面调用后缓冲区可立即释放；超过阈值时 UI 不卡顿。
- 文件列表未授权、文件不存在时不崩溃、不越权，失败有日志。
- 50 次启动/退出循环后不再有回调；轮询停止后无残留定时器。

---

## 7. 历史、搜索、置顶与 Lazy Fetch

### 7.1 历史投影与分页

- `HistoryStore` 通过 `list_history` 加载首页和后续页；keyset 游标 `(sort_ts_ms, item_id)` 来自 Core，Store 不自行构造，首拉与翻页遵守 Core 只读一致快照。
- 列表只绑定轻量投影：`preview_text`、缩略图（由 Core 返回的只读路径/句柄加载）、类型、来源设备、时间、大小、置顶、多表示标记与文件数；**渲染列表时不请求正文**。
- 缩略图在后台加载并做有界缓存；离屏条目释放解码图像；不把图片字节保存在 Store。
- 历史事件驱动列表增量更新；删除事件使条目从结果中移除；置顶事件只改条目属性，不触发 FTS 重建（Core 负责）。
- 搜索/过滤条件（类型、设备、时间、置顶）全部传给 Core；Store 不在已加载页上做“看起来正确”的本地全局过滤。
- 分页与内存有界：固定页大小；不预载全部历史；长时间运行后内存不随历史总量增长。
- 列表时间显示由 UTC 转本地时区；排序与游标仍由 Core 决定。

### 7.2 FTS5 有界搜索

- 历史页与 QuickPaste 的搜索使用 `search_history`；Core 执行 FTS5 的 `rowid DESC` 有界候选与回表过滤。Shell 不建立本地全文索引，不把全表结果拉回排序。
- 输入去抖 200ms；每个查询带单调请求标识；较旧响应被丢弃，不能覆盖新查询结果。
- 过滤条件与分页参数交 Core；结果为空、无匹配、查询失败分别显示明确空态/错误态；不显示上次查询的过期结果。
- 搜索期间若条目事件到达，Store 标记结果可能过期并在去抖后重新查询，或在 Core 提供一致游标时增量合并；禁止以不一致的页面拼接结果。
- 性能门禁在 Core：25,000 条历史的多条件 FTS 搜索 p95 ≤ 150ms（`architecture.md` §7.3）。macOS 验收使用同一数据规模和查询集，并验证 UI 不因搜索阻塞主线程。
- QuickPaste 打开时可先展示 Store 中最近的轻量条目；有查询词时改走 `search_history`；不因 QuickPaste 额外建立第二份全文索引。

### 7.3 条目操作

- **置顶**：只通过 `set_item_pinned`；显示值完全来自 Core 的置顶字段与事件。置顶不触发 FTS 更新（Core 的存储规则）。
- **删除（所有设备，默认语义）**：通过 `delete_item`；Core 写 OpLog Tombstone，并带 30 天防复活保留窗口。UI 必须明确告知“将从所有可信设备删除”，需确认；取消则不发命令。离线设备在恢复连接后按 Core 同步语义收敛。Shell 不提供“仅本机隐藏”的删除项。
- **仅清本机缓存**：通过 `evict_item_local_cache`；只清缓存，不删除条目元数据，也不影响其他设备。用于释放本机空间或重新拉取远端内容；`local_source` 是否可清理由 Core 裁决，Shell 不做例外判断。
- 删除/清缓存后的列表变化由事件驱动；UI 不在本地先移除再回滚。
- 置顶/删除/清缓存都不在 Shell 侧触发 FTS 重建、缓存计算或内容哈希。

### 7.4 Lazy Fetch（交互优先直通）

- 展示/渲染前不预取正文；只有用户执行“粘贴/复制/预览需要正文”的操作时，才调用 `ensure_representation_ready`。
- 流程：
  1. 确定要写入系统粘贴板的表示集合；若全部已 Ready，直接走 §6.5。
  2. 否则调用 `ensure_representation_ready`，取得本次获取标识；UI 进入获取中状态。
  3. 消费进度、内容就绪与失败事件；成功后经 `cb_data_open_blob_path`/`cb_data_read_slice` 读取并写入剪贴板；失败展示可重试原因。
  4. 用户取消或 QuickPaste 关闭时调用 `cancel_fetch`；最终状态以 Core 事件为准。
- Lazy Fetch 直接进入统一传输引擎，不经过定向文件任务队列；Shell 不创建任务、不排队、不调整引擎参数。
- UI 可提供“仍在获取”的等待提示；不自行把超时伪造成失败状态。若用户等待过久，可提示并提供取消，失败/成功仍由 Core 事件决定。
- 获取中的内容不得在 Store 中缓存为正文；只保留获取状态与标识。写入后，文本/图片数据由 Pasteboard 持有；文件租赁由 `ClipboardLeaseKeeper` 负责。
- 多个表示必须全部就绪后才执行多格式写入，避免给目标应用一半数据；若其中某个表示失败，显示失败并可重试/取消，不把部分数据静默当完整结果。

### 7.5 验收

- 历史列表只加载元数据，滚动不触发正文拉取；缩略图异步加载、内存有界。
- 搜索请求竞态下显示正确结果；25k 规模下主界面不卡顿；无本地全文索引。
- 置顶/删除/仅清缓存以事件驱动，重启后状态与 Core 一致；默认删除提示明确；不存在“仅本机隐藏”。
- 远端条目粘贴能经直通 Lazy Fetch 回填；取消、失败、重试路径完整；不经过任务列表。
- 数据面租约在粘贴板更换/退出时正确释放；文件租约不被过早回收。

---

## 8. QuickPaste、菜单栏、热键、启动项与窗口

### 8.1 菜单栏常驻

- 使用 `NSStatusItem`；图标为模板图（自动适配深浅色），状态至少区分：正常运行、已暂停监听（Core 策略）、Core Degraded、传输进行中（可选角标/动画）；Tooltip 说明当前状态。
- 菜单至少包含：
  - 打开主窗口、QuickPaste（显示当前快捷键）
  - 剪贴板监听（勾选状态来自 Core 策略；点击发 `update_policy`，等待 `PolicyUpdated` 后改变勾选）
  - 分隔；待确认设备（数量与入口，来自 `PeerStore`）
  - 传输中（数量与入口，来自 `TransferStore`）
  - 分隔；设置、日志
  - 退出（走 §5.3 统一退出流程）
- 菜单项状态由 Stores 派生，不保存菜单本地业务布尔值。Core Degraded 时禁用需要 Core 的动作，但仍可打开主窗口、设置（宿主部分）与日志。
- 关闭主窗口不退出应用；应用继续在菜单栏驻留并维持监听。重新点击 Dock/菜单栏“打开主窗口”恢复窗口。
- 应用保持常规激活策略（Dock 可见、可进入应用切换器）；QuickPaste 面板与菜单弹出不进入 Dock/应用切换器。

### 8.2 QuickPaste 面板

- 形态：`NSPanel` 子类，浮动层级，`nonactivatingPanel`，`canBecomeKey = true`、`canBecomeMain = false`，无常规标题栏；失焦自动关闭；Esc 关闭。面板关闭后不保留键盘焦点。
- 内容：SwiftUI 视图，包含搜索框与历史条目列表（preview、类型图标、来源、时间、置顶、获取/就绪状态）；默认显示 Store 中最近条目，输入后经 `search_history` 刷新。
- 键盘：上下选择；Enter 执行“确保就绪并写入剪贴板”；Esc 关闭；输入即搜索（200ms 去抖）。列表与搜索框都在面板内可键盘操作。
- Enter 行为：
  - 未就绪时先走 Lazy Fetch，显示进度；成功后写入；获取期间不关闭面板。
  - 写入成功后再隐藏面板；若开启了自动粘贴，则恢复此前的前台应用并尽力发送 `⌘V`；否则只写入剪贴板并给出“已复制，按 ⌘V 粘贴”的短提示。
  - 失败则留在面板显示原因与重试/取消；Esc 随时可取消获取。
- 自动粘贴是宿主偏好，默认关闭；开启时检查辅助功能授权，未授权则引导到系统设置，功能降级为“只写入剪贴板”。自动粘贴只发送用户触发的一次粘贴组合键，不模拟其他输入、不读取前台应用内容。
- 前台焦点：记录打开 QuickPaste 时的前台应用；面板关闭后恢复。自动粘贴必须等目标应用恢复前台后再发送；失败时保留剪贴板内容并提示。
- 面板出现在鼠标所在屏幕/前台窗口附近（受屏幕边界约束）；不触发主窗口显示。QuickPaste 不创建历史条目（写入被回环抑制）。
- QuickPaste 关闭/失焦时取消进行中的获取并释放临时租约；不遗留加载任务或订阅。
- QuickPaste 的所有数据来自 Store 与 Core 查询命令；不直接调用 Core/剪贴板（写入统一经 `ClipboardAdapter`）。

### 8.3 主窗口与信息架构

- 主窗口由 AppKit 控制器托管，承载 SwiftUI 视图；侧栏导航包括：
  - **概览**：Core 健康摘要、待确认设备、进行中传输、最近历史与快捷入口
  - **历史**：搜索、筛选、列表、粘贴/置顶/删除/清缓存
  - **设备**：待确认、已信任、已撤销，配对票据导出/导入
  - **传输**：方向/状态筛选、任务列表、接收确认入口、打开目标文件夹
  - **日志**：独立日志层查询、tail、导出、清理、统计
  - **设置**：宿主偏好与 Core 策略分组
- 概览只渲染 Store 数据；不因窗口可见而启动轮询。概览快捷入口复用各页语义；不在概览复制一套状态机。
- 最小化/隐藏/关闭主窗口不改 Core 状态；`applicationShouldHandleReopen` 打开主窗口。窗口位置与侧栏选择属于宿主偏好。
- 登录项启动默认不自动打开主窗口；普通手动启动可打开主窗口。首次运行/未解锁时显示解锁界面。

### 8.4 全局热键

- 使用 Carbon `RegisterEventHotKey`（或等价的系统热键 API），默认 `⌥⌘V`，用户可在设置中录制/更改；保存的是宿主偏好。
- 注册冲突时必须提示用户并提供改键入口；注册失败不影响应用主体、菜单栏与手动打开 QuickPaste。
- 热键生命周期与 Core 生命周期解耦：Core Degraded 时热键仍可呼出 QuickPaste（显示不可用原因）或设置/诊断。
- 热键触发只负责切换面板显示；业务动作仍走命令/事件流。
- 监听应用激活/退出时注销/重注册；避免热键残留。

### 8.5 开机启动

- 使用 `SMAppService` 管理登录项；设置页提供开关与真实状态说明（已启用、需要用户批准、被系统禁用、未注册等）。
- 应用必须在已签名的 `.app` 中（推荐位于 `/Applications`）才能可靠注册；注册失败时显示诊断与说明，不退回未授权的后台代理。
- 登录项启动采用“仅菜单栏、不弹出主窗口”的启动行为，除非用户另行设置；应用随后按 §5.2 启动 Core。
- 系统拒绝/需要批准时提供前往“系统设置 → 通用 → 登录项”的入口与可理解文案；尊重用户禁用，不反复提示或强制恢复。

### 8.6 通知与系统权限

- 使用 `UNUserNotificationCenter`；在首次需要时（有新设备待确认、收到传输请求、传输完成/失败等）请求授权，不在启动时无理由弹窗。
- 通知内容只包含必要元数据（设备展示名、文件数、结果）；不包含剪贴板正文、口令、票据私密字段或文件内容。设备待确认通知不展示 6 位短码，短码在应用内确认界面显示。
- 授权被拒绝时功能降级为应用内横幅/菜单栏角标；不阻塞接收与处理。
- 权限清单：
  - **本地网络**：`NSLocalNetworkUsageDescription` 与 `NSBonjourServices`；服务类型必须与 Core 的 mDNS 发现定义一致。首次发现/监听会触发系统授权；被拒绝时显示诊断，不伪造 peer 在线状态。
  - **摄像头**：仅在二维码扫描功能使用；Info.plist 中提供 `NSCameraUsageDescription`。用户拒绝/无摄像头时改用文本粘贴票据。
  - **辅助功能**：仅自动粘贴使用；属于 TCC 权限，不是 entitlement。未授权时自动粘贴不可用，QuickPaste 仍可只写入剪贴板。
  - **通知**：系统授权；可在设置中查看状态并引导到系统设置。
- 应用不申请麦克风、屏幕录制、通讯录、完全磁盘访问等与本功能无关的权限。

### 8.7 验收

- 菜单栏常驻；主窗口关闭后继续运行与监听；登录项启动不弹主窗口；Dock 点击可恢复主窗口。
- QuickPaste 可热键呼出/关闭；上下/Enter/Esc 完整；失焦关闭；获取中可取消；未授权自动粘贴时只写入剪贴板。
- 热键冲突可提示并可改键；热键失败不影响应用。
- SMAppService 状态展示准确；系统拒绝时有诊断文案；无需后台代理。
- 通知授权可拒绝且不阻塞；本地网络/摄像头/辅助功能权限缺失均有可解释降级。

---

## 9. 设备信任与配对票据

### 9.1 信任状态机与 UI

- 设备以不可伪造的 `EndpointId` 为主键；UI 展示的信任状态来自 `PeerStore`：
  - `PendingTrust`：认证已通过，等待用户批准
  - `Trusted`：已批准，可参与元数据/文件交换
  - `Revoked`：已撤销或拒绝
  - `TrustState` 公开枚举仅包含 `PendingTrust` / `Trusted` / `Revoked`（无 `Unknown` 枚举变体）；未认证的陌生设备不入表、不展示为可协作设备；`PendingTrust` 设备不得接收剪贴板元数据或任务字节
- 设备页分组展示待确认、已信任、已撤销；每项显示 Core 返回的设备名、EndpointId 摘要（可复制）、状态与最近信息；**不显示或存储影子信任状态**。
- 待确认设备到达时：菜单栏/应用内提示、设备页出现待确认项；需用户主动进入确认界面查看 6 位安全短码。
- 短码（SAS）由 Core 生成并推送到 Shell；Shell 不计算、不改写、不比较“自己算出的码”。确认界面提示用户核对两台设备是否显示相同 6 位短码，再执行 `approve_peer`。每台设备仅首次确认一次。
- `ManualApprove` 为默认策略（由 Core 策略决定）：陌生设备必须人工确认。`AutoTrustSameAccount` 由 Core 在新设备认证通过后自动信任并发强通知；Shell 不自行调用 `approve_peer`，但允许用户随时 `revoke_peer`。
- 撤销/拒绝：需要二次确认；`revoke_peer` 由 Core 执行撤销与信任失效。拒绝待确认设备、撤销已信任设备都以 Core 的事件为准；不直接操作密钥/信任目录。
- 已撤销设备再次连接时按 Core 状态机重新进入待处理流程；Shell 不自动批准、不复用旧信任。

### 9.2 每设备策略

- 每设备的 `share_to` / `accept_from` 通过 `set_peer_policy` 修改；显示来自 `PeerUpdated`。
- 关闭分享/接收后，对应方向的剪贴板/任务交换状态以 Core 为准；Shell 不拦截或伪造通信结果。
- 设备策略与全局策略（采集/共享开关、限额、信任模式）互不覆盖；UI 不把两者合并成影子复选框。

### 9.3 跨网首次配对票据

- 票据格式由 Core 生成与校验：`cb-pair://<base64url(cbor(PairTicket))>`，包含 `endpoint_id`、home relay、直连候选地址、过期时间与防重放 nonce（详见 [architecture.md](<docs/architecture.md>) §3.2）。Shell **只按字符串/二维码原样传递**，不解析 CBOR，不手工拼装、不修改有效期。
- 导出：
  - 调用 `export_pair_ticket` 获取 URI 与过期信息；显示二维码与文本；支持复制到粘贴板（经 `ClipboardAdapter`，并受回环抑制）。
  - 二维码使用系统图像生成（CoreImage QR 生成器）；编码原样 URI。界面显示有效期与“同一局域网发现不依赖票据”的说明。
  - 票据 URI 不写入日志、不放入错误消息、不发送到 Core 之外的网络。
- 导入：
  - 文本输入框接受完整 `cb-pair://...`；或使用摄像头扫描二维码（`AVCaptureMetadataOutput`）；扫描失败/无摄像头/无权限时始终保留文本入口。
  - 调用 `import_pair_ticket`；成功不代表已信任：导入仅帮助跨网首次建连，随后仍按 `PendingTrust` 的 SAS 流程审批（或由 `AutoTrustSameAccount` 由 Core 自动信任）。失败时显示 Core 错误，不尝试本地修复格式。
  - 从外部来源粘贴/扫描的票据必须由用户显式确认导入；不做自动监听剪贴板票据并自动导入。
- 票据与局域网 mDNS 互补：同局域网由 Core 零配置发现，跨网首次连接使用票据经 Relay/QNT；之后写入持久化地址簿，重连由 Core 处理。Shell 不维护自己的地址簿或 Relay 选择逻辑。

### 9.4 验收

- `ManualApprove` 下新设备显示 6 位短码；未确认前无剪贴板/任务数据交换；确认后双方进入 Trusted。
- 两端短码一致才可完成审批；拒绝/撤销后立即失效；重启后信任状态与 Core 一致。
- `AutoTrustSameAccount` 下新设备自动入列并有强通知，可随时撤销；Shell 未调用 `approve_peer`。
- 票据文本复制、二维码显示与扫描导入均可完成跨网首次配对；过期/损坏票据给出明确错误；不记录 URI。
- 设备策略修改与事件同步；Shell 重启后无本地影子状态残留。

---

## 10. 定向文件传输（一等能力）

### 10.1 产品模型与入口

- 与 Windows 同级的传输体验：发送文件到可信设备、接收确认、6 状态任务列表、暂停/恢复/取消/重试、断点续传、完成/失败通知、打开目标文件夹。Core 内部执行单队列（全局最多 2 文件、每对端 1 文件并发）；Shell 不实现队列与调度。
- 发送入口：
  - 主窗口/设备页的 `NSOpenPanel` 选择文件
  - 从 Finder 拖拽文件到主窗口或某个已信任设备行（拖到窗口打开发送面板；拖到设备行以该设备为对端发起确认）
  - Share Extension（Finder 分享菜单）把文件复制到 App Group 收件箱；主应用启动/激活/收到扩展信号后消费收件箱并打开发送面板
  - Finder Services 的“发送到 ClipBridge”作为补充入口
- 当前仅发送普通文件，不展开目录；拖入目录时明确提示改为选择文件。多文件任务受 Core 上限约束，超限由 Core 拒绝并显示原因。
- 发送面板显示文件列表、总大小与可信设备选择；无已信任设备时提示先完成配对/审批。只列出 `Trusted` 设备。
- 文件字节永不过 FFI：Shell 只把已授权的源路径/句柄与展示元数据交给 `create_transfer_task`；Core 执行哈希、队列、校验与落点。

### 10.2 Finder 拖拽与分享的授权处理

- 通过 `NSOpenPanel` 或拖拽获得的文件 URL，由 `SourceAccessRegistry` 创建 security-scoped bookmark 并在任务生命周期内保持访问；任务创建与后续读取都依赖该授权。
- 应用重启后：
  - 对仍为非终态的 outgoing 任务，Shell 按本地任务/路径映射重新解析书签并开始访问。
  - 书签失效、文件被移动/删除或用户撤权时，不伪造任务失败/成功；提示用户重新授权；必要时用户用 Core 的重试动作继续。Shell 不修改 Core 任务状态。
- Share Extension：
  - 由系统分享面板调起；只把选中文件复制到 App Group 收件箱并写清单（文件名、时间、来源），不链接 Core、不访问 Keychain、不读取当前策略/设备列表。
  - 主应用在启动、激活及扩展通知时消费收件箱：校验清单、把对应文件作为已授权源交给 `create_transfer_task`（由主应用展示发送面板选择对端）；不复制文件字节进控制面。
  - 收件箱副本在对应任务终态后由 Shell 清理；非终态任务或仍需重试的失败任务保留副本。清理只删除 Shell 自建副本，不触碰用户源文件或 Core 数据。
- Finder Services 入口由主应用打开并转交同一发送流程；不新增第二套任务创建逻辑。

### 10.3 任务列表与状态

六个用户可见状态固定如下，Shell 不新增状态、不改变映射：

| 状态 | UI 含义与操作 |
|---|---|
| `Queued` | 等待/重试中（含等对端接受、等对端上线、退避、等网络、应用重启恢复）；可取消；显示 `reason`（如 `awaiting_accept`、`hashing`、`retry_backoff`、`app_restart`） |
| `Running` | 有文件在传或校验；可暂停/取消；接近完成时按 `reason` 显示“校验中”；显示进度与文件计数 |
| `Paused` | 用户暂停或宿主系统挂起；显示暂停原因（`user` / `system_suspend`）；可继续/取消 |
| `Completed` | 全部文件落盘并校验；可打开目标文件夹（incoming） |
| `Failed` | 不可重试失败或重试耗尽；显示 `error_code`、失败文件数；可重试 |
| `Cancelled` | 任一方取消；终态，可重新发起新任务 |

- 任务动作使用 `control_transfer_task`：`accept`/`reject`（incoming 待确认）、`pause`/`resume`/`cancel`、`retry`（Failed）。按钮可用性依据状态与方向；即使 UI 误发了非法动作，Core 也保持幂等/校验，最终以 `TaskUpdated` 为准。
- 接收确认：incoming 任务在 Core 策略要求手动确认时出现接收面板（对端设备名、文件数/总大小、目标位置）；用户接受/拒绝经 `control_transfer_task` 回传。Core 自动接受策略（若配置）下，Shell 不出现多余确认，任务直接进入后续状态。
- 进度只读 `TransferProgress`/`TaskUpdated`，按任务合并刷新；不逐字节重绘，不轮询 `list_transfer_tasks`。列表仅在启动/重连/首次进入传输页时拉取，之后靠事件增量。
- 详情中的失败原因来自 Core 错误码；Shell 不猜测原因或本地重试传输。重试仅发 `retry` 命令。
- 保存/重命名冲突由 Core 的目标落点策略裁决；Shell 只展示最终结果与目标目录，不自行改名或覆盖用户文件。

### 10.4 目标目录与沙盒落点

- 目标目录策略归 Core（`profile_policy`）；接收任务在接收时快照目标目录。Shell 通过 `NSOpenPanel` 选择目录并更新 Core 策略；不在 Shell 保存第二份“当前目标目录”。
- Shell 为选中的目标目录创建 security-scoped bookmark，并在应用生命周期内保持访问；Core 与 Shell 同进程，写盘时该访问作用域由同一进程持有。应用启动/恢复后 Shell 先重新解析并开始访问目标目录；若书签失效、目录被删除或移动，提示用户重新选择，任务保持 Core 给出的状态（例如 Queued/Failed），不降级为 Shell 自行搬运文件。
- 目标目录可用性异常（无权限、只读、空间不足、书签失效）由 Core 的磁盘守卫/落点校验裁决；Shell 显示 `error_code` 并提示修复。Shell 不写 `staging/tasks/`，不移动、重命名或删除任务文件。
- 打开目标文件夹：仅在 incoming `Completed` 时提供；使用 Core 任务快照/结果中的目标目录或已提交文件路径，调用 `NSWorkspace` 打开/定位。不自行拼接 Profile 内部路径；目录不存在时给出明确错误。
- `evict_item_local_cache` / `trigger_gc(GcScope::Cache)` 等清缓存操作由 Core 负责且不触碰 `staging/tasks/`；Shell 不因为清缓存而取消任务或把任务标为失败。

### 10.5 暂停、恢复、取消与重启语义

- 用户 `pause` → 双方以 Core 状态为准进入 `Paused{reason:"user"}`；跨重启保持暂停，只有用户 `resume` 才回 `Queued`。
- 系统休眠/宿主挂起：Shell 只上报 `SystemSleep`/`SystemWake`；Core 决定 `Paused{reason:"system_suspend"}` 与恢复；不要求用户重新点击继续。
- 应用退出：Core 将非终态任务持久化为 `Queued{reason:"app_restart"}` 并保留暂存与已验组位图；Shell 不把退出写成用户暂停，不在退出时改任务状态。重启后任务列表显示 Core 的恢复结果并自动续传。
- 取消：`cancel` 由 Core 取消在途传输并进入终态；Shell 确认后发命令，不在本地先移除任务。
- 网络变化/重连：由 Core 回 `Queued` 并按位图续传；Shell 不因短暂离网把任务标失败，仅展示 Core 状态与原因。`on_host_signal` 已上报网络变化。
- 用户关闭主窗口/隐藏应用不影响任务；应用退出由 Core 保存恢复状态。所有任务结果与进度由事件驱动，UI 不模拟“本地已完成”。

### 10.6 通知与完成体验

- 收到 incoming 任务请求（Core 要求确认）时显示应用内接收面板；应用在后台/菜单栏时可按通知授权情况提示。通知点击打开传输页或接收面板。
- 任务完成/失败的通知包含设备名、文件数与结果；点击打开传输页/目标文件夹。授权被拒绝时用菜单栏角标与应用内提示。
- 失败通知可提供“重试”入口（发 `retry`）或仅引导到任务详情；不自动无限重试。
- 完成后可从列表打开目标文件夹；文件数/字节进度在事件中更新，不在 Shell 重新计算哈希。

### 10.7 验收

- 拖拽/分享/选择面板均可创建发送任务；可信设备选择正确；未授权源文件有可解释失败。
- 6 状态与 `reason` 显示正确；暂停/恢复/取消/重试/接收/拒绝均以 Core 事件收敛；重复点击幂等。
- 应用退出后重启，任务按 `Queued{reason:"app_restart"}` 恢复并续传；用户暂停跨重启保持暂停；系统休眠/唤醒不误标失败。
- 完成时目标目录出现完整文件；Shell 不搬运/不改名；目标目录书签失效有提示且不产生半文件。
- 打开目标文件夹可用；`evict_item_local_cache` / `trigger_gc(GcScope::Cache)` 不影响在途或暂存任务；通知点击路径正确。

---

## 11. 日志与诊断

### 11.1 日志分层

- **Core 结构化日志流**：Core 只通过 `LogSinkCallback` 输出有界批量的结构化日志（时间戳、级别、模块/类别、`trace_id`、消息、结构化字段/异常）。Core 不暴露任何日志查询、分页、删除或统计接口，也不持有 `logs.db`。
- **独立轻量日志层**：`cb_log_store`（与 `cb_core` 零 Cargo 耦合，统一编入唯一原生静态库 `libcb_core_ffi.a` 导出独立 `cb_log_store` UniFFI namespace）承接 `logs.db` 的落盘与查询。Shell 不自己实现日志 SQLite。
- **宿主日志**：Shell 的 `OSLog` 技术日志与业务操作日志通过同一写入队列汇入日志层；同时保留 `OSLog` 作为系统级诊断输出。
- 日志层必须能在 Core 降级/未就绪时独立工作；Shell 与 Core 日志按同一 Schema 显示在同一日志页。

### 11.2 日志 Schema

最少字段（Core 与 Shell 共用，由日志层落盘）：

| 字段 | 说明 |
|---|---|
| `id` | 日志层生成的单调递增 ID；用于 tail 与分页 |
| `ts_utc` | UTC 时间戳（毫秒） |
| `level` | 统一 5 级 `LogLevel`：`Trace` / `Debug` / `Info` / `Warn` / `Error`（宿主 Critical/Fault 映射为 `Error` 并在 `fields_json` 附 `{"severity":"critical"}`） |
| `component` | `Core` 或 `Shell` |
| `category` | 稳定前缀，如 `Core.Net`、`Core.Tasks`、`Shell.Tray`、`Shell.Clipboard`、`Shell.QuickPaste`、`Shell.Transfers`、`Shell.Keychain`、`Shell.LogStore` |
| `message` | Core 日志恒为中性技术英文，宿主日志可本地化；不得含正文/口令/密钥/票据 |
| `exception` | 可空；经过脱敏的异常/错误摘要 |
| `props` | 可空的结构化属性（`item_id`、`transfer_id`、`task_id`、`peer_id`、窗口状态等）；不得含内容 |

- 时间统一按 UTC 落库，显示时转本地时区；日志级别与 Windows 日志页语义保持一致。
- `category` 一旦发布不得随意改名；新增类别沿用稳定前缀。

### 11.3 写入路径

- Core 日志回调：Shell 在回调中只复制有界批量的记录并入队，不写盘、不调用日志层；由 `LogBridge` 的后台写入任务批量追加。
- 宿主日志：`AppLogger` 统一入口，物化消息/字段后入有界队列；满队列时严禁阻塞 Core 回调或业务线程，统一按**先丢 `Trace`/`Debug`、再丢最旧记录**的非阻塞策略丢弃并记录内部 `Warn` 丢弃计数。
- 统一写入队列：日志桥把 Core 与 Shell 两路按到达顺序合并，提交给日志层；日志层负责 SQLite 写入，Shell 不在主线程写库。
- 失败降级：
  - 日志层不可用/初始化失败时，宿主日志继续写 `OSLog`；事件与 Core 日志在内存做有界暂存并在恢复后尽力补写；界面显示“日志层不可用”与计数。
  - 不因日志失败阻塞业务、不让 Core 回调等待磁盘；不建立第二个正式日志数据库。
  - 仅对 Trace/Debug 做丢弃；Warn 及以上在降级时至少有 `OSLog` 输出作为系统诊断。
- 日志层关闭时需要刷新队列（有界等待），避免退出时静默丢失关键错误；具体等待上限作为实现常量并记录诊断。

### 11.4 OSLog 与系统诊断

- 宿主技术日志使用 `Logger(subsystem: "Ryan416.ClipBridge", category: ...)`，支持 Console.app/`log collect` 诊断。
- Core 日志流按级别镜像到 `OSLog`（Warn/Error/Critical 必镜像；Info 及以上可按配置镜像；Trace/Debug 主要落 `logs.db`），避免日志量过大冲击系统日志。
- 使用 OSLog privacy 标注：路径、用户文件标识、端点信息等按需标为 `private`；剪贴板正文、口令、密钥、票据 URI 永不进入任何日志。
- `OSLog` 保留为系统级诊断输出，不被 `logs.db` 取代；日志层故障时它是排障备份。

### 11.5 Logs 页面

- 原生 SwiftUI 列表/表格（不使用 WebView）；按时间范围、最低级别、关键字、component 过滤；支持分页与 after_id 增量 tail；支持暂停 tail、清空筛选、复制当前日志（经 `ClipboardAdapter`）。
- 页面可见时才进行 tail 查询，页面隐藏/关闭立即停止订阅；内存只保留有界窗口（例如最近 2,000 条），滚动历史由日志层分页读取。
- 导出：用户选位置（`NSSavePanel`）后流式导出当前查询结果，支持 JSONL 与 CSV；不一次性拉全库到内存。导出内容使用脱敏后的日志字段。
- 清理：调用日志层 `delete_before`，只作用于日志层目录；执行前确认；可重复执行；清理后刷新统计。不得触碰 Core 数据根。
- Stats：总条数、磁盘占用、各来源/级别计数（由日志层提供）。日志层 API 的精确名称以 `cb_log_store` 定义为准。
- 日志保留期为宿主偏好（默认 7 天，可在设置中调整）；应用启动时执行一次清理，运行期间每日一次。清理仅作用于 `~/Library/Logs/ClipBridge/`。

### 11.6 诊断信息与隐私

- 诊断页/复制诊断包含 §5.7 所列字段；可附带最近 N 条日志摘要，但必须脱敏。
- 日志与诊断不记录：剪贴板正文/预览、账号口令、`DeviceKey`/私钥/`SpaceKey`、`AccountRootKey`、配对票据 URI、身份迁移包口令、文件内容、完整分享文件路径（如需要只记录 basename 或哈希前缀）。
- 安全错误与认证失败可记录稳定错误码与端点摘要，便于排障；不记录可被用来冒充的密钥材料或票据内容。

### 11.7 验收

- Core 与 Shell 日志同屏可检索；Core 不暴露日志查询接口；日志写入不在 Core 回调线程。
- Logs 页 tail 不阻塞 UI；页面 10 分钟 tail 后内存有界；页面隐藏后停止查询。
- 导出/清理/统计正确；保留期清理只影响日志层目录；日志层故障时仍可在 OSLog 看到宿主日志，Warn 及以上不丢失。
- 日志脱敏测试通过：正文/口令/密钥/票据不出现在日志与导出的数据中。

---

## 12. 密钥、Keychain、Profile 与账号安全

### 12.1 每 Profile 独立 `DeviceKey`

- 每个 Profile 独立随机生成一份 Ed25519 `DeviceKey`；公钥即 `EndpointId`/`DeviceId`。同机多账号在网络层不可关联。
- `DeviceKey` 私钥仅由 Keychain 保管与 Core 内存持有；不得写入 `UserDefaults`、配置文件、日志、备份的普通文件或控制面 DTO。
- Keychain 项契约：
  - `kSecClass = kSecClassGenericPassword`
  - `kSecAttrService = "clipbridge/profile/<profile_id>/device_key"`
  - `kSecAttrAccount = "device_key"`
  - `kSecAttrAccessible = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`；`kSecAttrSynchronizable = false`（不 iCloud 同步、仅本机）
  - 不进行 iCloud Keychain 共享；不导出为普通文件
- `profile_id` 来自 Core；Shell 不生成、不推测。`KeychainKeyStore` 按 provider 请求中的 Profile 标识构造服务名。
- Keychain 项可随 Profile 的受支持生命周期由 Core 经 provider 写入/替换；Shell 不在自己的流程中删除 `device_key`。用户手动在系统 Keychain 中删除导致身份不可用，属于用户操作，Shell 只报告失败。
- Keychain 被锁定/拒绝/不可用时，Core 进入错误/降级；Shell 给出“钥匙串不可用”说明并允许重试，绝不使用明文文件或新身份兜底。

### 12.2 `KeyStoreProvider` 实现与启动注入

- `KeychainKeyStore` 实现 `crates/cb_core_ffi` 定义的 `KeyStoreProvider` 回调接口（生成绑定）；它只负责按 Profile 读取、保存 Core 提供的 Ed25519 私钥材料，以及 Core 在受支持的身份导入/恢复流程中指示的替换。不得实现 Shell 主动发起的删除逻辑。
- 启动时：Shell 先构造 `KeychainKeyStore`，随启动配置注入 `CoreClient.new`；Core 在初始化/解锁时按活跃 Profile 通过该 provider 读取或生成 `DeviceKey`。从 Shell 视角，启动注入的是 provider 与凭据上下文，私钥不在 Shell 的配置对象/文件中流转。
- `KeychainKeyStore` 由 Core 后台线程同步调用，必须线程安全、可重入、**严格同步非交互**：绝不切回 `@MainActor`、绝不触发 Touch ID/UI 弹窗（Keychain 项不得加阻断后台读取的交互 ACL）；异常直接返回 `CoreError::KeyStoreFailure`。
- `KeyStoreProvider` 不使用普通文件/`UserDefaults` 作为后备；不使用 `device_id`/网卡地址等可伪造或易变标识。
- **严禁**：Shell 自生成 UUID `device_id`、自行生成/替换 `DeviceKey`、把私钥写入配置、通过 Shell 直接删除 `device_key` 或 Profile 目录、直接修改信任库。
- 身份导入包时，Core 会要求 provider 保存导入的 `DeviceKey`；这是唯一由 Core 指令驱动的替换路径，必须先经过用户的导入确认。provider 不得在其他场景被 Shell 调用。

### 12.3 账号口令与改密码

- 账号口令的创建/输入由 Shell 收集；按 [ADR-003](<docs/adr/003-account-password-entropy.md>) 在 Shell 做创建/修改时的长度与熵门槛提示，Core 仍做最终校验。口令不写日志，不放在普通配置中。
- 自动解锁：默认提供“在此 Mac 上保持登录”，Shell 可把账号登录凭据存入 Keychain 的独立项（建议服务名 `clipbridge/profile/<profile_id>/account_credential`，使用与 `device_key` 相同的仅本机/仅首次解锁后可访问属性）。它与 `DeviceKey` 分开；关闭自动解锁只删除这一 Shell 自管的凭据项，不触碰 `device_key`、`SpaceKey` 或 Profile。关闭后每次启动由用户输入口令。
- 改密码流程（设置 → 安全）：
  1. 用户输入当前口令与新口令；Shell 校验新口令门槛并确认；全程使用安全输入框，不记录输入。
  2. 调用 `rotate_account_password`；Core 校验旧口令，重新派生 `AccountRootKey`，对随机 `SpaceKey` 重新 Wrap（带 `space_epoch`/`space_key_id` 语义），**零全量重加密**；`RecoveryKey` 包裹关系由 Core 按其规则处理。Shell 不接触 `SpaceKey` 或任何密钥材料。
  3. 成功后，若启用了自动解锁，Shell 原子更新 `account_credential`；更新失败时提示“密码已修改但自动解锁凭据更新失败，下次请手动输入新口令”，不回滚 Core 的修改。
  4. 失败（旧口令错误、Core 不可用等）时保持原状态并显示明确错误；口令输入框清空，不写入日志。
- `RecoveryKey` 采用 160-bit（20B）**Crockford Base32（32 字符，输入归一化 `I/L→1`、`O→0`）**，仅创建时展示一次；当其他已信任设备离线改密导致本机收到 `CoreEvent::AccountPasswordRotated { endpoint_id }` 时，引导用户校验/更新本机口令或通过 `CoreAuthMode::RecoverWithKey` 恢复。
- 改密码与设备身份无关：不改 `DeviceKey`/`EndpointId`，不需要其他设备重新审批；与导出身份迁移包相互独立。Shell 负责在 UI 中澄清二者差异。

### 12.4 数据备份与加密身份迁移包

两类导出必须使用不同入口、不同文案、不同风险提示，不得混用：

| 类型 | 内容与恢复语义 | Shell 流程与约束 |
|---|---|---|
| **数据备份**（`export_data_backup` / `restore_data_backup`） | Profile 数据（数据库与 Core 决定的可选对象，支持可选加密口令 `passphrase`）；**不包含设备身份密钥**。恢复到新机时得到新的 `DeviceKey` 身份（新 `EndpointId`），原有信任关系需要重新建立 | 明文导出前展示高风险提示；**恢复在运行中的 `CoreClient` 上直接调用**（Core 先校验再排空替换并切至 `Stopped`，Shell 随后重建客户端；校验失败原会话不变）。向用户明确“恢复后是新的设备身份，需要重新配对/审批” |
| **加密身份迁移包**（`export_identity_bundle` / `import_identity_bundle`） | 用户独立口令加密的 `DeviceKey` + Profile；导入后延续原 `EndpointId` 与信任关系。口令不是账号口令也不保存 | 导出/导入均弹出口令安全输入框；不保存/不显示/不写日志。**导入在运行中的 `CoreClient` 上直接调用**，二次确认后由 Core 校验、排空并经 `KeyStoreProvider` 写入 `DeviceKey` 后切至 `Stopped`，Shell 随后重建客户端；校验失败保留原 Profile/密钥不变 |

- 备份/恢复/身份迁移的“选择文件/目录”使用 `NSOpenPanel`/`NSSavePanel` 与安全作用域书签；不越权访问。
- 数据备份恢复或身份导入后，Shell 不自动修改 Keychain 中未由 Core 指示的项目；数据备份不会携带设备密钥；身份迁移包导入后的密钥写入由 Core 指令完成。
- Shell 严禁以“恢复/导入”为名直接覆盖、删除或重命名 Profile 目录；这些操作由 Core 在持有 `.profile.lock` 时完成。
- 两类流程在失败时都保留原数据；错误信息不泄漏包内容/口令。
- 导出的数据备份/身份迁移包文件不写入日志，不出现在应用的缓存/日志目录中；由用户选择的位置管理。

### 12.5 禁止清单（安全红线）

- 不自行生成或上报 `device_id`/`EndpointId` 作为身份；不把 `device_name` 当作身份。
- 不读取、返回、记录 `DeviceKey` 私钥材料（除 provider 与 Core 的必要传递边界）。
- 不删除/重建 `device_key`、信任库、Profile 目录；不绕过 Core 重置身份。
- 不直接写 `state.db`、`blobs/`、`outbox`、`exports/`；不以文件系统手段完成 Core 应负责的落点/校验。
- 不在 Shell 中保存 `SpaceKey`、`AccountRootKey` 或口令明文；不把账号口令放进业务策略/启动配置日志。
- 不把密钥、口令、票据或剪贴板正文输出到日志、诊断、通知或错误信息。

### 12.6 验收

- 每个 Profile 对应独立 Keychain 项；同机两个 Profile 的 `EndpointId` 不同；重装应用后仍能读取同一 Keychain 身份（用户未删除时）。
- 缺失 Keychain 项/锁定/拒绝时进入可诊断降级；永不生成新身份、不写明文。
- Shell 不生成 UUID 身份；`KeyStoreProvider` 只在启动注入与 Core 身份导入时被正确使用。
- 改密码只重 Wrap `SpaceKey`、无全量重加密；成功后自动解锁凭据更新；失败提示准确；设备身份不变。
- 数据备份恢复后为新设备身份，信任需重新建立；身份迁移包导入后保留 EndpointId 与既有信任；失败不破坏原数据。
- 这两类导出在 UI/文案/流程上明确区分；口令/密钥不出现在日志与剪贴板历史中。

---

## 13. 设置与策略（UDF 落地）

### 13.1 Core 权威策略（唯一真相）

以下内容归 Core `profile_policy` / `trusted_peers`，Shell 通过 `get_policy` / `update_policy`、`set_peer_policy` 等命令修改，并只从 `CoreEvent::PolicyUpdated` / `CoreEvent::PeerUpdated` 渲染：

- 剪贴板采集开关、全局共享开关、每设备 `share_to` / `accept_from`
- 软/硬大小限额、历史保留、缓存容量、GC 配额
- 首连信任策略：`ManualApprove` / `AutoTrustSameAccount`
- 定向传输接收策略（手动确认/自动接受）、目标目录、磁盘/任务配额
- 网络策略 `NetworkPolicy`：`network.mdns_enabled`、`network.relay_mode`（`Disabled`/`Default`/`Custom`）、`network.relay_custom_urls`（最多 8 个 HTTPS URL），热更新生效
- 软限额确认阈值（`limits.soft_*` 设为 `0` 表示跳过软限额确认）
- 其他由 Core 定义的领域策略

Shell 不保存以上任何字段的本地副本/默认值；策略读取失败时显示不可用状态，不用 Shell 默认值代替。

### 13.2 宿主 UI 偏好（仅 Shell）

`UserDefaults` 保存且不同步：

- 外观、窗口位置/尺寸、侧栏选择
- 全局热键、登录项启动行为（静默/显示窗口）、主窗口关闭行为相关的宿主偏好
- QuickPaste 自动粘贴（含辅助功能引导）、最大显示条数/过滤偏好（仅显示层）
- 通知开关（系统授权另算）、日志保留天数
- 计费/受限网络下暂停传输的可选宿主偏好（默认关闭；仅通过 Core 任务命令生效）
- 诊断/日志页的显示偏好

这些偏好不与 Core 策略合并，也不通过 `update_policy` 修改业务策略。

### 13.3 设置页结构

- **通用**：启动项（`SMAppService` 状态）、热键、外观、QuickPaste 自动粘贴、通知入口、日志保留天数。
- **剪贴板与同步**：Core 采集/共享开关、限额、超限行为（只读 Core 状态或按 Core 命令修改）、目标设备规则入口；所有控件等待策略事件确认。
- **设备与信任**：`ManualApprove` / `AutoTrustSameAccount` 选择（Core 策略）、待确认设备提示、每设备策略入口（复用设备页）。
- **传输**：接收策略、目标目录（Core 策略 + Shell 书签授权状态）、配额/磁盘状态。
- **存储与维护**：缓存/历史/GC 配额、`trigger_gc` 维护动作。
- **安全**：账号改密码、数据备份/恢复、身份迁移包导出/导入、自动解锁凭据开关、设备身份只读摘要与 Keychain 状态；不提供壳侧删除密钥/Profile 的按钮。
- **关于与诊断**：版本、核心版本/协议、数据根与日志路径、复制诊断、OSLog 使用说明。

### 13.4 策略更新流程与错误

1. 设置页用 `PolicyStore` 的当前值渲染；用户修改控件。
2. ViewModel 校验本地输入格式（如数值范围）后发 `update_policy`，控件进入处理中。
3. Core 校验/持久化并广播 `PolicyUpdated`；Store 更新；控件显示 Core 新值。
4. 失败：显示 Core 错误；控件继续显示 Core 上次确认值；不使用本地值“先保存后覆盖”。
5. 其他事件（如 `PeerUpdated`）独立更新对应区域；屏幕不出现“前端自己推断出的新策略”。

- 目标目录改变通过 Core 策略完成；Shell 同时更新自己的书签授权，并在策略事件后刷新目录/权限状态。书签失效时提示重新授权，不静默改成其他目录。
- 删除/缓存/置顶等条目操作不是设置策略，但同样遵守命令—事件模型。

### 13.5 验收

- 所有业务开关/限额没有本地影子字段；重启后显示 Core 值；模拟 Core 返回失败时 UI 不保留未确认值。
- 设备策略、信任模式、目标目录修改均经事件回推；Shell 自己不写数据库。
- 宿主偏好重启后保留且不影响 Core；日志保留只影响日志层。
- 清缓存/GC 不触碰任务暂存、密钥或 Profile 数据，且操作结果可解释。

---

## 14. 构建、CI、签名与发布

### 14.1 本地构建与绑定生成

1. 构建唯一原生静态库 `libcb_core_ffi.a`（内含 `{cb_core, cb_log_store}` 双 UniFFI namespace；CI 基线 `aarch64-apple-darwin`，正式发布 `arm64 + x86_64` `lipo` Universal），并用锁定 `uniffi = "=0.31.0"` 同版本 `uniffi-bindgen` 生成 Swift 绑定。
2. 将生成的 Swift/桥接文件写入 `Generated/` 并提交；不在 Xcode 构建阶段隐式生成。
3. 用 Xcode 以 Swift 6 编译 App、Share Extension 与测试；链接上述静态库。
4. 运行 XCTest（CoreHost/EventPump/适配器/Store/集成）与少量 UI 测试。
5. 做基础冒烟：启动/退出、`shutdown` 后零回调、长操作期间并发查询、文本摄入与回填、Keychain Profile 隔离。
6. 验证无动态 FFI 加载、无手写业务映射；所有 `NSPasteboard` 访问只在 `ClipboardAdapter`。

### 14.2 CI 门禁

CI 的 `macos` 任务使用真实 Xcode App target，至少包含：

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（Rust 侧通用门禁）
- 锁定 `uniffi = "=0.31.0"` / `uniffi-bindgen 0.31.0` / `uniffi-bindgen-cs v0.11.0+v0.31.0`（SHA `e10ce410eb3a10cc19c7928b93ea8d84e038c034`）；生成 `{cb_core, cb_log_store}` 双 namespace Swift 绑定；差异检查失败即红
- `xcodebuild build` 与 XCTest，Swift 6 严格并发编译；日常 CI 关闭签名/公证
- 执行 §16 的核心自动化测试子集：生命周期/静默闸门、数据面 32 MiB 往返、长操作并发查询、日志层合并与脱敏、Keychain 隔离
- 生成绑定与 Rust 库来自同一锁文件/同一次提交；不允许手改生成文件后绕过差异检查
- 禁止新增手写 FFI 胶水、动态加载或控制面大载荷字段（代码评审 + 静态检查）
- 日常 CI 不构建/公证安装包；发布由显式手工流程触发，不自动派发

具体流水线结构与平台入口脚本的维护约定见 [docs/ci-architecture.md](<docs/ci-architecture.md>) 与 [AGENTS.md](<AGENTS.md>)。

### 14.3 代码签名、Hardened Runtime 与 Notarization

- App 与 Share Extension 使用 Developer ID Application 证书；发布构建开启 Hardened Runtime 并包含正确 entitlements；不包含 `get-task-allow`。
- 发布配置的 entitlements 基线：
  - App target：`com.apple.security.app-sandbox`、`com.apple.security.network.client`、`com.apple.security.network.server`、`com.apple.security.files.user-selected.read-write`、`com.apple.security.files.bookmarks.app-scope`、`com.apple.security.application-groups`（Share Extension 共用）；使用摄像头扫描二维码时加 `com.apple.security.device.camera`；仅当默认交付目录选在 Downloads 时使用 `com.apple.security.files.downloads.read-write`。
  - Share Extension：`com.apple.security.app-sandbox`、`com.apple.security.files.user-selected.read-only`（读取用户分享的文件）、`com.apple.security.application-groups`；不授予网络、Keychain、摄像头权限。
  - Info.plist：`NSLocalNetworkUsageDescription` 与 `NSBonjourServices`（服务类型必须与 Core mDNS 发现一致）、`NSCameraUsageDescription`；如使用 Downloads 目录，补 `NSDownloadsFolderUsageDescription`。
  - 不为省事关闭 App Sandbox，不添加与功能无关的 entitlement 或 Hardened Runtime 例外；不使用 JIT 例外。
- 签名顺序：先签 Share Extension，再签 App（含嵌套可执行文件/扩展），确保 `codesign --verify --deep --strict` 通过。
- Notarization：
  1. `xcodebuild archive` 生成 `.xcarchive`，导出 `.app`
  2. 对 `.app` 做 Developer ID 签名（或使用 Xcode 自动归档签名）
  3. 生成压缩包或 DMG，调用 `xcrun notarytool submit --wait`
  4. 通过后 `xcrun stapler staple` 对 `.app`（及 DMG）装订公证票据
  5. `spctl -a -t exec -vv` 与 `codesign --verify --deep --strict` 验证
- 分发件包含 Universal `.app`，以及可选的已签名/已公证 `.dmg`；DMG 也执行公证与装订。
- 登录项（`SMAppService`）要求应用以已签名形态安装（推荐 `/Applications`）；发布说明需提示用户首次打开与登录项批准。
- 发布为显式手工流程；不因测试 CI 自动触发发布，不修改签名/公证环境来“测试”。版本号由维护者提交维护。

### 14.4 发布前检查

- entitlements 与 Info.plist 针对发布配置核对：沙盒、网络、用户选择文件、书签、Downloads（如使用默认目标目录）、App Group、摄像头与本地网络用途说明。
- 生成绑定版本、Core 版本与应用版本一致；无调试构建开关或测试 Keychain 服务前缀。
- 启动/退出/恢复/导入/改密/配对/传输/日志的验收清单通过；干净 macOS 环境安装与登录项测试通过。
- 卸载后无残留后台进程/LaunchAgent；应用不写入 Core Profile 外的业务数据。

---

## 15. 里程碑（对齐 M0–M4）

### 15.1 与全局里程碑的对应

| 全局里程碑（`architecture.md` §9.2） | macOS 外壳目标 | 验收门禁 |
|---|---|---|
| **M0 基础骨架与 FFI 探针**（全局映射见 [工程计划](<docs/engineering-plan.md>)） | 建立 macOS 目标目录与 App/Extension target 骨架；接入 `uniffi = "=0.31.0"` `{cb_core, cb_log_store}` 双 namespace Swift 生成与 `libcb_core_ffi.a` 静态链接；Swift 6 编译；`CoreHost`/事件泵/日志桥骨架；`KeychainKeyStore` 原型；数据面五原语探针；CI 接入 | 生成绑定编译通过且差异检查稳定；`new`/`shutdown` 50 次循环且返回后零回调；32 MiB 字节经数据面往返（非 JSON/Base64）；长操作期间并发查询证明无全局 FFI 锁；菜单栏 App 可启动 |
| **M1 安全组网 + 剪贴板闭环** | 可在 Core M1 就绪后并行推进 macOS 消费端：`CoreHost` 生命周期、事件泵、Stores、文本剪贴板摄入、历史/搜索基础、菜单栏/热键/QuickPaste 文本路径 | 文本复制→历史→粘贴闭环；自写回环抑制；QuickPaste 热键可用；Core 降级仍可诊断。**不替代全局 M1 门禁** |
| **M2 统一 bao-tree 传输引擎 + 定向任务** | 可提前联调 macOS 的传输 Store/UI 原型与源文件授权；正式收口在 M3 | 以 Core M2 接口就绪为前提；不单独替代全局门禁；不做壳侧字节校验 |
| **M3 多端薄壳升级** | **macOS 完整基线**：多表示剪贴板、历史/FTS/置顶/删除/仅清缓存、Lazy Fetch、QuickPaste、菜单栏/热键/登录项/通知、设备信任与 6 位短码、配对票据、定向文件传输、日志层与 OSLog、设置/UDF、Keychain/改密/备份与身份迁移、签名与公证流程 | §16 的完整验收清单；生成绑定与 CI 全绿；真实 Core 集成的关键流程通过；`.app` 公证验证通过 |
| **M4 云端 E2EE Sync 与设备分组** | macOS 后续：Space/多空间 UI、云端 Sync Adapter 配置与状态、延迟渲染粘贴预留能力的正式启用评估；不改变任务状态机 | 随后续核心能力开启；沿用本规格的 UDF、日志与密钥边界 |

### 15.2 M3 内 macOS 批次（实施细分）

| 批次 | 交付 | 验收要点 |
|---|---|---|
| **M3.1 壳工程与桥接** | App/Share 工程、`Generated/`、静态库链接、`CoreBridge`、`CoreHostService`、`EventPumpService`、`DataPlaneBridge` | 生命周期、回调闸门、无粗锁、绑定差异检查、Swift 6 零警告目标 |
| **M3.2 Stores 与对账** | 全部 Stores、启动基线、事件顺序/幂等、降级与诊断 | 事件/查询并发不发生回退；关键事件不丢；进度合并 |
| **M3.3 剪贴板适配器** | 唯一 `ClipboardAdapter`、轮询/去抖、多表示、回环、FileList 授权、写入与租约 | §6.7；大载荷不经控制面；自写不 ingest |
| **M3.4 历史/搜索/操作** | 列表与过滤、FTS5 有界搜索、置顶、删除（Tombstone）、仅清缓存、详情/状态 | §7.5；25k 搜索 p95 门禁；无“仅本机隐藏” |
| **M3.5 Lazy Fetch 与 QuickPaste** | 确保就绪/取消/失败重试、粘贴租约、`NSPanel`、键盘/焦点、自动粘贴降级 | 获取中取消；失焦关闭；不经过任务队列；权限降级 |
| **M3.6 设备与配对** | 信任状态 UI、SAS 审批/拒绝/撤销、自动信任策略、票据导出/二维码/文本/扫描、每设备策略 | §9.4；短码来自 Core；票据不解析、不记录 |
| **M3.7 定向文件传输** | 拖拽/分享/服务入口、App Group 收件箱、授权书签、发送/接收面板、6 状态列表、控制动作、打开目标文件夹、通知 | §10.7；重启/休眠恢复；不壳侧搬运字节 |
| **M3.8 日志/设置/密钥** | `cb_log_store` 日志页、OSLog、设置页 UDF、Keychain provider、改密、备份/恢复、身份迁移 | §11.7、§12.6、§13.5；日志层故障降级；无明文密钥 |
| **M3.9 发布与回归** | 签名、公证、DMG、登录项/权限手工矩阵、干净环境安装验证 | `codesign`/`spctl`/`stapler` 通过；无残留后台进程；发布清单完成 |

- M3.1–M3.2 应在其他平台壳收口前尽早完成，以便 M3.7/M3.8 只做消费端与体验工作。
- M3 之前不得把 macOS 的“测试通过”作为全局 M1/M2 门禁的替代；M3 之后 macOS 与其他平台共享同一协议与存储回归标准。

---

## 16. 测试与验收

### 16.1 测试分层

- **单元测试（XCTest）**：宿主偏好；回环登记与匹配；快照表示分类/截断；日志脱敏与保留；源/目标书签登记；Store 的幂等 apply 与顺序丢弃；错误映射；策略不本地写入。
- **集成测试（真实 Core）**：`new`/`shutdown` 生命周期；`shutdown` 后回调计数为零；数据面五原语；文本/HTML/图片/文件列表摄入；历史分页/FTS/置顶/删除/仅清缓存；Lazy Fetch 取消/失败/重试；信任审批与配对票据；传输 6 状态与控制动作；日志层合并；Keychain Profile 隔离与 provider；改密；备份恢复/身份迁移。测试使用独立服务前缀/临时数据根，不改动真实用户数据与生产密钥。
- **UI/手工测试**：菜单栏与 Dock 行为；QuickPaste 热键、键盘、焦点/自动粘贴；拖拽与分享；登录项；通知；本地网络/摄像头/辅助功能权限；书签失效；系统休眠/唤醒；干净环境安装与卸载。
- **性能测试**：启动/后台 CPU、QuickPaste 打开延迟、历史滚动、Search 25k p95、日志 tail 内存、数据面 32 MiB 大对象响应、并发查询延迟。测量只作为门禁/记录，不在 CI 中抢占业务资源。

### 16.2 关键验收清单（M3 完成时）

- **生命周期**：连续 50 次 init/shutdown 稳定；`shutdown` 返回后零回调；缺 Keychain/Profile 锁/库异常进入 Degraded 并可解释；退出流程不丢任务状态、不删数据。
- **FFI**：29 个 `CoreClient` 方法均按用途接入或有明确未用记录；无手写业务 FFI；数据面仅五原语；无 `JSON`/`Base64` 大载荷；无全局 FFI 粗锁；生成绑定差异检查通过。
- **剪贴板**：文本、HTML、图片、FileList 完整；自写回环抑制；暂停/恢复正确；大载荷不卡 UI；沙盒下文件不可读有降级。
- **历史**：轻量投影、分页与事件一致、FTS 有界、置顶、默认全设备删除（Tombstone）与仅清本机缓存语义正确；无“仅本机隐藏”。
- **Lazy Fetch/QuickPaste**：按需拉取、取消、重试、失败提示；快速呼出与键盘操作；无权限自动粘贴降级；焦点恢复。
- **设备**：PendingTrust/6 位短码/ManualApprove/AutoTrustSameAccount/撤销；票据文本复制、二维码、扫描与跨网导入；Shell 不计算短码。
- **传输**：6 状态、单队列结果由 Core 呈现、暂停/恢复/取消/重试/接受/拒绝；拖拽/分享创建；重启续传、休眠恢复；打开目标文件夹；Shell 不搬运任务文件。
- **日志**：Core+Shell 同屏、tail/FTS/导出/清理/统计；OSLog 保留；日志层故障降级；脱敏验证。
- **密钥与安全**：每 Profile 独立 Keychain DeviceKey；Keychain 不可用降级；无明文、无 UUID 自生成、无壳侧删除；改密只重 Wrap SpaceKey；数据备份与身份迁移语义区分；恢复/导入失败不破坏原数据。
- **宿主体验**：菜单栏常驻、关闭主窗口不退出、登录项、热键改键、通知、权限矩阵与诊断复制；启动/退出无残留后台。
- **发布**：Swift 6 构建通过；Universal；签名、Hardened Runtime、公证、staple 与 `spctl` 验证；干净环境安装运行通过；卸载后无残留进程。

### 16.3 性能与资源目标

- 菜单栏后台空闲 CPU < 0.5% 单核（不含剪贴板轮询的瞬时极短检查）；事件驱动，无 Core 周期轮询；剪贴板轮询保持 200ms 级且仅比较 `changeCount`。
- 主窗口首屏不被 Core 初始化阻塞；QuickPaste 使用 Store 已有数据时打开 ≤ 100ms；历史滚动使用轻量投影与异步缩略图，不因拉取正文卡顿。
- 历史/日志页面内存有界；日志 tail 停止后不残留订阅；数据面大对象后台处理；应用退出可及时完成。
- 25,000 条 FTS 搜索 p95 ≤ 150ms（Core 门禁）；本机小文本复制到网络广播的 p50/p99 由 Core 预算保证，Shell 侧不额外阻塞。

---

## 17. 风险与缓解

| 风险 | 表现 | 缓解 |
|---|---|---|
| Swift 6 与生成绑定的 Sendable/回调隔离 | 编译警告或数据竞争；回调跨越隔离域 | 生成绑定要求 Swift 6 零警告编译；回调只复制并入队；只在 `Bridge` 层做经审计的薄包装；禁止把 AppKit 对象进事件流 |
| 误用全局粗锁 | 大导出/恢复时历史查询卡住 | `CoreHostService` 仅串行化生命周期；并发查询测试作为门禁；代码评审禁止全桥接 actor/串行队列 |
| 回调与关闭竞态 | 退出/恢复时释放回调导致 UAF | 保留回调对象直到 `shutdown` 返回；Core 静默闸门；50 次循环与关闭后计数测试 |
| 沙盒文件访问失败 | 拖拽/目标目录/FileList 无法写入或无权限 | 面板与 security-scoped bookmark；源/目标作用域持有与失效提示；不关闭沙盒、不越权复制；失败可重试或重新授权 |
| Keychain 不可用/缺失 | 启动失败、身份丢失 | 明确 Degraded 与恢复指引；不生成新身份、不落明文；异常路径测试 |
| Profile 锁与多实例 | 无法打开数据 | 提示另一个实例占用；不抢占/清理；不手工解锁 |
| 剪贴板噪声与回环 | 重复 ingest、CPU 升高 | changeCount 基线 + 写前登记 + 签名匹配 + 写失败回滚；Core 去重；暂停时重建基线 |
| 误删风险 | 用户点击删除影响所有设备 | 默认删除的明确确认与文案；与“仅清本机缓存”分开展示；Tombstone 语义由 Core 保证；不提供本地隐藏 |
| 传输中断/重启/休眠 | 任务卡在 Running 或误标失败 | Core 负责 `Queued{app_restart}`/`system_suspend` 与位图续传；Shell 只上报信号与渲染；重启恢复验收 |
| 目标目录书签失效/移动 | 接收落盘失败 | 启动时重新解析；提示重新授权；Core 磁盘守卫与错误码；不降级为壳侧搬运 |
| Share Extension 收件箱积压 | 文件副本占空间、任务源丢失 | 终态后清理；失败/非终态保留；启动扫描孤儿并提示；不清理用户原文件 |
| 票据/密钥泄漏 | 日志、剪贴板历史或诊断暴露敏感信息 | 票据不记录、不解析；日志脱敏；诊断不含密钥；复制走适配器并受回环抑制 |
| 绑定/版本漂移 | 字段不一致、事件解析失败 | CI 锁定生成器版本与差异检查；静态链接同源构建；运行期诊断展示；不手改生成文件 |
| 日志量过大/日志层故障 | 回调阻塞、日志页内存增长 | Core 有界批量；Shell 回调只入队；Trace/Debug 有界丢弃；OSLog 兜底；日志页有界窗口与可见性门控 |
| 权限与系统策略变化 | 本地网络/摄像头/辅助功能/通知不可用 | 明确用途说明与降级路径；不把权限缺失当成业务失败；设置页可诊断；不强行申请无关权限 |
| 公证/签名失败 | 发布阻塞 | M3 前建立可重复的签名/公证脚本与验证流程；日常 CI 不发布，发布走显式手工流程 |

---

## 18. 实施起点（M0/M3 的下一步代码任务）

1. 在 `platforms/macos` 接入唯一静态库 `libcb_core_ffi.a`（`{cb_core, cb_log_store}` 双 namespace）的 Swift 6 生成绑定流水线，提交 `Generated/` 产物并加入 CI 差异检查。
2. 实现 `KeychainKeyStore`（`KeyStoreProvider`）与 Profile 服务名规则、数据根注入和 `.profile.lock` 只读边界；写出 Keychain 不可用/缺失的降级测试。
3. 实现 `CoreHostService`、`EventPumpService`、桩 `Stores`；补齐回调静默闸门与“长操作期间并发查询”的自动化测试。
4. 实现 `DataPlaneBridge` 与五条原语的缓冲区/租约生命周期，并以 32 MiB 大对象验证不经 JSON/Base64。
5. 实现唯一 `ClipboardAdapter` 的轮询、去抖、文本/HTML/图片/FileList 采集、回环抑制与写入；其后依次接入历史/搜索、QuickPaste、设备与传输。
6. 按 §15.2 的 M3 批次推进多表示历史、Lazy Fetch、信任与配对、定向传输、日志/设置/密钥/备份，最后完成签名、公证与发布验证。
