# ClipBridge 项目 macOS 外壳文档

> **v4 状态（2026-12-15）**
>
> 本文件的 FFI 边界、数据根、凭据、策略、Lazy Fetch 与日志口径已按 [docs/architecture-v4.md](docs/architecture-v4.md) 与 [ADR-012](docs/adr/012-architecture-v4-reset.md) 升级为 v4：
>
> * 控制面为 `UniFFI` 自动生成的 Swift 强类型 `async` 绑定；数据面为极窄零拷贝字节/路径通道；回调静默闸门（`shutdown` 返回后零回调）；禁止用全局粗锁串行化 FFI。
> * §4 曾冻结的 `cb_*` C ABI / `clipbridge_core.h` / `dlopen` 口径随 v4 切代废止（见 §4）。当前仓库 Xcode 目标的 `dlopen` 桥与 SwiftPM stub 仅属 v3 过渡现状。
> * 数据根为 Profile 物理隔离目录；采集/共享开关、软硬限额与设备规则权威归 Core（热更新 + UDF）；内容为多表示模型；日志改为消费 Core 结构化日志流 + 独立轻量日志层。
> * macOS 壳通过 Keychain 保管 Ed25519 `DeviceKey` 私钥并在启动时注入 Core；**禁止壳侧绕过 Core 直接清理/重建证书或信任目录**。
>
> 正文残留的 v3 `cb_*` / C ABI 命名仅作切代前对照；与上述 v4 口径冲突之处以 v4 文档为准。当前仓库仍处于 v3 过渡形态（v4 尚未开始代码迁移）。

本文档是 `ClipBridge项目文档.md` 中「7) macOS 外壳（SwiftUI + AppKit）」章节的详细实施版，目标是把架构决策直接落成可执行的工程计划。

---

## 0) 文档定位

### 0.1 目标

定义 macOS Shell 的：

* 具体技术方案（而不是选型讨论）
* 代码分层和模块职责
* 与 Rust Core 的 ABI/线程契约
* 分阶段实现计划（里程碑、交付物、验收标准）

### 0.2 适用范围

* 平台：macOS（不含 iOS）
* 版本目标：v1（与当前 Windows v1 能力对齐）
* 核心前提：Core 仍是唯一权威层，Shell 不实现协议与会话状态机

### 0.3 非目标

* 不在 Shell 中复制 Core 的网络/安全逻辑
* 不追求与 Windows 的 UI 完全一致
* 不引入 Web 技术栈（Tauri/Electron）作为主实现

---

## 1) 方案定稿

### 1.1 技术栈

* UI：SwiftUI
* 系统集成：AppKit
* 并发：Swift Concurrency（`async/await`）
* 事件发布：`AsyncStream` 或 Combine（按团队习惯二选一）
* Core 互操作：v4 `UniFFI` 自动生成的 Swift 强类型 `async` 绑定（控制面）+ 极窄零拷贝字节/路径数据面 + 回调静默闸门（v3 过渡：`dlopen` + C ABI + `clipbridge_core.h`）
* 日志：`OSLog`（Shell）+ Core 结构化日志流 → 独立轻量日志层
* 凭据：macOS Keychain（保管 Ed25519 `DeviceKey` 私钥，启动时注入 Core）
* 构建：Xcode + `cargo` + `uniffi-bindgen` 绑定生成（CI 锁版本）
* 发布：codesign + notarization（`.app`，后续可扩展 `.dmg`）

### 1.2 关键决策

1. 采用 SwiftUI + AppKit 混合，而不是纯 SwiftUI。  
原因：菜单栏、全局热键、剪贴板、Panel 行为需要 AppKit 级控制。

2. 以 `UniFFI` 从 Rust 权威定义自动生成 Swift 强类型异步绑定，而不是手写 Swift 专用 C 包装或沿用旧 C ABI 冻结口径。  
原因：三端共用同一权威接口定义，天然避免协议/字段分叉；v3 `cb_*` C ABI 与 `clipbridge_core.h` 随 v4 切代废止（见 §4）。

3. 采用事件泵（EventPump）而不是回调直更 UI。  
原因：FFI 回调线程不可控，必须隔离解析和 UI 更新。

---

## 2) 总体架构

### 2.1 进程边界

* Shell（Swift）：

  * UI 与用户交互
  * 系统能力调用（菜单栏/热键/启动项）、唯一系统剪贴板适配器（读/写/自写防回环）、Keychain 中的 `DeviceKey` 注入
  * `UniFFI` 强类型绑定接入、零拷贝数据面句柄与配置组装
* Core（Rust）：

  * 网络、会话、策略、安全、历史、多表示内容、缓存、设备信任与领域策略权威；日志仅经单一结构化日志流输出（`logs.db` 由独立轻量日志层承接）

### 2.2 Shell 分层

#### A. Integration Layer

* `MenuBarService`
* `HotKeyService`
* `ClipboardAdapter`（唯一系统剪贴板适配器；含原 `PasteboardWatcher`/`PasteboardWriter` 职责与自写防回环）
* `LaunchAtLoginService`
* `KeychainService`

#### B. Core Bridge Layer

* `CoreBridge`：`UniFFI` 自动生成 Swift 绑定的薄封装、零拷贝字节/路径数据面句柄与所有权管理（不再手写原始 C 函数映射/JSON envelope）
* `CoreHostService`：生命周期管理、降级策略、配置注入、回调静默闸门
* `EventPumpService`：强类型事件/结构化日志流入队、分发

#### C. Projection + UX Layer

* `HistoryStore`
* `PeerStore`
* `TransferStore`
* `StatusStore`
* `LogStore`（独立轻量日志层投影，不来自 Core 日志 API）
* 对应 ViewModel + SwiftUI Views

### 2.3 架构约束（必须遵守）

* UI 不直接调用 C 函数/系统剪贴板，必须通过 `CoreHostService`/`UniFFI` 生成绑定；系统剪贴板只经 `ClipboardAdapter`
* 回调里不做耗时工作，不做同步 Core 调用；`shutdown` 返回后不得再有回调（回调静默闸门）
* Stores 是 UI 唯一状态源；采集/共享开关、软硬限额与设备规则以 Core 状态与热更新事件为唯一真相源，Shell 不建影子开关
* 所有网络/会话权威状态以 Core 事件和查询结果为准

---

## 3) 项目结构建议

建议新增目录：

* `platforms/macos/core-ffi/`（v3 过渡：仅 `pub use` 共享 FFI 实现；v4 切代后由 `crates/cb_core_ffi` 的 UniFFI 控制面 + 零拷贝数据面取代）
* `platforms/macos/include/clipbridge_core.h`（v3 过渡头文件；v4 切代后移除，改由 `uniffi-bindgen` 生成 Swift 绑定）
* `platforms/macos/ClipBridgeShell_macOS/`
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/App/`
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Interop/`
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Services/`
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Stores/`
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/ViewModels/`
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Views/`
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Models/`
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Resources/`

建议新增脚本：

* `scripts/build-macos-ffi.sh`
* `scripts/copy-macos-ffi.sh`
* `scripts/run-macos-shell.sh`

> 以上 `core-ffi/` 与 `include/` 为 v3 过渡现状，v4 以 `uniffi-bindgen` 生成的 Swift 绑定 + 零拷贝数据面替代。

---

## 4) Core FFI 设计

### 4.1 接口集策略（v4：UniFFI 控制面 + 零拷贝数据面）

> **v4 切代决定**：v3 曾冻结的 `cb_*` C ABI、三份 `clipbridge_core.h` 与 `dlopen` 手工映射随 v4 切代**废止**；v4 跨端接口以 `crates/cb_core_ffi` 内 Rust 权威定义 + `uniffi` / `uniffi-bindgen` 自动生成 Swift 绑定为准（CI 锁版本配对），不再手写函数集/头文件。

v4 控制面至少覆盖（均以 Rust 权威定义生成 Swift 强类型 `async` 方法与强类型错误）：

* 生命周期与能力：初始化 / 关闭 / 版本与能力探测
* 本机注入：本机剪贴板内容摄入（大载荷经零拷贝数据面）
* 状态设备：核心状态 / 设备发现与信任状态 / 策略与设备规则命令
* 内容拉取：按多表示 `Representations/Files` 确保内容就绪 / 取消传输任务
* 历史查询：历史分页、FTS 搜索、条目元数据/表示元数据
* 诊断日志：**仅**单一结构化日志流回调，不再提供日志查询/统计命令

数据面（极窄 `extern "C"`/生成绑定暴露的字节或路径通道）只承载大文本、大图、文件与目录句柄；**严禁大图/大文本走 JSON/Base64**。

**执行口径（v4）**

* 三平台（Windows / macOS / Android）由**同一份** `cb_core_ffi` 权威定义生成绑定，不再存在“某个平台少一批”或手写三份导出；
* 平台差异（如有）必须写成显式能力位并在本文件登记，**不得**通过“少抄函数”实现；
* 回调静默闸门：`shutdown` 返回后物理保证零回调；禁止用全局粗锁串行化 FFI；
* CI 断言：`uniffi` 与 `uniffi-bindgen`（C# 侧 `uniffi-bindgen-cs`）版本锁定、生成绑定差异检查、三平台绑定编译与冒烟测试通过。

### 4.2 错误模型（v4 强类型错误）

> v3 的 `{"ok":true,"data":...}` / `{"ok":false,"error":...}` JSON envelope 随 C ABI 一并废止，仅作切代前对照。

v4 由 `UniFFI` 生成的强类型 Error 表达失败，避免字符串错误码与字段漂移：

* 成功：直接返回强类型 `data`
* 失败：转为生成的强类型 Error（保留稳定的逻辑错误码 + 可诊断消息），Shell 内部统一包装为 `CoreResult<T>`

Shell 内部定义 `CoreResult<T>`：

* 成功解码为 `T`
* 失败转为 `CoreError(code, message)`（由强类型 Error 映射，不再依赖 JSON 字符串解析）

### 4.2.1 旧冻结口径（v3，已随 v4 切代废止）

> **历史冻结已撤销**：下述 2026-04-25 冻结的 `cb_*` C ABI / `clipbridge_core.h` / `dlopen` 口径仅覆盖 v3 运行态，**v4 起不再作为实施或验收契约**，正文保留用于切代前对照。

v3 冻结内容：

* `cb_init(const char* cfg_json, cb_on_event_fn on_event, void* user_data)` 返回  
  `{"ok":true,"data":{"handle":<usize整数>}}`
* 所有 `const char*` 返回 API 使用统一 envelope：
  * 成功：`{"ok":true,"data":...}`
  * 失败：`{"ok":false,"error":{"code":"...","message":"..."}}`
* 事件最小稳定形状：`{"type":"...","payload":{...}}`
  * `payload` 可为空/缺省
  * 必须忽略未知 `type` 与未知字段
* `cb_get_ffi_version(out_major, out_minor)` 作为 ABI 诊断探针，初始化时记录版本。

**v4 替代口径**

* **控制面**：`UniFFI` 生成 Swift 强类型 `async` 绑定（初始化/关闭、命令、查询、强类型事件与错误）；不再有 `handle` 裸指针、JSON envelope 与字符串错误码，事件/字段漂移由生成绑定与编译期检查消除。
* **数据面**：极窄零拷贝字节/路径通道，承载大文本、大图、文件列表与目录句柄；严禁大图/大文本走 JSON/Base64。
* **关闭**：回调静默闸门保证 `shutdown` 返回后零回调；禁止用全局粗锁串行化 FFI。
* **版本**：由 `uniffi` 绑定/Core 版本一致性检查替代 `cb_get_ffi_version` 探针（CI 锁版本 + 生成绑定差异检查）。

**当前仓库现状（v3 过渡，仅作现状核对）**

* 当前实现只有一份共享 C ABI，位于 `crates/cb_core_ffi/src/exports.rs`；`envelope`/`handle`/`marshal`/`errors` 为 v3 事实来源。
* 平台 crate `platforms/macos/core-ffi/src/lib.rs` 与 `platforms/windows/core-ffi/src/lib.rs` 仅 `pub use` + 链接保活；三份 `include/clipbridge_core.h` 内容一致。
* Xcode 目标仍以 `dlopen` 加载动态库并手工映射 `cb_*`，SwiftPM 包为 stub——这些均属 v4 切代前的过渡形态，不是 v4 目标契约。
* v4 权威来源以 [docs/architecture-v4.md](docs/architecture-v4.md) §6 与 [ADR-012](docs/adr/012-architecture-v4-reset.md) 为准。

### 4.3 内存与零拷贝数据面约束（v4）

* v4 控制面对象/字符串由 `UniFFI` 生成的 Swift 绑定管理生命周期，不再有 `cb_free_string` 在手写层裸释放
* 数据面只经极窄零拷贝字节/路径通道（受控字节缓冲区/本地文件路径或句柄）；大文本、大图、文件严禁走 JSON/Base64
* 零拷贝缓冲区/路径句柄的所有权、失效与释放集中收口在 `CoreBridge`/`CoreHostService` 的薄封装中，禁止在其他层裸操作指针
* 回调静默闸门：`shutdown` 返回后任何回调不得再触达 Shell 内存

> v3 过渡期（当前仓库）：仍由 `cb_free_string` 释放 C 返回字符串，`CoreBridge` 统一实现 `ptrToStringAndFree`，禁止在其他层直接 `UnsafePointer` 释放。

### 4.4 版本与绑定一致性检查（v4）

初始化时执行：

1. 通过 `UniFFI` 生成的 Swift 绑定加载/初始化 Core（动态库装载由生成绑定负责，不再手写 `dlopen` 与 `cb_get_ffi_version` 探针）
2. 校验 Shell 构建期望的绑定/Core 版本（由 `uniffi` 与 `uniffi-bindgen` 锁版本配对保证，CI 跑生成绑定差异检查）
3. 不匹配则进入 `Degraded` 并提示升级

> v3 过渡期（当前仓库）：Xcode 目标仍 `dlopen` 加载并调用 `cb_get_ffi_version` 做 ABI 诊断探针，SwiftPM 包为 stub；上述旧口径仅作切代前对照。

---

## 5) 线程与事件模型

### 5.1 回调线程规则

Core 回调线程不保证是主线程；v4 由 `UniFFI` 生成的强类型事件/日志流回调进入。回调里只允许：

* 接收强类型事件/结构化日志记录并复制轻量字段（v3 的 JSON 字符串拷贝仅作过渡）
* 写入线程安全队列
* 立即返回
* `shutdown` 返回后零回调（回调静默闸门）；零拷贝数据面缓冲区不得在回调后继续裸持有

### 5.2 EventPump 设计

建议结构：

* `EventQueue`：队列 + 监控指标（v1 采用无界，见 5.3）
* `EventParser`：强类型事件分发（字段漂移由生成绑定消除；未知事件/字段默认忽略）
* `EventDispatcher`：写 Stores + 发 UI 通知；结构化日志分流至独立日志层

### 5.3 背压策略

v1 先采用无界队列，但必须加监控：

* `queue_depth`
* `events_per_sec`
* `parse_fail_count`

当队列深度超阈值（例如 5000）时：

* 允许丢弃低价值事件（结构化日志应分流到独立日志层，不占用事件泵）
* 禁止丢弃 `CONTENT_CACHED` / `TRANSFER_FAILED` / `ITEM_META_ADDED`（v4 对应强类型事件）

---

## 6) 配置与目录规范

### 6.1 目录（v4 Profile 物理隔离）

建议路径（按用户级）：

* `~/Library/Application Support/ClipBridge`：Core 数据根目录；其下 `<data_root>/profiles/<profile_id>/` 一账号一目录（`state.db`、`blobs/`、`outboard/`、`previews/`、`staging/`、`exports/`），由 Core 独占管理
* `~/Library/Caches/ClipBridge`：宿主缓存目录（不承载 Core 业务账本）
* `~/Library/Logs/ClipBridge`：独立轻量日志层目录（消费 Core 结构化日志流 + Shell 日志；`logs.db` 在此落盘）

### 6.2 Core 启动配置（v4 强类型注入）

Shell 在 Core 初始化前注入强类型配置（不再拼 JSON、不再把业务策略打包进 `config_json`）：

* `device_name`（可变展示字段）
* `account_uid`（账号标识）与用户输入的账号口令（壳侧仅在创建时做口令熵门槛校验；`AccountRootKey` 不落盘、不进日志）
* `data_root`（Profile 物理隔离根；当前 `profile_id` 由 Core 解析/管理）
* `DeviceKey`（Ed25519 私钥由 macOS Keychain 保管并在启动时注入 Core；Core 只在内存持有）
* 宿主 UI 偏好（主题/快捷键/开机启动等）留在 Shell，不进入 Core
* 软硬限额、采集/共享开关、设备规则与 GC 配额由 Core `profile_policy`/`trusted_peers` 唯一持久化并热更新，不通过启动配置覆盖

### 6.3 设备身份策略（v4 Ed25519 `DeviceKey`）

* 每台设备首次初始化时随机生成 Ed25519 `DeviceKey`；私钥托付 macOS Keychain（由 `KeychainService` 保管并在启动时注入 Core），公钥即 `EndpointId`/`DeviceId`
* `device_name` 仅为可变展示字段，不再作为身份；禁止自报 `device_id` 或从 `device_id + account_uid` 派生密钥（v3 遗留）
* 不使用易变标识（如网卡地址）

---

## 7) 剪贴板设计（macOS）

### 7.1 监听方案

监听与写回统一收口于 `ClipboardAdapter`（含原 `PasteboardWatcher`/`PasteboardWriter` 职责）；v1 采用 `NSPasteboard.general.changeCount` 轮询：

* 间隔：150~300ms（可配）
* 去抖：200ms（默认）
* 队列化处理：避免重入

页面/ViewModel 严禁直接调用 `NSPasteboard`。

### 7.2 Snapshot 生成

v1 最小支持：

* Text（必须）
* Image（第二阶段）
* FileList（第二阶段）

`ClipboardSnapshot` 最低字段：

* `kind/mime`
* `timestamp`
* `data or ref`（大载荷经零拷贝数据面以字节/路径引用传递，不进控制面）
* `preview`
* `fingerprint`

多表示：同一 `Item` 记录 `Representations/Files`（`text/plain`、`text/html`、图片、文件列表），对齐 v4 多表示模型。

### 7.3 摄入策略（Core 权威 + 适配器防回环）

* 采集/共享开关、软硬限额、设备规则与“记住选择”唯一持久化在 Core（`profile_policy`/`trusted_peers`），支持热更新并经强类型事件回推；Shell 只发 Command、只做 UX 确认弹窗，**不得维护影子策略**
* `ClipboardAdapter` 侧只做确定性前置处理：空值拒绝、自写回检测（`LastWriteFingerprint`）与采样
* 去重窗口、限额判定与最终 `default/local_only/force/deny` 语义由 Core 裁决（v3 的 Shell `IngestPolicy` 结束历史使命）

> 兼容说明：若切代过渡期仍需在 Shell 侧展示软/硬限额，Shell 必须读取 Core 下发的策略状态并保持单向数据流，不得本地存储独立限额阈值。

### 7.4 回环防护（唯一收口于 `ClipboardAdapter`）

`ClipboardAdapter` 写回时记录：

* `lastWriteFingerprint`
* `lastWriteAt`

同适配器的监听侧在短窗口内命中时直接拒绝 ingest（写失败即回滚登记）；页面/ViewModel 不得绕过适配器直接调用 `NSPasteboard`。

---

## 8) Lazy Fetch 与写回剪贴板

### 8.1 状态模型

每个条目的每个表示在 Shell 中维护：

* `MetaOnly`
* `Fetching`
* `Ready`
* `Failed`

### 8.2 拉取流程

1. 用户选中条目（按所需 `Representations/Files` 选择目标）
2. 若未就绪，调用 v4 `UniFFI` 强类型“确保表示就绪”异步命令（v3 名 `cb_ensure_content_cached`）
3. 记录 `transfer_id`，进入 `Fetching`
4. 等待强类型 `ContentReady` 或 `TransferFailed`（v3 事件名 `CONTENT_CACHED` / `TRANSFER_FAILED`）
5. 成功后进入 `Ready`，经零拷贝数据面（字节缓冲区/受控本地路径句柄）取得内容并写系统剪贴板；大载荷严禁走 JSON/Base64

### 8.3 取消与超时

* 用户取消：调用 v4 强类型取消命令（v3 名 `cb_cancel_transfer`）
* 超时默认：10~15 秒可配
* 超时后状态置 `Failed`，保留重试按钮
* Lazy Fetch 为交互优先直通传输引擎，不经过定向文件任务调度队列（[docs/architecture-v4.md](docs/architecture-v4.md) §4.3）

---

## 9) Quick Paste 设计

### 9.1 窗口形态

* 使用 `NSPanel`
* 置顶、无常规标题栏、失焦关闭
* 不出现在 Dock/应用切换主列表（按实际行为配置）

### 9.2 交互规范

* 热键 Toggle 显示/隐藏
* 上下方向键选择
* Enter 执行“确保就绪并写剪贴板”
* Esc 关闭

### 9.3 数据策略

* 打开即读 `HistoryStore` 最近 N 条，保证秒开
* 后台拉取分页补齐
* 搜索使用 debounce（200ms）

---

## 10) 菜单栏、热键、启动项

### 10.1 菜单栏

`NSStatusItem` 菜单建议：

* 打开主窗口
* 打开 Quick Paste
* 启用/暂停剪贴板监听（Core Command，权威开关在 Core）
* 打开设置
* 退出

### 10.2 全局热键

* 使用 Carbon HotKey（或成熟封装）
* 冲突时提示并提供改键入口
* 失败不导致应用不可用

### 10.3 开机启动

* 使用 `SMAppService`（符合现代 macOS 机制）
* 设置页提供开关与状态说明
* 系统拒绝时给出诊断文案

---

## 11) 安全与凭据（Keychain 与设备身份）

### 11.1 Keychain 职责（v4 三层密钥）

* 保管 Ed25519 `DeviceKey` 私钥：每台设备首次初始化随机生成，**macOS 壳通过 Keychain 保管并在启动时注入 Core**；Core 仅在内存持有，不得把明文私钥/裸口令落普通配置文件
* 账号敏感凭据与 `AccountRootKey` 相关派生材料（`Argon2id` 派生，输入熵由壳侧创建时校验，承接 [ADR-003](docs/adr/003-account-password-entropy.md)）
* 不托管 v3 自签 X.509 证书/`BlindVerifier` 材料（这些随 v4 切代退役）

### 11.2 契约

* **密钥存储介质归 Shell，身份认证/加密/信任判定归 Core**：Shell 只负责向 Core 注入 `DeviceKey`，不得绕过 Core 判定信任
* Keychain item 必须可归属账号/设备且不可明文落盘；Keychain 不可用时，账号/设备身份能力降级并明确提示
* **禁止壳侧绕过 Core 直接清理/重建证书、密钥或信任目录**（如 `tls/`、Profile 信任库）；身份撤销/重建必须经 Core 命令或 v4 身份迁移流程

### 11.3 账号切换 / 身份迁移策略

* 检测 `account_uid` 变化时，由 Core 切换到对应 `profiles/<profile_id>/` 物理隔离目录并重新建立信任状态；Shell 不跨账号复用旧身份材料
* v4 明确区分：① **数据备份**恢复到新机视为新 `DeviceKey` 身份；② **加密身份迁移包**（用户独立口令加密导出 `DeviceKey` + Profile）恢复后无缝延续原 `EndpointId` 信任关系（见 [docs/architecture-v4.md](docs/architecture-v4.md) §2.3）
* Shell 严禁私自删除证书/密钥/信任目录；确需清理时必须走 Core 提供的身份/Profile 管理命令并让用户显式确认

---

## 12) 日志与诊断

### 12.1 日志分层（v4）

* Shell 技术日志：`OSLog`（可选接入独立日志层）
* Core 结构化日志流：Core **仅**通过单一结构化日志流回调输出（时间戳、级别、模块、trace_id、结构化字段），不再暴露 `cb_logs_*` 查询/分页/删除/统计接口
* 独立轻量日志层（`cb_log_store` 或宿主日志组件）：消费 Core 日志流 + Shell 日志，承接 `logs.db` 落盘与查询，保持查询页体验不变

### 12.2 Logs 页能力（由独立日志层承接）

* 时间范围查询
* 关键字过滤
* 增量 tail（after_id）
* 清理（delete_before）
* 统计（stats/source_stats）

> 以上能力均由日志层提供，**不要求 Core 提供 `cb_logs_*` 查询与统计接口**。

### 12.3 诊断模型

`CoreDiagnostics` 最低字段：

* 绑定/原生库路径与 `UniFFI` 绑定版本
* 最近初始化错误
* `data_root` 与当前 `profiles/<profile_id>/`
* 日志层目录
* 当前 CoreState

---

## 13) 构建与发布计划

### 13.1 本地构建

1. 构建 `core-ffi-macos` 动态库
2. 生成 `UniFFI` Swift 绑定（`uniffi-bindgen`，版本与 `uniffi` 锁定；v4 目标流程，当前仓库尚未接入）
3. 拷贝动态库/绑定到 Xcode 工程可加载目录
4. 启动 Shell，验证 init/shutdown 与回调静默闸门

> 当前仓库的 Xcode 目标仍以 `dlopen` + `clipbridge_core.h` 手工映射运行，SwiftPM 包为 stub；这些是 v3 过渡形态，v4 切代后由上述生成绑定 + 零拷贝数据面替换。

### 13.2 CI（后续）

* Rust：fmt/clippy/test
* macOS Shell：`xcodebuild build` + 基础 lint
* v4 增加 `uniffi`/`uniffi-bindgen` 锁版本与生成绑定差异检查
* 可选：UI smoke test

### 13.3 发布

* 代码签名
* notarization
* 产物打包（`.app` 或 `.dmg`）

---

## 14) 实施里程碑（详细版）

> v4 口径：本节的 v3 里程碑仅作既有实施进度参考；v4 分阶段交付以 [docs/architecture-v4.md](docs/architecture-v4.md) §9.2 的 M0–M4 为准（macOS 真实绑定归入 M3）。

### M0（1 周）：工程基建

**交付物**

* `platforms/macos` 目录落地
* Xcode 工程可运行（空页面 + 菜单栏）
* Rust FFI crate 骨架

**验收**

* Shell 启动成功
* FFI 动态库可被加载（哪怕暂未调用业务）

### M1（1 周）：CoreHost 生命周期

**交付物**

* `CoreBridge` + `CoreHostService`
* Core 生命周期跑通（v3 过渡名 `cb_init/cb_shutdown/cb_free_string`；v4 为 `UniFFI` 强类型 Init/Shutdown + 回调静默闸门）
* `CoreState` 与 `CoreDiagnostics`

**验收**

* 连续 50 次 init/shutdown 稳定
* 缺库/版本不匹配进入 `Degraded`

### M2（1~2 周）：事件泵与投影层

**交付物**

* EventQueue + EventPump + Parser
* `HistoryStore/PeerStore/TransferStore/StatusStore`
* 主窗口实时展示基础状态

**验收**

* 高频事件下 UI 可响应
* 关键事件不丢

### M3（1 周）：文本剪贴板闭环

**交付物**

* `ClipboardAdapter`（文本监听/写回/自写防回环）
* Core 权威摄入策略（空值/回环/去重/最小限制由 Core 裁决；Shell 只做 UX）
* 摄入命令闭环（v3 过渡名 `cb_ingest_local_copy`；v4 为 `UniFFI` 强类型异步命令）

**验收**

* 本机复制文本可入历史
* 自写回不重复 ingest

### M4（1~2 周）：Lazy Fetch 与回填

**交付物**

* 条目选中 -> v4 强类型“确保表示就绪”（v3 名 `ensure_content_cached`）
* `CONTENT_CACHED/TRANSFER_FAILED` 处理
* `ClipboardAdapter` 文本回填

**验收**

* 远端条目可回填系统剪贴板
* 失败可重试、可取消

### M5（1 周）：Quick Paste

**交付物**

* 全局热键
* `NSPanel` 小窗
* 键盘导航与 Enter 粘贴

**验收**

* 呼出/关闭稳定
* 失焦自动关闭

### M6（1 周）：设置、日志、发布准备

**交付物**

* 设置页（采集/共享开关与限额以 Core 为权威；热键为宿主偏好）
* 日志页（独立日志层查询/清理，消费 Core 日志流）
* 启动项开关

**验收**

* 主要设置可持久化
* 日志层查询可用（消费 Core 结构化日志流）

### M7（1 周）：打包与回归

**交付物**

* 签名、公证、发布脚本
* 回归测试清单与结果

**验收**

* 干净环境安装运行通过
* 卸载后无残留后台进程

---

## 15) 风险与缓解

### 15.1 FFI 契约漂移（v4：生成绑定）

* 风险：三端字段/事件不一致
* 缓解：由 Rust 权威定义 + `UniFFI` 自动生成绑定，CI 锁版本并做生成绑定差异检查；v3 的 Golden JSON 样例仅作过渡期回归

### 15.2 回调并发导致状态错乱

* 风险：UI 与传输状态不一致、关闭后回调 UAF
* 缓解：单入口 EventPump + Stores 单写者规则 + `shutdown` 回调静默闸门

### 15.3 剪贴板监听噪声

* 风险：重复 ingest 或高 CPU
* 缓解：去抖、去重、轮询间隔动态调优

### 15.4 发布链路复杂

* 风险：签名/公证阻塞交付
* 缓解：M6 前建立最小可跑通脚本，持续验证

---

## 16) v1 验收清单（最终）

* Core 可初始化、可降级、可关闭（关闭后零回调）
* 文本复制 ingest 与历史展示闭环
* 选中历史可确保内容并写回剪贴板
* Quick Paste 热键路径可用
* 菜单栏常驻、退出流程完整
* 设置与日志页可用（日志页消费 Core 日志流 + 独立日志层）
* 基础打包发布流程跑通

---

## 17) 建议的下一步代码任务

> v4 切代后，本节 v3 任务被 [docs/architecture-v4.md](docs/architecture-v4.md) §9.2 的 M0–M4 取代；以下仅作切代前过渡参考。

1. 建立 `platforms/macos/core-ffi` crate（v3 过渡：仅 `pub use` 共享 FFI 实现）。  
2. 建立 Xcode 工程骨架与 `CoreBridge` 空实现（v4 目标：接入 `UniFFI` 生成的 Swift 绑定与零拷贝数据面）。  
3. v3 过渡先打通 `cb_init -> cb_get_status -> cb_shutdown` 闭环；v4 目标为强类型 Init/Status/Shutdown + 回调静默闸门。  
4. 再推进 `ClipboardAdapter`/QuickPaste 与 Lazy Fetch。
