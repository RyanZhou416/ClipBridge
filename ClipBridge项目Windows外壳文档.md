# 5) Windows 外壳（WinUI 3 / .NET 10）

> **文档定位（唯一权威）**
>
> 本文档是 ClipBridge Windows 外壳的详细实施规格，与 [项目总纲与线协议](<ClipBridge项目文档.md>)、[Rust Core 详细规格](<ClipBridge项目核心文档.md>)、[架构总览](<docs/architecture.md>)、[ADR-012](<docs/adr/012-architecture-reset.md>) 和 [ADR-011](<docs/adr/011-directed-transfer-task.md>) 共同构成项目文档体系。
>
> 本文覆盖：Windows 外壳的进程边界、CoreHost 与 UniFFI 绑定、零拷贝数据面、事件泵与 Stores、唯一 `ClipboardAdapter`、Profile/密钥/备份迁移、宿主信号、QuickPaste、日志层与 Monaco、系统集成、全部页面规格、打包发布与回归测试。

---

## 5.0 Windows 外壳范围与总体架构

### 5.0.1 目标

Windows 外壳是面向 Windows 10/11 的 Unpackaged WinUI 3 桌面常驻应用，负责把 Core 的“设备身份、网络与同步、剪贴板历史、多表示内容、定向文件传输、策略权威、诊断日志”产品化，交付以下能力：

1. **后台常驻与系统级交互**：托盘、全局热键、可选开机自启、关窗驻留、单实例。
2. **Win+V 式 QuickPaste**：毫秒级呼出的顶层小窗，键盘优先，按需拉取内容后写入系统剪贴板。
3. **主窗口管理台**：Home、History、Transfers、Devices、Logs、Settings 六个入口。
4. **可诊断、可恢复、可解释失败**：统一日志查看器、健康快照、诊断信息导出、写剪贴板失败重试、网络中断/恢复提示。
5. **安全与数据边界**：Per-Profile `DeviceKey` 与可选本机解锁凭据交给 Windows DPAPI 安全存储、Profile 目录由 Core 独占、Shell 不维护影子业务策略、系统剪贴板读写唯一收口于 `ClipboardAdapter`。

### 5.0.2 非目标（当前范围外）

* 不实现云账号/云端同步 UI；当前以局域网直连、跨网票据配对与自托管 Relay 为主（云端同步属后续扩展能力）。
* 不实现应用内私有剪贴板格式的完整语义（如各办公软件的私有格式映射）；当前支持 Text、RichText HTML、Image、FileList 四类通用表示。
* 不实现 OLE 延迟渲染的正式粘贴（只保留 `ClipboardAdapter` 扩展接缝，见 5.3.8）。
* 不在 Shell 内实现网络发现、拨号、重试、传输引擎、哈希校验、去重、限额裁决或信任判定；这些能力只属于 Core。
* 不引入第二套日志数据库或第二套剪贴板读写路径；不实现本地影子业务开关。
* 不支持 MSIX/Microsoft Store 打包形态或旧数据迁移；Windows 外壳只维护单一 Unpackaged 形态，公开发布 MSI、用户 EXE 与便携 ZIP（见 5.9）。

### 5.0.3 总体分层

#### A. 进程与边界

```text
┌──────────────────────────────────────────────────────────────────────────┐
│ 进程：ClipBridgeShell_CS（WinUI 3 / .NET 10，单实例）                     │
│  ├─ 原生绑定：UniFFI 生成的控制面 + cb_data_* 五个零拷贝数据面原语          │
│  ├─ Core（同进程加载）：业务与安全权威（身份、信任、策略、网络、传输、历史）    │
│  └─ Shell：UI、系统集成、宿主 UI 偏好、UX 确认、日志层、剪贴板唯一适配器      │
└──────────────────────────────────────────────────────────────────────────┘
```

* **Core**：唯一业务权威。持有 Profile 数据库、CAS Blobs、`profile_policy`、`trusted_peers`、传输引擎、网络/会话、剪贴板去重与限额裁决、OpLog。Core 不持有 Shell 宿主 UI 偏好，不提供日志查询/统计/删除接口。
* **Shell**：只做宿主与体验层。负责窗口/页面、托盘、热键、自启、系统剪贴板读写与自写回环抑制、系统通知、系统事件上报、宿主 UI 偏好、独立日志层、UX 确认与重试。Shell 不实现业务规则，不直接操作 Core 的 Profile 文件，不保存第二份业务策略。

#### B. 外壳内部三层

1. **Integration Layer（系统集成层）**
   * `ClipboardAdapter`：唯一系统剪贴板适配器；全部系统剪贴板读写、格式映射、自写回环抑制、未来延迟渲染接缝都在此层。
   * `HotKeyService`：全局热键注册、冲突处理、注销。
   * `TrayService`：托盘图标、菜单、状态、首次关窗提示。
   * `StartupService`：开机自启状态与设置。
   * `AppLifecycle`：单实例、窗口显示/隐藏、Power/Network 事件、激活路由。
   * `LocalSettingsService`：仅持久化宿主 UI 偏好（主题、语言、托盘、快捷键、窗口布局、关闭行为、日志页开关等）。
2. **Core Bridge Layer（核心桥接层）**
   * `CoreHost`：托管单原生交付库 `cb_core_ffi.dll` 导出的 `cb_core` UniFFI namespace 强类型客户端、五个零拷贝原语、Core 生命周期、回调注册与卸载、回调静默闸门、强类型错误映射（`CoreErrorCode` 本地化）。
   * `EventPump`：类型化 Core 事件 → 有界队列 → Stores 投影 / UI 事件通道。
   * `LogStoreBridge`：封装同一原生交付库 `cb_core_ffi.dll` 导出的 `cb_log_store` UniFFI namespace（独立 `logs.db`，与 `cb_core` 零 Cargo 耦合）；接收 Core `LogSinkCallback` 日志、Shell `ILogger` 日志与启动缓冲，统一分配单调 `log_id`。
3. **Projection + UX Layer（投影与体验层）**
   * Stores：`HistoryStore`、`ContentStore`、`PeerStore`、`TransferStore`、`PolicyStore`、`StatusStore`，全部是 Core 状态或 Shell 会话状态的只读投影。
   * ViewModels：Home、History、Transfers、Devices、Logs、Settings、QuickPaste 的命令与展示状态。
   * UX 模块：按 Core 返回的裁决进行超限确认、信任确认、接收确认、重试、取消、等待与提示；仅消费 Core 状态，不裁决业务策略。

### 5.0.4 契约红线（六条，不可违反）

1. **控制面/数据面硬分离**：控制面使用 `UniFFI` 自动生成的 C# 强类型 `Task<T>` 绑定；数据面只使用 `cb_data_*` 五个零拷贝原语。图片、大文本、文件列表和文件字节严禁进入控制面 JSON/Base64 或大 `byte[]` 字段。
2. **关闭与并发**：Core 的 `shutdown` 返回后物理保证零回调；Shell 不得用一把全局粗锁串行化所有 FFI 调用；UI 线程不得执行阻塞调用或大内容处理。
3. **Profile 与安全**：数据根为 `<data_root>/profiles/<profile_id>/`，Core 全程持有 `.profile.lock`；每个 Profile 独立 Ed25519 `DeviceKey`，私钥由 Windows DPAPI / Credential Manager 经 Shell `KeyStoreProvider` 托管；Shell 严禁明文保存私钥，严禁私自删除或修改密钥与 Profile 目录。
4. **唯一剪贴板适配器**：所有系统剪贴板读写与自写回环抑制都在 `ClipboardAdapter` 内；页面/ViewModel 禁止直接调用系统剪贴板 API。多表示（Text / RichText HTML / Image / FileList）与未来 OLE 延迟渲染都必须经它。
5. **严格单向数据流（UDF）**：`UI Intent → Core Command → CoreEvent::PolicyUpdated / CoreEvent::PeerUpdated → UI Render`。采集/共享开关、软硬限额、设备规则、GC 配额、自动信任策略、任务接收策略全部归 Core `profile_policy`；Shell 不保存影子业务开关，不本地裁定业务结果。
6. **日志独立**：Core 只通过有界批量的 `LogSinkCallback` 输出结构化日志，不持有 `logs.db` 查询面；Windows 用独立 `cb_log_store`（独立 `logs.db`）合并 Core 日志流、C# `ILogger` 与启动前暂存日志，并由 Monaco 日志页消费。

### 5.0.5 实施阶段（M5.0–M5.8，全局映射见 [engineering-plan.md](<docs/engineering-plan.md>)）

| 阶段 | 交付物 | 验收门禁 |
|---|---|---|
| **M5.0 骨架与绑定** | 拆分为 `ClipBridgeShell_CS.Core` 类库（UniFFI 双 namespace 生成绑定 + 5 个零拷贝数据面原语）与 WinUI 3 主程序工程；导航、DI、LocalSettings、多语言/主题；接入锁定 `uniffi = "=0.31.0"` + `uniffi-bindgen-cs v0.11.0+v0.31.0`（SHA `e10ce410eb3a10cc19c7928b93ea8d84e038c034`）生成 `{cb_core, cb_log_store}` 双 namespace 绑定；`CoreHost` 骨架与五个数据面原语的薄封装；最小回调静默闸门探针 | `ClipBridgeShell_CS.Core` 在 .NET 10 下强制零反射并通过 AOT / Trim Analyzer 0 警告；WinUI 3 主程序以 **Release x64 Self-Contained + R2R** 构建通过（不虚称整应用已过 `PublishAot=true`）；生成绑定无手写控制面互操作；最小 async 调用、日志流、数据面字节/路径通道探针通过 |
| **M5.1 生命周期与安全存储** | `list_profiles` / `delete_profile` / `new` / `shutdown` / `health_snapshot`；`CoreConfig`（`CoreAuthMode`）；`SetupRequired`/`Locked` 引导与 DPAPI 自动解锁；数据根与 Profile 注入；`KeyStoreProvider`；降级 UI；单实例与启动顺序 | `new`/`shutdown` 50 次循环无泄漏；回调闸门通过；首次引导与开机静默自启自动解锁通过；DLL/绑定/安全存储/`.profile.lock` 失败均进入可解释降级；Shell 无明文私钥 |
| **M5.2 事件与 Stores** | `EventPump`（关键/可合并通道）、`HistoryStore`/`PeerStore`/`TransferStore`/`StatusStore`/`PolicyStore`/`ContentStore`、`CoreAwaiter` | 高频事件不冻结 UI；关键事件不丢；可合并进度有界；重连/窗口恢复对账正确；Shutdown 后无事件触达 |
| **M5.3 ClipboardAdapter 与摄取** | 多表示捕获、Windows 隐私标记跳过、先 `cb_data_ingest_*` 取 `CbBlobReceipt` 再 `ingest_clipboard_meta(..., acknowledge_over_soft)`、`SoftLimitExceeded` 超软限确认、五个数据面原语、读租约与 `ExportLease` 分离、自写回环抑制、Core 策略驱动的采集启停 | 文本/富文本/图片/文件列表可 ingest；密码管理器隐私标记跳过；超软限确认与取消/重试回流正确；回环不重复入库；64 KiB 以下文本复制到事件 p50/p99 不受 Shell 阻塞影响 |
| **M5.4 QuickPaste 与内容读取** | 预创建常驻隐藏 `QuickPasteWindow`、`Alt+V` 热键、caret/鼠标多 DPI 定位、焦点恢复、`Enter` 自动粘贴与安全降级、`ensure_representation_ready`、`cancel_fetch`、租约读取与 `ClipboardAdapter` 写回、搜索 | 热键呼出/隐藏稳定；Ready 与 NeedsDownload 两类粘贴；自动粘贴与超时/UIPI 降级正确；取消和竞态正确；失焦关闭；多显示器；写入失败重试；不产生重复 ingest |
| **M5.5 Devices、信任与配对** | `list_peers`/`approve_peer`/`revoke_peer`/`set_peer_policy`；`Unknown → PendingTrust → Trusted / Revoked` UI；6 位 SAS 首次确认；`ManualApprove`/`AutoTrustSameAccount`；`cb-pair://` 票据导出/导入/二维码；Space 预留 | 信任状态、SAS、撤销、自动信任、票据导入均有自动化或手工验收；`PendingTrust`/`Revoked` 不交换元数据与任务字节；无影子设备规则 |
| **M5.6 Transfers 任务页** | `create_transfer_task`/`list_transfer_tasks`/`control_transfer_task`；拖拽/选文件（含跨页与设备卡片拖拽）、接收弹窗、6 状态 + `reason`、暂停/恢复/取消/重试、断点续传展示、打开目标目录、托盘/通知 | 双端 `TaskOffer → TaskReply → 校验 → TaskFileDone` 全链路；6 状态映射正确；离线排队与重启续传；系统挂起/恢复；清缓存不影响任务；不轮询 |
| **M5.7 独立日志层与 Logs 页** | `cb_log_store`（独立 `logs.db`）、`LogStoreBridge`、Core `LogSinkCallback` + `ILogger` + 启动缓冲合流、模块化离线 Monaco 主视图、常驻/5 分钟回收、CSV/统计/删除 | 合并流 `log_id` 单调；高日志量不冻结；隐藏时零查询；5 分钟释放 WebView2；CSV 为当前窗口结果；日志层故障有降级与诊断 |
| **M5.8 系统集成与发布回归** | 托盘、关闭行为、自启、热键、通知与降级、统一退出、单实例、诊断；MSI/用户 EXE/便携 ZIP 手动发布回归 | 干净系统安装/启动/卸载/升级通过；回归清单全绿；无残留进程；发布渠道边界符合 5.9 |

### 5.0.6 关键术语

| 术语 | 含义 |
|---|---|
| `CoreClient` | `UniFFI` 生成的强类型控制面客户端；Windows 全部控制面交互的唯一入口（见 5.1.4.2） |
| `CoreHost` | Shell 对 `CoreClient`、回调注册、关闭闸门、错误映射与数据面句柄的宿主封装 |
| Profile | 一个账号的数据根，`<data_root>/profiles/<profile_id>/`；Core 独占，`DeviceKey` 按 Profile 独立 |
| `EndpointId` / `DeviceId` | 每 Profile 的 Ed25519 公钥，既是网络身份也是设备主键；Shell 不伪造、不自行生成 |
| Representation | 条目的一种可粘贴表示（`text/plain`、`text/html`、`image/png`、文件列表子文件等），对应 `Item → Representations/Files → Blobs` 模型 |
| Fetch | 剪贴板内容的按需拉取（Lazy Fetch），不是定向传输任务 |
| Transfer Task | ADR-011 的定向文件传输任务（`task_id`），拥有 6 个用户可见状态 |
| Lease | `cb_data_*` 打开的只读内容租约/句柄；只能经 `cb_data_release_lease` 释放 |
| ExportLease | Core 通过 `materialize_item_export` 暴露的受控 `exports/` 导出租约；用于 `CF_HDROP` 写回，持至下一次剪贴板覆盖或退出 |
| LocalUnlockStore | Shell 侧可选的 Windows DPAPI（`CurrentUser`）本地解锁凭据存储，用于开机静默自启自动解锁活跃 Profile |
| `log_id` | 独立日志层单写者分配的单调递增日志序号，跨 Core/Shell 合流后唯一 |
| SAS | 首次信任确认时两端对照的 6 位安全短码 |

### 5.0.7 Windows 外壳代码结构与 Native AOT 纪律

为防止桌面壳膨胀成难以维护的巨型文件，并从首日起守住 .NET 10 R2R 与 AOT / Trim 兼容，Windows 外壳遵守以下结构纪律：

1. **单文件行数预算**：手写 C# 业务代码（ViewModel / Service / Adapter / Host / View 后台代码）单文件目标 **≤ 500 行**，硬上限 **≤ 600 行**（不含 UniFFI 自动生成绑定与 WinUI XAML 生成代码）。超限必须按职责拆分，禁止堆叠上帝类。
2. **Core Bridge 分域拆分**：`CoreHost` 不得做成单文件巨型门面，按职责拆分为：
   * `CoreLifecycleHost`（`list_profiles` / `delete_profile` / `new` / `shutdown` / `CoreState` 状态机与重试）；
   * `CoreDataPlane`（五个 `cb_data_*` 零拷贝原语、租约守卫与 `ExportLease` 生命周期）；
   * `CoreCallbackBridge`（事件回调、日志回调、`KeyStoreProvider` 回调与关闭静默闸门）。
3. **Logs 页模块化拆分**：保留离线 Monaco 主视图与会话常驻体验，但强制拆分为独立小模块：`LogStoreBridge`、`LogQueryController`、`LogDocumentProjection`、`MonacoBridgeHost`、`MonacoResidencyController`、`LogsViewModel`，每个模块严守单文件上限。
4. **窗口基础设施拆分**：窗口扩展拆分为 `WindowChrome`（标题栏/拖拽）、`WindowPlacement`（多屏/DPI 定位与尺寸持久化）、`WindowBackdrop`（Mica/Acrylic）与 `WindowVisibilityGate`（隐藏/恢复门控）。
5. **性能探针编译期隔离**：帧率/拖拽/启动诊断探针必须隔离在 `#if CLIPBRIDGE_PERF_TRACE` 条件编译与独立 `Diagnostics/` 目录下，**零侵入**生产页面逻辑与默认发布路径。
6. **Native AOT / R2R 纪律**：
   * `ClipBridgeShell_CS.Core`（含 UniFFI 生成绑定与 5 个零拷贝数据面原语）强制零反射，必须通过 `.NET 10` AOT / Trim Analyzer 0 警告；
   * WinUI 3 主程序 `ClipBridgeShell_CS` 的交付形态为 **Release x64 Self-Contained + R2R**，不宣称整应用已通过 `PublishAot=true`；
   * XAML 数据绑定一律使用编译期 `x:Bind`，禁止新增运行期反射 `Binding`；
   * 宿主偏好与内部消息序列化一律使用 `System.Text.Json` Source Generator（`[JsonSerializable]`），禁止反射序列化；
   * 禁止依赖动态代码生成（`System.Reflection.Emit`）或未标注 AOT 安全的第三方 UI 反射库。
7. **生成绑定直接消费**：UniFFI 生成绑定配置 `access_modifier = "public"`；Shell 层直接消费生成的强类型 DTO、事件与异常，禁止手写第二套镜像 DTO 映射层。

---

## 5.1 系统集成与宿主契约

### 5.1.1 进程生命周期与 CoreState

Shell 对 UI 暴露的宿主级状态机：

* `NotLoaded`：进程刚启动，尚未探测 Profile 列表。
* `SetupRequired`：`<data_root>/profiles.json` 中无任何 Profile；主窗口展示首次引导（Onboarding：创建 Profile、设置账号口令、一次性展示并确认抄录 160-bit 恢复密钥）。
* `Locked`：存在活跃 Profile，但未启用本机记住解锁凭据、或自动解锁口令失效；等待用户在解锁页/托盘弹窗输入账号口令（或切换/新建 Profile）。
* `Loading`：正在创建 `CoreClient`、注入配置/安全存储/回调、执行基础查询。
* `Ready`：`new` 成功、事件与日志回调已注册、`health_snapshot` 可读、基础查询成功。
* `Degraded`：原生库/绑定缺失、版本不匹配、初始化失败、`.profile.lock` 不可用、安全存储失败、或运行中回调连续致命异常。
* `ShuttingDown`：已进入退出流程，拒绝新命令。

约束：

* 所有依赖 Core 的 UI 动作以 `CoreState` 判定可用性；禁用而不是崩溃。
* `SetupRequired` / `Locked` 是正常的身份门槛态，**不得**伪装或归入 `Degraded`。
* `SetupRequired` / `Locked` / `Degraded` 时仍允许：基础宿主设置（主题/语言）、托盘、日志页（若日志层可用）、诊断信息、退出。
* 运行中进入 `Degraded` 后不再接受依赖 Core 的写操作；用户可选择“重试初始化”或退出。重试只重新初始化 `CoreHost`，不绕过安全存储、Profile 锁或版本校验。
* `CoreState` 是 Shell 生命周期状态，不等同于 Core 内部的网络/服务健康状态；后者以 `health_snapshot` 和类型化 Core 事件为准，由 `StatusStore` 另行展示。

### 5.1.2 单实例与启动顺序

* **单实例**：同一用户会话只允许一个 `ClipBridgeShell_CS` 进程。第二次启动必须激活已有实例的主窗口（或按第二实例的启动参数打开 QuickPaste），不得创建第二个 Core 实例、第二个剪贴板适配器或第二个托盘图标。
* **窗口先于 Core（前台启动）与静默进托盘（开机自启）**：
  * 普通用户启动：主窗口骨架在 Core 初始化前可见，避免启动被 Rust 加载、Profile 打开或日志刷新阻塞（冷启动目标见 5.8.10）；
  * 开机自启（带 `--background` / 静默参数）：不强制弹出主窗口，后台完成日志层、托盘与 Core 自动解锁；若处于 `SetupRequired` 或 `Locked`（未保存解锁凭据或自动解锁失败），托盘图标显示“待解锁”状态并发一条低打扰通知，用户点击托盘或通知后再显示解锁/引导窗口，不强抢前台。
* 推荐启动顺序：

1. 启动单实例门禁与宿主偏好服务。
2. 建立启动日志缓冲（有界）；初始化 `LogStoreBridge`，刷新启动缓冲。
3. 注册 Shell `ILogger` 提供程序，日志写入独立日志层。
4. 解析 `data_root`/`app_data_dir`/`log_dir`；创建 `KeyStoreProvider` 与 `LocalUnlockStore`；初始化托盘；前台启动时创建主窗口骨架并显示。
5. 调用顶层 `list_profiles(data_root)`：
   * 若无 Profile → 进入 `SetupRequired`，展示首次引导流（建 Profile、设口令、一次性展示并确认抄录 160-bit 恢复密钥、可选勾选“在此设备上记住解锁凭据”）；
   * 若存在活跃 Profile 且 `LocalUnlockStore` 存在受 DPAPI 保护的解锁凭据 → 自动进入 `Loading` 并调用 `CoreClient::new(..., Unlock)`；自动解锁失败则清除失效凭据并转入 `Locked`；
   * 若存在活跃 Profile 但未保存解锁凭据 → 进入 `Locked`，等待用户输入口令（或切换/新建 Profile）。
6. `CoreClient::new` 注入 `CoreConfig`、类型化事件回调、`LogSinkCallback` 与 `KeyStoreProvider`；Core 获取 `.profile.lock`、打开 Profile、按需向 Provider 取/存 `DeviceKey`。
7. `new` 成功后调用 `health_snapshot`、`get_policy`，对 `list_history`、`list_peers`、`list_transfer_tasks` 各做一次首页对账，再进入 `Ready`。
8. 启动 `ClipboardAdapter` 监听（受 Core 策略驱动）、全局热键并预热隐藏的 `QuickPasteWindow`。

* 启动失败的错误必须可解释：Shell 展示强类型错误与诊断码，日志记录失败原因，但不写入敏感内容。
* 窗口隐藏/最小化不销毁日志页/Monaco；见 5.6.5。

### 5.1.3 目录、Profile 与数据所有权

Shell 生成以下目录并注入；所有权必须按表执行：

| 目录/文件 | 所有者 | 内容与约束 |
|---|---|---|
| `<data_root>/profiles.json` | Core | Profile 索引与当前活跃 Profile；Shell 不解析、不修改 |
| `<data_root>/profiles/<profile_id>/` | Core | 一个账号一个物理目录；`state.db (+ -wal/-shm)`、`blobs/`、`outboard/`、`previews/`、`staging/`、`exports/`、`.profile.lock` |
| `data_root` | Core（Profile 部分） | 默认安装版位于 `%LOCALAPPDATA%\ClipBridge`；便携版为 `<exeDir>\data`（不可写时按发布规范回退并在启动时明确提示）。Shell 不直接写 Profile 内任何文件 |
| `app_data_dir` | Shell | 宿主 UI 偏好与 Shell 临时运行数据；不进入 Core 数据库、不跨设备同步 |
| `log_dir` | Shell / 独立日志层 | `app_data_dir` 下的独立日志目录（含 `logs.db` 与降级日志）；Core 不读写；与 `profiles/` 物理分离 |
| `<SystemTemp>/ClipBridge/...` | Shell | 剪贴板格式转换等短生命周期临时文件；用完清理，不进入 Core 数据根、不进入备份 |

硬约束：

* **Core 只写** `data_root/profiles.json` 与 `data_root/profiles/<profile_id>/`；Core 不写当前工作目录，不写 `log_dir`，不写 `app_data_dir` 的宿主偏好。
* **Shell 只写** `app_data_dir`、`log_dir` 与系统临时目录；不得直接打开、枚举、删除或重建 `profiles/` 内文件（包括密钥、数据库、CAS、导出物、传输暂存）。
* `.profile.lock` 由 Core 在整个生命周期内持有。锁不可用时进入 `Degraded`，Shell 不得删除锁文件或绕过。
* 清理、GC、Prune、恢复等操作只能由 Core 在 Profile 内执行；Shell 的“清理缓存”按钮只调用 `trigger_gc`，不删除目录。
* 便携模式下 `app_data_dir`/`data_root` 的物理目录可能相邻或相同父路径，但所有权仍按上述逻辑分离：Core 只触碰 `profiles.json`/`profiles/`，日志层只触碰 `log_dir`，Shell 偏好只触碰自己的设置文件。
* 数据备份与身份迁移包只由 Core 读写；Shell 只负责用户确认、路径选择、口令输入与生命周期编排（见 5.1.7）。

### 5.1.4 CoreHost、UniFFI 控制面与零拷贝数据面

#### 5.1.4.1 绑定与构建约束

* 组合固定为 **`uniffi = "=0.31.0"` + `NordSecurity/uniffi-bindgen-cs` tag `v0.11.0+v0.31.0`**（精确 commit SHA `e10ce410eb3a10cc19c7928b93ea8d84e038c034`）；版本单源见 [engineering-plan.md](<docs/engineering-plan.md>)，CI 中锁死并校验生成绑定零 diff。
* 单原生交付库 **`cb_core_ffi.dll`** 同时导出两个独立 UniFFI namespace：**`cb_core`**（`CoreClient` + 顶层 `list_profiles`/`delete_profile`/`core_error_code`）与 **`cb_log_store`**（`LogStoreClient`），两 crate 在 Rust 侧零 Cargo 耦合。Shell 不得手写控制面互操作、字符串事件名或 JSON 命令信封。
* 生成绑定编译进 `ClipBridgeShell_CS.Core`，必须在 `.NET 10` 下保持零反射并通过 AOT / Trim Analyzer 0 警告；不得依赖运行期反射序列化、动态代码生成或手写原生互操作胶水。
* WinUI 3 主程序 `ClipBridgeShell_CS` 以 **Release x64 Self-Contained + R2R** 交付；不得宣称整应用已通过 `PublishAot=true`。
* 唯一的原始 C 边界是五个 `cb_data_*` 原语（见 5.1.4.3），由 `CoreHost` 的内部薄封装承接；页面、ViewModel、Store 不得直接接触这些符号。
* 生成绑定的版本、Core 的二进制版本与协议版本记录在 `CoreDiagnostics` 中；不匹配时进入 `Degraded` 并给出升级提示，不得继续运行在不确定的 ABI 上。

#### 5.1.4.2 CoreClient 控制面方法全集

以下为 Windows 外壳使用的 `CoreClient` 方法全集。Shell 不得新增第二套控制面通道；业务失败优先由类型化事件表达，入口错误使用强类型错误。

| 方法 | 用途（Shell 侧） | 关键约束 |
|---|---|---|
| `list_profiles` / `delete_profile`（顶层） | 列出 `<data_root>/profiles.json` 元数据 / 删除未持锁的离线 Profile（联动 `delete_device_key`） | 可在 `CoreClient::new` 前调用；Shell 严禁绕过 Core 直接读写 `profiles.json` 或删除 `profiles/` 目录 |
| `core_error_code`（顶层） | 从 `CoreError` 提取稳定 1:1 枚举 `CoreErrorCode` | Shell 本地化错误文案的唯一依据；禁止解析英文 `message` 文本分支判断 |
| `new` | 构造客户端，注入 `CoreConfig`（含 `CoreAuthMode`）、回调、`KeyStoreProvider` | 失败返回强类型错误；不把业务策略/限额/网络策略塞进配置；一个活跃 Profile 一个客户端 |
| `shutdown` | 停止 Core 并释放；排空并在返回前置静默闸门 | 返回后零回调；Shell 必须等待其完成后再释放回调委托/日志层 |
| `health_snapshot` | 获取 Core 运行状态、版本、活动 Profile、缓存/网络轻量计数等 | 纯原子无锁快照、零 SQL、零跨线程往返；不承载全表聚合；只在状态变化/页面可见时读取 |
| `ingest_clipboard_meta` | 先经数据面 `cb_data_ingest_*` 取 `CbBlobReceipt`（含 `lease_id`），再提交 `ClipboardMeta`（含 `acknowledge_over_soft`） | 大载荷只走数据面；超软限且 `acknowledge_over_soft=false` 时返 `CoreError::SoftLimitExceeded`，由用户确认后再传 `true` 重提交；不阻塞监听线程 |
| `list_history` | 历史元数据分页（含置顶、缓存状态等轻量字段） | 只读连接；游标由 Core 返回，Shell 不解析/构造；不返回大正文 |
| `search_history` | 关键字 + 过滤条件的历史搜索 | 走 Core SQLite FTS5 有界候选窗口；不返回大正文；25,000 条 p95 目标 ≤150 ms（Core 侧） |
| `ensure_representation_ready` | 按需拉取条目/表示的正文或文件，返回 `FetchHandle { fetch_id, already_ready, .. }` | `already_ready == true` 时短路直读，不等待终态事件；`false` 时等待恰好一个 `RepresentationReady` / `FetchFailed`；可 `cancel_fetch` |
| `cancel_fetch` | 取消一次剪贴板内容拉取 | 幂等；取消不保证已完成的传输回滚，但 Shell 必须忽略过期完成事件 |
| `set_item_pinned` | 设置/取消条目的 Core 置顶位 | 结果以 Core 事件回推；Shell 不在本地保存 pin 集合 |
| `delete_item` | 全设备同步删除条目，写入 OpLog Tombstone | 默认删除语义；30 天防复活窗口由 Core 维护；Shell 不做本机隐藏第三态 |
| `evict_item_local_cache` | 仅清理本机内容缓存，保留元数据 | 不写 Tombstone、不跨设备删除；条目回到可重新拉取状态 |
| `materialize_item_export` / `release_export` | 将就绪的 `file_list` 表示物化至受控 `exports/<export_id>/` 目录并返回 `ExportLease` / 释放导出物化 | 写入 `CF_HDROP` 时使用并由 `ClipboardHold` 持有至剪贴板被覆盖或退出；禁止把 `blobs/` 哈希路径暴露给目标应用 |
| `create_transfer_task` | 发送方创建定向传输任务（目标 `endpoint_id` + 本地文件路径句柄列表） | 入口只校验/入队并立即返回 `task_id`；哈希与调度在 Core 后台；文件字节永不过 FFI |
| `list_transfer_tasks` | 任务分页/过滤（状态、方向、对端、游标） | 只读池；启动/重连后拉一次，之后靠事件增量，不轮询 |
| `control_transfer_task` | 接受/拒绝/暂停/继续/取消/重试任务 | 幂等；结果通过 `TaskUpdated` 推进；Shell 不直接改任务状态 |
| `list_peers` | 对端列表：设备名、`endpoint_id`、在线状态、最后见到、信任状态、共享规则 | 启动/重连/页面进入时对账；之后靠 `PeerUpdated`；不轮询 |
| `approve_peer` | 将 `PendingTrust` 对端批准为 `Trusted` | 用户确认 SAS 后调用；幂等；服务端校验会话与当前状态 |
| `revoke_peer` | 撤销信任 | 立即停止与该对端的元数据/任务交换；不删除 Core 数据目录 |
| `set_peer_policy` | 设置某对端的 `share_to` / `accept_from` 等规则 | 权威在 Core；结果由 `PeerUpdated` 回推；Shell 不保存副本 |
| `export_pair_ticket` | 导出跨网首次配对票据 `cb-pair://...` | Shell 只复制/展示/编码二维码，不解析/不改写；有效期与一次性由 Core 管理 |
| `import_pair_ticket` | 导入票据并发起首次建连 | Shell 不解析票据；导入不等于信任；仍按信任策略进入 `PendingTrust` 或自动信任 |
| `get_policy` | 读取 `profile_policy` 快照（采集/共享、限额、GC 配额、信任策略、任务策略等） | 唯一策略真相源；Shell 不提供本地默认值作为业务后备 |
| `update_policy` | 修改 `profile_policy` | 每次修改发送完整意图；结果由 `PolicyUpdated` / `PeerUpdated` 回推；UI 不做本地提交后猜测 |
| `trigger_gc` | 按 Core GC 配额执行可回收缓存清理 | Shell 不删除文件；清理不影响 `staging/tasks/` 与传输任务；结果通过健康快照/事件反映 |
| `export_data_backup` | 导出 Profile 数据备份（数据库与可选对象；不含 `DeviceKey`；支持可选加密口令 `passphrase`） | 明文导出（`passphrase=None`）前必须向用户展示高风险提示；日志与宿主偏好不在 Core 备份内 |
| `restore_data_backup` | 原子恢复数据备份到当前 Profile（支持加密或明文备份） | **在运行中的 `CoreClient` 上直接调用**，由 Core 内部校验、排空并在恢复成功后自动切至 `Stopped`；Shell 随后释放并重建 `CoreClient`；恢复到新机/新 Profile 视为新 `EndpointId` |
| `export_identity_bundle` | 用独立口令导出加密身份迁移包（`DeviceKey` + Profile） | 口令由用户输入，Shell 不保存/不记录；迁移后延续原 `EndpointId` 与信任 |
| `import_identity_bundle` | 导入加密身份迁移包并恢复身份 | **在运行中的 `CoreClient` 上直接调用**；覆盖前二次确认；Core 内部校验、排空、写密钥并切至 `Stopped`，Shell 随后重建 `CoreClient` |
| `rotate_account_password` | 修改账号口令 | 仅重 Wrap `SpaceKey`，零全量内容重加密；Shell 只收集旧/新口令，不派生密钥 |
| `on_host_signal` | 上报宿主信号：`NetworkChanged` / `SystemSleep` / `SystemWake` / `WindowVisibility` / `AppForeground` / `AppBackground` | 同步非阻塞入口；桌面端主要上报前四项（全枚举共 6 项）；`ShuttingDown` 后不得调用 |

> 命名说明：上表是控制面方法全集，与 [ClipBridge项目核心文档.md](<ClipBridge项目核心文档.md>) §4.5 逐项对齐。`CoreEvent` 权威变体包括 `PhaseChanged`、`ItemAdded`、`ItemUpdated`、`ItemDeleted`、`RepresentationReady`、`FetchProgress`、`FetchFailed`、`PeerUpdated`、`PeerPresenceChanged`、`PendingPeerApproval`、`PolicyUpdated`、`SpacesUpdated`、`SyncUpdated`、`TaskUpdated`、`TransferProgress`、`AccountKeyRotated`、`AccountPasswordRotated`、`StreamGap`（**无** `ContentReady`/`CoreStateChanged`/`HistoryReset`）。Shell 严禁使用字符串事件名或 JSON 字段拼装。

> 同步与删除的底层语义由 Core 的 Per-Origin Version Vector E2EE OpLog 承载；Shell 不解析、不写入 OpLog，只消费条目、策略、设备与任务事件。

#### 5.1.4.3 零拷贝数据面原语

数据面只有五个极窄原语；参数次序与句柄类型以 Core 的 FFI 规格为准，Shell 只在 `CoreHost` 内封装：

| 原语 | 语义 | Shell 侧规则 |
|---|---|---|
| `cb_data_ingest_bytes` | 携带 `instance_id` 将一段原始字节摄入 Core，返回 `CbBlobReceipt { lease_id, blake3[32], size_bytes, durable }` | C# 侧用 `fixed` 钉扎托管内存，指针仅在同步调用期有效；Core 返回前完成流式消费；租约 TTL 30s，需尽快提交 `ingest_clipboard_meta` |
| `cb_data_ingest_file` | 携带 `instance_id` 将受控本地文件摄入 Core，返回 `CbBlobReceipt` | 路径仅在同步调用期有效；Core 打开并流式消费后返回；Shell 随后才可删除自己的临时文件，不得删用户源文件 |
| `cb_data_open_blob_path` | 携带 `instance_id` 与 `flags`（`CB_DATA_OPEN_DEFAULT` / `CB_DATA_OPEN_PREVIEW` 缩略图）为已就绪内容打开只读路径与租约（TTL 300s） | 仅用于 Core 返回的就绪内容或缩略图；路径只读；不得自行拼 `blobs/` 或 `previews/` 路径；用完必须释放 |
| `cb_data_read_slice` | 携带 `instance_id` 从有效读租约按偏移/长度返回 Core 拥有的只读 `CbSlice { ptr, len }` | C# 在释放该租约前只读访问/拷贝（如 `ReadOnlySpan<byte>`），禁止跨租约释放或跨 `shutdown` 持有 `ptr`；不经 JSON/Base64 |
| `cb_data_release_lease` | 携带 `instance_id` 释放读取/摄入租约（并使关联 `CbSlice` 失效） | 幂等；在所有成功/失败/取消分支都要执行；受 Core `data_plane_in_flight` 关闭屏障保护 |

数据面红线：

* 图片、大文本、文件列表与文件字节 **严禁** 经过控制面 JSON/Base64；控制面 DTO 只能包含标识、类型、大小、截断预览、哈希/引用与短句柄。
* `list_history`/`search_history` 只返回轻量元数据（预览文本按 Core 规定截断、缩略图引用等）；Shell 不得请求正文用于列表显示。
* 系统剪贴板的图像写入优先使用只读路径/租约；文本通过 `cb_data_read_slice` 有界读取；`file_list` 通过 `materialize_item_export` 写入 `CF_HDROP` 并由 `ClipboardHold` 在剪贴板被覆盖或退出时调用 `release_export`；不得用大 `byte[]` 穿过 UniFFI 控制面。
* 数据面调用的文件路径不会被 Shell 用作业务信任依据；Core 做路径安全、哈希与校验。Shell 只读 Core 给出的租约路径。

#### 5.1.4.4 线程、并发、关闭与回调静默闸门

* **并发**：Core 对象本身线程安全，允许 Shell 多线程并发调用查询、摄入、导出等；**禁止**用一把全局粗锁串行化全部 FFI 调用。`CoreHost` 只允许持有生命周期状态锁（`new`/`shutdown`/重试的串行化），不得扩大为所有方法的总锁。
* **UI 线程**：UI 线程只发起异步 `Task<T>` 并等待；禁止 `.Result`、`.Wait()` 或在 UI 线程做哈希、解析、图像解码、磁盘 IO。长操作期间 UI 保持可交互并可取消。
* **回调线程**：Core 回调线程不是 UI 线程。回调函数只允许：读取类型化参数 → 复制轻量字段 → 入有界通道 → 返回。禁止：
  * 做磁盘 I/O、哈希、图像处理、等待 UI；
  * 调用会同步回到 Core 的 API（避免跨语言重入/死锁）；
  * 持有 UniFFI 借用引用、裸指针或租约跨越回调返回；
  * 抛出异常到原生代码。
* **关闭闸门**：
  * `CoreHost.ShutdownAsync()` 调用 `shutdown` 并等待完成；返回后，Core 物理保证不再有任何回调触达宿主。
  * Shell 必须在 `shutdown` 返回之前保持回调委托与原生引用有效；返回之后再解除根保持、释放回调句柄。
  * `shutdown` 返回后，`CoreHost` 进入 `ShuttingDown`/释放状态，拒绝新命令；迟到的回调（仅可能是实现缺陷）必须由 Shell 侧防御性闸门直接返回，不得触碰已释放对象。
  * 事件泵与日志写入队列在 `shutdown` 返回后停止接收 Core 回调；已入队事件可丢弃或丢弃 UI 更新，但不得阻止日志层刷新。
* **背压**：Core 的日志/进度/事件面向 Shell 时必须有界；Shell 端关键事件不丢（见 5.2.4），可合并进度只保留最新值。

#### 5.1.4.5 CoreConfig 与版本门禁

`CoreConfig` 严格对齐 [ClipBridge项目核心文档.md](<ClipBridge项目核心文档.md>) §4.5.2，只包含 `instance_id`、`data_root`、`profile_id`、`device_name`、`account_uid` 与显式状态机 **`auth: CoreAuthMode`**（`CreateProfile { account_password, recovery_key }` / `Unlock { account_password }` / `RecoverWithKey { recovery_key, new_account_password }`）；回调函数（`KeyStoreProvider`、`CoreEventSink`、`LogSinkCallback`）同 `CoreConfig` 一并注入 `CoreClient::new`。

* **不含任何业务或网络策略**：采集/共享开关、限额、设备规则、GC 配额、自动信任策略与 `NetworkPolicy`（`mdns_enabled`/`relay_mode`/`relay_custom_urls`）全部归 `ProfilePolicy`，由 `get_policy`/`update_policy` 热读写。
* **不得含**：`log_dir`/`logs.db` 路径（日志层独立）、宿主 UI 偏好、`Shell` 自己的设置对象。
* 版本门禁：Core 版本、生成绑定版本、UniFFI 工具链版本与 Profile schema 版本必须兼容；不兼容进入 `Degraded`，关闭依赖 Core 的功能，给出诊断与升级提示。

### 5.1.5 KeyStoreProvider 与每 Profile Ed25519 DeviceKey

* Core 为每个 Profile 生成独立的 Ed25519 `DeviceKey`；公钥作为 `EndpointId`/`DeviceId`。同机多个 Profile 的网络身份互不关联。
* Shell 实现 `KeyStoreProvider` 回调，由 Core 在启动/创建 Profile 时调用：
  * 读取该 Profile 的私钥；不存在时 Core 生成，并通过 Provider 要求 Shell 保存；
  * Shell 只负责存取与保护，不参与密钥判断、不比较公钥、不自行生成身份。
* Windows 存储与便携边界：
  * 使用 **Windows DPAPI（CurrentUser）与 Credential Manager** 保护；条目命名空间固定为 `clipbridge/profile/<profile_id>/device_key`。
  * 优先 Credential Manager 受保护条目；便携模式下可使用 DPAPI（CurrentUser）保护的凭据文件，但**DPAPI 天然绑定当前机器与当前 Windows 用户**，跨机器拷贝便携目录后无法解密旧 `DeviceKey`，跨机迁移设备身份必须走加密身份迁移包（`export_identity_bundle` / `import_identity_bundle`）。
  * **同步非交互约束**：`KeyStoreProvider` 回调在 Core 后台线程同步调用，严禁切回 UI 线程或弹出 Windows Hello / UAC / 对话框；权限不足或不可用时直接返回 `CoreError::KeyStoreFailure`，绝不回退到明文文件或注册表。
* **可选的本机自动解锁凭据（`LocalUnlockStore`）**：
  * 为支持开机静默自启进托盘，Shell 允许用户显式启用“在此设备上记住解锁凭据”（默认开启，可在 Settings → Account & Security 随时关闭并立即清除）；
  * 该凭据独立存于 Windows DPAPI（`CurrentUser`）/ Credential Manager，命名空间固定为 `clipbridge/profile/<profile_id>/account_credential`，与 `DeviceKey` 分开存储、分开清理；
  * 修改账号口令成功（`rotate_account_password`）后同步更新本机解锁凭据；用户登出、锁定或取消勾选后立即擦除；若 DPAPI 不可用则退回手动输入（`Locked`），严禁明文落盘。
* 明文原则：Shell 不得在日志、诊断、设置、错误消息、备份、崩溃转储、临时文件中写入私钥；向 Core 传递后不得在 Shell 层长期缓存，并尽快清理临时缓冲区。不得把私钥写入 Profile 目录或 `logs.db`。
* Shell 不得私自删除、覆盖、移动密钥条目；不得删除或重建 `profiles/<profile_id>/`。密钥与 Profile 的恢复/迁移只能走 Core 的备份/身份迁移入口。
* 安全存储不可用（Credential Manager/DPAPI 失败、权限被拒）时：`new` 失败并进入 `Degraded`，提示“无法访问 Windows 安全存储”；**严禁**以降级模式生成临时明文身份继续运行。

### 5.1.6 账号口令、SpaceKey 与改密码

* `AccountRootKey` 由账号口令经 Core 的 Argon2id 派生；Shell 只收集输入并交给 Core，不实现 KDF、不缓存派生密钥。
* 新建/修改口令的 Shell 侧约束：至少 12 字符并通过熵门槛；创建 Profile 时由 Core/安全随机数生成 **160-bit（20B）`RecoveryKey`** 并以 **Crockford Base32（32 字符，输入归一化 `I/L→1`、`O→0`）**展示给用户抄录；口令与恢复密钥只展示一次，不落盘、不进日志。
* **离线改密联动提示**：若其他已信任设备离线修改账号口令，本机收到 `CoreEvent::AccountPasswordRotated { endpoint_id }` 时，Shell 在非阻塞提示栏与 Settings → Account & Security 引导用户校验/更新本机口令或按需使用恢复密钥解锁。
* 每个 `space_id` 的 `SpaceKey` 为独立随机 32 字节密钥，分别由 `AccountRootKey` 与 `RecoveryKey` 包裹；Shell 不接触、不派生、不保存 `SpaceKey`。
* 修改账号口令调用 `rotate_account_password`：Core 重新包裹 `SpaceKey`，**零全量内容重加密**。Shell 收集旧口令与新口令，调用后展示结果；失败不得把本地 UI 伪造成成功状态。
* 两台离线独立初始化的设备首次相遇时，`SpaceKey` 收敛规则（`space_epoch` → `created_ms` → `space_key_id`）由 Core 执行；Shell 不做密钥比较或冲突裁决。
* 登录/解锁/改密码失败的错误只显示核心提供的可解释信息；不回显口令长度以外的内容。

### 5.1.7 数据备份、恢复与加密身份迁移

两类导出必须严格区分，Shell 的 UI 文案、确认框与后果说明不得混淆：

| 能力 | 方法 | 包含内容 | 恢复后果 | Shell 规则 |
|---|---|---|---|---|
| 数据备份 | `export_data_backup` / `restore_data_backup` | Profile 数据库与可选对象（支持可选口令加密 `passphrase`）；**不含 `DeviceKey`**；不含日志、宿主偏好 | 恢复到新机/新 Profile 时视为新的 `EndpointId`，原设备信任与配对关系不延续 | 明文导出前展示高风险提示；恢复前确认覆盖并由运行中 `CoreClient` 原子执行后重建客户端 |
| 加密身份迁移包 | `export_identity_bundle` / `import_identity_bundle` | 用户独立口令加密的 `DeviceKey` + Profile | 导入后延续原 `EndpointId` 与信任关系 | 必须使用独立于账号口令的迁移口令；口令不保存/不记录；覆盖当前身份前二次确认 |

流程约束：

* 数据备份导出可选择“仅数据库/包含对象”等 Core 支持的选项；Shell 只传用户选择，不自行复制文件。
* 恢复数据备份的固定顺序：用户确认（及加密备份口令）→ 关闭 QuickPaste / 停止剪贴板适配器 → **在运行中的 `CoreClient` 上调用 `restore_data_backup`**（Core 在替换前完成完整性校验，校验失败不中断当前会话；校验通过后内部排空、原子替换并切至 `Stopped`）→ Shell 释放旧客户端 → 用新 `CoreClient::new` 重建 Stores。Shell 严禁自行读写或替换 Profile 目录。
* 导入身份迁移包同理，**在运行中的 `CoreClient` 上直接调用 `import_identity_bundle`**；Core 校验通过后内部排空并通过 `KeyStoreProvider` 替换 `DeviceKey` 再切至 `Stopped`，Shell 随后重建 `CoreClient`。若校验失败，原身份与会话保持可用。
* 数据备份/身份迁移包都不包含 `logs.db`、Shell 宿主偏好、系统临时文件；用户选定的传输目标目录也不在 Core 备份范围内。
* 所有口令/迁移口令的输入框使用密码样式，不写入诊断导出；复制诊断信息时剔除相关字段。

### 5.1.8 桌面宿主信号 on_host_signal

Windows 桌面壳必须向 Core 上报以下信号；Shell 只报告宿主事实，不做连接/任务/策略裁决：

| 信号 | Windows 触发来源 | Shell 处理 |
|---|---|---|
| `NetworkChanged` | 系统网络可用性/地址变化、接口切换（Wi‑Fi/有线/VPN）、恢复联网 | 去抖后调用 `on_host_signal(NetworkChanged)`；Core 负责重新评估发现/连接/Relay；Shell 不重启 Core、不清缓存、不手工重连 |
| `SystemSleep` | 系统挂起/睡眠通知 | 调用 `on_host_signal(SystemSleep)`；由 Core 处理任务 `Paused{reason:"system_suspend"}` 等状态；Shell 不得自行把任务改成 Paused |
| `SystemWake` | 系统恢复通知 | 调用 `on_host_signal(SystemWake)`；Core 自行恢复到 `Queued` 等状态；Shell 重新读取一次健康快照/对账，不做常驻轮询 |
| `WindowVisibility` | 主窗口显示/隐藏、最小化/恢复、切换显示状态 | 调用 `on_host_signal(WindowVisibility)`；同时 Shell 自己的可见性门控仍负责暂停 UI 轮询/日志读取；不把该信号当作采集或共享开关 |
| `AppForeground` / `AppBackground` | 桌面端保留枚举对齐（移动端主用；Windows 必要时可按应用前后台切换上报） | 同属 6 项 `HostSignal` 统一枚举，同步非阻塞上报 |

规则：

* 信号去抖（例如网络变化 300–500 ms 合并）；避免系统事件风暴。
* `ShuttingDown` 或 `shutdown` 返回后不得再上报任何宿主信号。
* 信号不携带用户业务意图；Shell 不通过信号间接修改 `profile_policy`。
* “计费网络/省电模式是否继续传输”如果作为 Shell 宿主偏好存在，只能通过 `control_transfer_task(pause/resume)` 表达；Shell 不在本地标记任务状态（见 5.8.6）。

### 5.1.9 降级与诊断模型

`CoreDiagnostics`（只读、脱敏）至少包含：

* 外壳版本、Core 版本、协议版本/能力位摘要、UniFFI 绑定与生成工具链版本。
* 原生库路径、加载/绑定错误、最近一次 `new` 错误、最近一次回调异常计数。
* `CoreState`、`health_snapshot` 的可用性状态、活动 Profile 标识。
* `data_root`、`profiles/<profile_id>/`、`log_dir`、`app_data_dir`（只读展示）。
* 便携模式是否回退、日志层是否可用/降级、`logs.db` 路径（只读）。
* 不回填：私钥、口令、恢复密钥、SAS、票据内容、剪贴板正文、用户文件内容。

降级行为：

* 原生库/绑定缺失或初始化失败：UI 正常启动，Core 功能区禁用，托盘与设置可用；显示原因与“复制诊断信息”。
* 日志层失败：Core 与 UI 仍可运行；Shell 日志进入有界降级文件/内存缓冲，Logs 页显示“日志存储不可用”与路径；不得阻塞 Core 回调。
* 回调连续异常：停止向 UI 投递该事件源，记录诊断并进入 `Degraded`；不把异常抛回原生代码。
* 运行时致命错误不自动无限重试；用户显式重试后才重建 CoreHost。

---

## 5.2 事件流与 Stores

### 5.2.1 事件接入线程模型

* Core 通过 UniFFI 生成的类型化回调推送事件；Shell 在回调实现中只做字段复制并入有界队列，然后立即返回。
* 事件分为：
  * **关键通道**：状态变化、策略更新、设备更新、条目新增/删除/置顶、内容就绪/失败、任务状态终态等；不得静默丢弃。
  * **可合并通道**：传输进度、缓存/网络计数等高频可合并数据；按 `task_id`/`fetch_id`/`item_id` 合并为最新值，UI 侧可再按帧合并。
* 工作线程 `EventPumpWorker`：
  * 消费队列，校验关联（`item_id` / `endpoint_id` / `task_id` / `fetch_id`）；
  * 更新 Stores（仅在 UI Dispatcher 上应用投影）；
  * 发出一次性的 UI 事件（超限确认、SAS 确认、接收任务确认、写剪贴板失败提示等）。
* UI 投影更新按帧/批合并（例如 16–33 ms），避免每条事件触发一次布局/绑定。
* 页面/ViewModel 不直接订阅原生回调，只订阅 Stores 与 UI 事件通道。

### 5.2.2 Stores 投影（UI 的唯一数据源）

| Store | Key | 主要字段 | 说明 |
|---|---|---|---|
| `HistoryStore` | `item_id` | `kind`、`preview_text`、来源 `origin_device_id`、`sort_ts`、`total_bytes`、`pinned`、`is_deleted`、预览缩略图引用、可用的表示列表 | 只存轻量元数据；不保存正文/大图；排序与分页顺序由 Core 查询结果决定 |
| `ContentStore` | `(item_id, rep_index)` | 内容状态（见 5.4.2）、`fetch_id`、进度、失败原因、就绪租约/本地可用标记 | Shell 会话内状态；不写入 Core；仅在本地生命周期内有效 |
| `PeerStore` | `endpoint_id` | 设备名、在线状态、`last_seen`、`trust_state`、`share_to`、`accept_from`、传输能力/最后地址摘要 | 只读投影；信任/共享规则修改走 Core 命令 |
| `TransferStore` | `task_id` | 6 状态、`reason`、方向、对端、文件/字节进度、`retry_count`、`next_attempt_ts`、`error_code`、目标目录 | 启动/重连时 `list_transfer_tasks` 对账，之后事件增量 |
| `PolicyStore` | 策略键 | Core `profile_policy` 只读快照：采集/共享、限额、GC 配额、信任策略、任务策略等 | 只由 `get_policy`/`PolicyUpdated` 更新；不提供本地写入 API |
| `StatusStore` | 单例 | `CoreState`、健康快照、日志层状态、启动/热键/后台相关状态摘要 | 不含业务策略裁决；图表只读健康快照计数 |

* 约束：Stores 是“状态”，EventPump 是“变化”。一次性交互（确认弹窗、通知、等待完成）使用 UI 事件通道，不在 Store 里伪造业务状态。
* `ContentStore` 与 `HistoryStore` 的条目状态一致；页面不得各自维护额外的条目状态名。
* 所有 Store 数据的最终一致性以 Core 查询对账为准；Shell 不保存跨会话的历史数据副本。

### 5.2.3 事件关联、Awaiter 与竞态

* 提供 `CoreAwaiter`（或分域 Awaiter）：
  * `WaitRepresentationReadyAsync(fetch_id, timeout, CancellationToken)`：等待对应 `fetch_id` 的 `RepresentationReady` / `FetchFailed` 终态事件（若 `FetchHandle.already_ready == true` 则直接短路，无需等待）；
  * `WaitTaskStateAsync(task_id, ...)`：用于任务确认/终态等待（UI 以 Store 为主）；
  * 等待完成必须校验 `fetch_id`/`task_id` 与请求匹配；过期结果丢弃。
* 取消：
  * 用户取消拉取 → `cancel_fetch(fetch_id)` + 取消等待，释放相关数据面租约；
  * 用户取消任务 → `control_transfer_task(cancel)`（终态），不依赖本地状态更新。
* 竞态与陈旧响应：
  * 搜索、列表、健康快照等异步请求带请求代次/可见性代次；窗口隐藏、页面切换、语言切换、Profile 切换后，旧代次结果必须丢弃。
  * 内容就绪事件可能晚于用户切换选中：Shell 以当前选中（`item_id`）为准，忽略过期内容；不得把旧条目的内容写到系统剪贴板。
  * `shutdown` 后不处理任何事件/结果。

### 5.2.4 背压、合并与对账

* 关键通道容量不足时，Shell 不能静默丢关键事件：应停止向 UI 提交过期投影、增加一次性“重新对账”标记，恢复后重新拉取 `list_history`/`list_peers`/`list_transfer_tasks` 与 `health_snapshot`。
* 进度/计数类事件不排队堆积：按 ID 合并，保持最新。
* 对账时机：启动、窗口从隐藏恢复、Core 重连/网络恢复后、Profile 切换后、事件通道确认丢失后；**不**做常驻轮询。
* 事件泵停止/重启时先清空队列，不把关闭后的 UI 更新发给已释放 ViewModel。
* `Logs`、`home charts` 等可见性依赖数据的读取必须按可见性门控；不可见时不向 Core/日志层发起查询（见 5.6.5 与 5.8.10）。

---

## 5.3 剪贴板采集、多表示与入口策略

### 5.3.1 目标

把 Windows 系统剪贴板变化转成 Core 可同步的“本地复制事件”，同时保持：

* 唯一系统剪贴板适配器；
* 多表示（Text / RichText HTML / Image / FileList）不拆成多个条目；
* 策略裁决在 Core，Shell 只做 UX 确认；
* 大载荷走零拷贝数据面；
* 自写回环不产生重复条目。

### 5.3.2 唯一 ClipboardAdapter 与职责边界

`ClipboardAdapter` 是 Shell 内唯一允许调用系统剪贴板 API 的组件，职责包括：

1. 监听系统剪贴板变化（内部 watcher）；去抖并读取可用格式。
2. 读取并规范化多表示数据，生成 `ClipboardSnapshot`（小载荷可在内存，大载荷写 Shell 临时文件或保留源文件路径）。
3. 将数据传输到 Core 数据面，并调用 `ingest_clipboard_meta` 提交元数据与裁决。
4. 将 Core 已就绪的内容按表示写入系统剪贴板（Home/History/QuickPaste 共用）。
5. 维护短期自写回环抑制令牌（写前登记，失败回滚，成功后短期抑制）；对全部写入（含 Shell 内部复制）生效。
6. 承载未来 OLE 延迟渲染的扩展接缝（当前不实现正式粘贴）。
7. 暴露显式“非采集读取”接口给需要从剪贴板导入文本的 UI（如导入配对票据）；该读取不得触发采集入库。
8. 对 Shell 内部复制（日志、诊断、票据等）提供“不产生新条目”的内部写入模式。

禁止：

* 页面/ViewModel/Store 直接调用系统剪贴板 API（包括日志页的复制动作和票据复制）。
* `ClipboardAdapter` 里做业务裁决、去重策略、限额判断或信任判断。
* 绕过 Core 直接写入远端或外部内容路径到系统剪贴板。

`ClipboardAdapter` 的监听启停由 Core 策略事件驱动：`PolicyUpdated` 显示采集关闭时停止上报（并在 UI 展示“采集已暂停”）；重新开启后恢复。该启停不是 Shell 独立开关，Core 仍是裁决者。

### 5.3.3 ClipboardSnapshot 模型

Shell 内部提交给 Core 的快照字段（最终以 UniFFI 绑定为准）：

* `representations`：每个表示的 `mime`、大小、本地暂存/文件引用或数据面句柄；`text/plain`、`text/html`、`image/*`、文件列表子文件等。
* `kind`：`text` / `rich_text` / `image` / `file_list`（由多表示组合判定；一个系统复制事件只生成一个 Item）。
* `preview_text`（截断）、图片尺寸或文件名摘要（用于 UI 与超限提示；Core 可重新生成）。
* `captured_at_utc`、来源进程/窗口信息（可选、仅诊断；遵循隐私最小化）。
* `fingerprint`：Shell 生成的短期回环抑制令牌（不是业务去重依据；Core 使用自己的内容哈希与策略去重）。
* 文件列表：仅传相对/源文件路径与元数据，不传文件内容；源路径的删除/移动风险由 Core 校验，Shell 不复制用户文件到 Profile。

### 5.3.4 采集与提交链路（零拷贝）

推荐链路：

1. 系统剪贴板变化 → 若命中自写抑制窗口则本地丢弃，不提交。
2. **隐私标记前置检查（必选）**：检查系统剪贴板是否包含 Windows 标准敏感内容标记——`ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory`（值为 `0`）或 `Clipboard Viewer Ignore`。命中任意一项则**立即丢弃，永不提交 Core、永不记录内容日志**（仅记脱敏 Debug 计数）。
3. `ClipboardAdapter` 读取所有可用格式（在后台线程）；大载荷转为受控临时文件或保留源文件路径；文本/小图可保留内存。
4. 调用数据面（严格遵守**先数据面拿 `CbBlobReceipt` → 再控制面提交 `ingest_clipboard_meta`**）：文本/大文本用 `cb_data_ingest_bytes` 或 `cb_data_ingest_file`；图片用 `cb_data_ingest_file`/`cb_data_ingest_bytes`；文件列表逐文件用 `cb_data_ingest_file`；取得 `CbBlobReceipt { lease_id, blake3, size_bytes, durable }`。
5. 调用 `ingest_clipboard_meta(ClipboardMeta { ..., acknowledge_over_soft: false })`：
   * 成功（`Ok(IngestOutcome)`）：Core 在单事务内建立条目、消费摄入租约并广播 `ItemAdded`；
   * 超软限（`Err(CoreError::SoftLimitExceeded)`）：保留摄入租约（≤30s TTL）进入待决确认，弹出非阻塞确认提示（继续提交 / 取消），不阻塞监听线程；
   * 其他拒绝（`TooLarge` / `PolicyDenied` / `InvalidArgument` 等）：按 `core_error_code` 映射本地化文案并立即释放全部租约。
6. 用户点击“继续提交”后，若租约仍在有效期内直接以 `acknowledge_over_soft: true` 重调 `ingest_clipboard_meta`（若 30s 租约已过期则对同一本地快照重走步骤 4 获取新 `CbBlobReceipt` 后再提交）；用户取消或超时则立即调用 `cb_data_release_lease` 释放全部租约。
7. 任何失败/取消路径都释放数据面租约并删除 Shell 临时文件；不把句柄交给 UI 长期持有。

约束：

* `SoftLimitExceeded` 确认队列串行呈现，同一时间至多一个主确认；超时按取消处理并释放租约。新快照仍可提交 Core，由 Core 的节流/去重决定，不得阻塞剪贴板监听。
* `ClipboardAdapter` 只发起 UI 请求，不把确认结果写入本地策略副本。
* 自写回环抑制在步骤 1 发生；即使抑制失效，Core 仍可判重。

### 5.3.5 多表示格式与系统剪贴板映射

| 类别 | 捕获格式（示例） | Core 表示 | 写入系统剪贴板 |
|---|---|---|---|
| Text | Unicode 文本 | `text/plain` | `CF_UNICODETEXT` |
| RichText | HTML Clipboard Format（`Version:0.9` UTF-8 字节偏移头）+ Unicode 文本 | `text/html` + `text/plain` | 标准 `CF_HTML`（合法 `StartHTML`/`EndHTML`/`StartFragment`/`EndFragment` 偏移头）+ `CF_UNICODETEXT`（同一事务，确保纯文本回退） |
| Image | `PNG` / `CF_DIBV5` / `CF_DIB` 等可用位图格式 | `image/png`（以及 Core 支持的等价表示） | 同一事务同时写入注册格式 `PNG`（保留透明通道）+ `CF_DIBV5`/`CF_DIB`（兼容老应用） |
| FileList | `CF_HDROP` 文件/文件夹列表 | 文件列表 + 子文件表示 | `CF_HDROP`；文件名/目录结构来自 Core 受控物化视图 |

规则：

* 同一次系统复制若同时包含文本与 HTML，生成一个 `rich_text` 条目，而不是两条历史；图片与文件同理。
* 不支持的格式组合由 Core 裁决为 `Unsupported`；Shell 可记录诊断日志，但不自行丢弃为“未知”。
* 图片解码/缩放/转码由适配器在后台完成；列表只显示 Core 提供的缩略图引用，Shell 不在 UI 线程解码大图。
* 文件列表写入使用 Core 物化到 `exports/` 的受控路径（保留 `rel_name`）；不得把 `blobs/` 的哈希文件名直接暴露给用户或目标应用。
* 写系统剪贴板失败（打开失败/占用）时：短退避重试，总时长不超过 2 秒；仍失败则非阻塞提示并提供重试。失败不得触发重新下载或重复 ingest。
* **两类租约生命周期必须严格区分**：
  * **`cb_data_*` 读租约（Text / RichText / Image）**：字节拷入系统剪贴板后，数据已归 Windows 剪贴板内存所有，Shell 必须在 `finally` 中**立即**调用 `cb_data_release_lease` 释放，不得留存；
  * **`ExportLease`（`file_list` 的 `CF_HDROP`）**：剪贴板仅存放文件路径引用，Shell 通过 `ClipboardHold` 持有 `ExportLease` 直至**下一次剪贴板序列号变化（被其他内容覆盖）或应用退出**，随后立即调用 `release_export` 释放受控导出目录。失败/取消时均立即释放。

### 5.3.6 去重、节流与自写回环抑制

* **业务去重窗口**：同内容指纹在窗口内重复出现由 Core 判定 `Duplicate` 并拒绝入库；窗口值是 Core 策略，Shell 不缓存/不比对该规则。
* **节流**：剪贴板高频变化（例如 1 秒多次）由 Core 做合并/降采样；Shell 只做 UI 确认队列与事件合并，不丢关键提交。
* **回环抑制**（唯一在 `ClipboardAdapter` 内）：
  * 写入前登记 `lastWrite` 指纹令牌与时间；写入失败立即回滚登记；
  * 监听侧在短窗口内命中该令牌 → 本地丢弃，不提交 ingest；
  * 全部写入（包括 QuickPaste、Home/History 复制、日志/诊断/票据内部复制）都登记；内部复制标记为“不产生新条目”；
  * 抑制窗口短且不承担安全职责；Core 自己仍做内容去重。
* **Shell 显式读取**（如从剪贴板导入票据）不得登记为采集，不产生条目；若需要，使用“非采集读取”标志。

### 5.3.7 策略与 UX 确认（单向数据流）

* 业务策略全部在 Core `profile_policy`：采集/共享开关、Text/Image/Files 软硬限额（`soft_*` 设为 `0` 表示跳过软限额确认）、设备规则、网络策略、GC 配额、自动信任策略。
* Core 的摄入反馈模型：无独立裁决枚举——正常直接返回 `Ok(IngestOutcome)`；超过软限额且未确认返回 `CoreError::SoftLimitExceeded`；超过硬限额或采集关闭分别返回 `CoreError::TooLarge` / `CoreError::PolicyDenied`。所有错误文案通过 `core_error_code(&err)` 映射到壳侧本地化资源。
* Shell 的超软限 UX 确认：
  * 展示内容类型、大小、预览摘要与当前软限额；
  * 提供“继续保存并同步”（`acknowledge_over_soft = true`）与“取消”（释放租约）两项明确动作；若用户希望以后不再询问同类大小，可引导跳转 Settings 调整 `limits.soft_*` 并通过 `update_policy` 持久化；
  * 提示不阻塞消息线程；确认弹窗串行；后台/托盘场景下仍明确展示，不静默放行。
* **禁止** Shell 通过本地设置保存 limits/开关副本，或自行替代 Core 做限额裁决。
* 采集关闭时（Core `PolicyUpdated` 驱动）：`ClipboardAdapter` 停止上报；共享关闭时：Shell 仅渲染状态，Core 负责不广播/不接收；不建立本地“影子开关”。
* 失败与超限必须可诊断：Shell 记录非敏感原因、条目 ID 与策略事件；不记录正文。

### 5.3.8 OLE 延迟渲染（预留）

* 当前**不启用**延迟渲染正式粘贴；`ClipboardAdapter` 只写入已就绪内容的完整系统剪贴板数据，不写入“远端未就绪内容”的占位符。
* 保留扩展接缝：适配器内部预留“延迟渲染提供者”抽象，未来可在目标应用执行 `Ctrl+V` 时再经 Core 的 `ensure_representation_ready`/数据面获取内容。
* 实现时的硬约束：仍只能通过 `ClipboardAdapter`；必须管理 Core 租约的生命周期（粘贴时有效，剪贴板变化/退出时释放）；不得把大内容经控制面传递；不得在 OLE 回调里阻塞 UI 线程；失败/超时不得让目标应用拿到空内容或半成品。
* 是否启用、具体格式与兼容性验证必须在独立里程碑评估；当前不作为交付验收项。

### 5.3.9 验收与测试

* 文本、RichText（HTML+纯文本）、图片、文件列表分别可捕获并生成单一正确条目；多格式不拆条。
* 大文本/大图/文件列表不经过控制面 JSON/Base64；数据面句柄与租约在所有成功/失败/取消路径释放。
* 超软限时 Core 返回 `CoreError::SoftLimitExceeded`，Shell 展示确认弹窗：用户确认后以 `acknowledge_over_soft = true` 重提交并成功入库；取消或超时释放全部摄入租约且不落库。
* 自写回环：Shell 写入后监听不再生成新条目；内部复制（日志/诊断/票据）不生成条目。
* 采集关闭/开启由 `PolicyUpdated` 驱动；Shell 无独立开关副本；关闭期间不提交新元数据。
* 写剪贴板被占用：重试总时长 ≤2 秒，失败非阻塞提示，且不重新下载。
* 连续高频复制：UI 不冻结，事件队列不爆，关键裁决不丢。

---

## 5.4 读取内容与写入系统剪贴板

### 5.4.1 目标与约束

本节定义 Home、History、QuickPaste 共用的“按需获取内容 → 写入系统剪贴板”链路。约束：

* Shell 不解析网络协议、不做去重、限额或缓存一致性判断。
* 内容模型遵循 `Item → Representations/Files → Blobs`（`BLAKE3 + bao-tree` 校验由 Core 负责）；Shell 只通过 Core 的强类型查询与数据面读取。
* 写入系统的输入必须是 Core 就绪的表示/文件租约；只能经 `ClipboardAdapter` 写入，且不得写入占位数据或非 Core 管理的外部路径。
* 大内容不得经控制面；UI 线程不阻塞；不轮询。

### 5.4.2 Shell 内容状态模型

`ContentStore` 对每个 `(item_id, rep_index)` 维护以下 Shell 会话状态：

* **MetaOnly**：仅持有元数据；内容尚未请求。UI 上对应 `NeedsDownload`。
* **Fetching**：已调用 `ensure_representation_ready` 且 `already_ready == false`，持有 `fetch_id`；等待 `RepresentationReady`/`FetchFailed`。显示进度与取消。
* **Ready**：内容在本机可用，可经租约写入系统剪贴板。
* **Failed**：拉取失败；显示短错误摘要，允许重试（再次选择/Copy）。

规则：

* 该状态只存在于 Shell，不写回 Core；页面不得起额外状态名。
* 同一 `fetch_id` 的结果只影响其请求的表示；过期/取消后到达的结果不得把条目标记为 Ready 或触发写剪贴板。
* 条目级展示状态由表示状态汇总（任一所需表示未 Ready 时按 NeedsDownload/Fetching 展示），由 `ContentStore` 统一计算。

### 5.4.3 触发正文读取的时机

1. 用户在 UI 中选中/确认某条内容（Home 卡片提交、History 双击/Copy、QuickPaste Enter）。
2. 用户即将执行粘贴、保存、导出等需要正文的动作。
3. Core 推送远端条目元数据时：仅进入 MetaOnly，**不自动拉取正文**。Shell 可以按宿主 UX 偏好“小文本自动拉取”主动发起；小文本阈值属于 Core 策略，是否自动拉取属于 Shell UX，触发点仍由 Shell 控制。

### 5.4.4 读取流程（`ensure_representation_ready` → `RepresentationReady`）

1. 根据条目的表示列表与目标粘贴格式，确定需要就绪的表示集合：
   * 纯文本：`text/plain`；
   * 富文本：`text/plain` 与 `text/html`；
   * 图片：可用的图像表示；
   * 文件列表：所需子文件/表示。
2. 对每个尚未 Ready 的表示调用 `ensure_representation_ready(FetchRequest { item_id, rep_index })`，取得 `FetchHandle { fetch_id, already_ready, .. }`：
   * 若 `already_ready == true`：直接视为 Ready 短路进入步骤 4 打开租约（Core 不保证再发 `RepresentationReady` 事件）；
   * 若 `already_ready == false`：将其置为 Fetching，等待恰好一个匹配 `fetch_id` 的终态事件。Core 可合并/复用同一传输。
3. Shell 不阻塞 UI、不轮询、不假定同步完成；等待类型化 `RepresentationReady`/`FetchFailed`。
4. 收到完成事件时校验 `fetch_id`、`item_id` 与当前请求；成功后置 Ready，并按 5.4.5 打开租约；失败则置 Failed 并展示错误摘要。
5. 如果用户切换到另一个选中项或在 Fetching 中取消：调用 `cancel_fetch(fetch_id)`（幂等）并取消等待；旧完成结果必须忽略。如果取消在 Core 侧尚未生效，后台可能完成，但 Shell 不得写错内容。
6. 不提供下载进度轮询；进度以 Core 的类型化进度/状态事件驱动。

### 5.4.5 数据面租约与读取

* 就绪后通过 `cb_data_open_blob_path(instance_id, blake3, flags)` 打开只读路径与租约（缩略图使用 `CB_DATA_OPEN_PREVIEW`）；`file_list` 通过 `materialize_item_export(item_id)` 物化至受控 `exports/<export_id>/` 并由 `ClipboardHold` 持有至被覆盖或退出时调用 `release_export`。
* 文本/需要格式转换的内容通过 `cb_data_read_slice` 读取 Core 拥有的 `CbSlice` 并拷贝到系统剪贴板缓冲。不得读入控制面或 JSON/Base64；不得直接从 `blobs/` 拼路径。
* 写入系统剪贴板成功后释放租约；失败/取消/页面销毁也必须在 `finally` 路径释放。
* 租约路径在 Shell 生命周期内不得作为业务标识持久化、写日志或写入诊断；释放后不得再使用其路径或缓冲区。
* 图片/文件的系统剪贴板写入优先使用租约路径直接读取（本进程 I/O，不跨 FFI 复制）；文本仍必须通过数据面读取后写入系统剪贴板。

### 5.4.6 写入系统剪贴板（唯一经 ClipboardAdapter）

当所需内容 Ready（或按 Core 返回的可用表示降级）后，由 `ClipboardAdapter` 写入：

* **text**：`CF_UNICODETEXT`，内容来自 `text/plain` 表示。
* **rich_text**：`CF_HTML` + `CF_UNICODETEXT` 同一剪贴板事务写入；不要把 HTML 作为唯一格式。
* **image**：按系统格式写入位图/PNG；大图解码/转换在后台。
* **file_list**：`CF_HDROP` 指向 Core 物化的文件/目录；文件名与相对结构来自 Core，不让用户看到哈希名。
* **多表示**：同一 Item 的表示尽量一次事务写入；若部分表示不可用，写入 Core 当前可用的主表示并在 UI 标明降级；不得写入占位数据。
* 写入失败处理：短退避重试（总时长 ≤2 秒）→ 仍失败显示非阻塞“剪贴板被占用/无法写入”提示并允许重试；不得重新下载内容，不得自动重建条目。
* 自写回环抑制按 5.3.6 执行；所有写入（包括内部复制）统一由适配器登记。
* Shell 不得写入：未 Ready 的任何表示；非 Core 管理的路径；远端来源路径；自行构造的对象。

### 5.4.7 与 Home / History / QuickPaste 的关系

* 三者共享 `ApplySelectedToClipboard` 命令与 5.4.4/5.4.6 的链路；QuickPaste 只负责“选择与触发”，不拥有独立内容缓存或拉取实现。
* Home 的选中即写、History 的 Copy/双击、QuickPaste 的 Enter 必须最终调用同一命令实现。
* 页面关闭不取消正在进行的 Core 传输（除非用户显式取消），但页面必须忽略已过期 UI 更新；应用退出由 Core 关闭流程处理。

### 5.4.8 验收

* 文本/富文本/图片/文件列表从 Ready 写入成功；富文本包含纯文本回退；文件列表可粘贴为真实文件。
* NeedsDownload → Fetching（进度）→ Ready；可取消；取消或切换选中后不会把旧内容写入剪贴板。
* 大内容不经过控制面；租约在所有路径释放；无 UI 线程图像解码/哈希/IO。
* 写入失败总重试不超过 2 秒、提示非阻塞、不重新下载。
* Home/History/QuickPaste 行为一致，不出现三套实现。

---

## 5.5 QuickPaste 呼出小窗

### 5.5.1 目标

提供一个可通过全局热键呼出的顶层小窗（类似 Win+V），支持键盘优先的历史选择与粘贴；对大内容按 Lazy Fetch 拉取并展示进度，可取消。QuickPaste 不拥有独立数据流或内容缓存。

### 5.5.2 呼出、关闭与键盘

* **热键**：默认 `Alt+V`（用户可在设置中修改，避开 `Ctrl+Shift+V` 与浏览器/IDE/终端纯文本粘贴的高频冲突）；行为为 Toggle。
* **关闭触发**：`Esc`；失去焦点（Deactivated）；点击窗外；粘贴成功后可配置自动关闭（默认开启）。
* **键盘**：
  * `↑`/`↓`：选择条目；
  * `Enter`：执行 `ApplySelectedToClipboard` 并按“自动粘贴”链路（默认：写剪贴板 → 隐藏小窗 → 恢复原前台窗口 → 模拟 `Ctrl+V` 直接粘贴）；
  * `Shift+Enter`：仅执行 `ApplySelectedToClipboard` 写入系统剪贴板，不模拟 `Ctrl+V`；
  * `Ctrl+F`：聚焦搜索框；
  * `Tab`：在搜索框与列表间切换焦点；
  * 可扩展的快捷动作（如置顶/删除右键菜单）不得与上述冲突。
* 打开时焦点应在搜索框或列表（按宿主偏好），键盘可完成全流程。

### 5.5.3 窗口行为与样式

* **预创建常驻隐藏窗口**：应用进入 `Ready` 后预创建一个隐藏的 WinUI 3 `Window`（避免呼出时承受 150–300 ms XAML 首建开销），并设 `WS_EX_TOOLWINDOW` 确保不进入任务栏与 Alt-Tab；无标题栏、圆角/阴影符合现代 Windows。
* 显示时置顶（Topmost），隐藏时释放置顶；不得强抢全屏应用焦点到不可用状态。
* **多显示器与跨 DPI 定位**：优先尝试获取当前焦点线程的文本插入符（caret）屏幕坐标，不可用时回退至鼠标光标坐标；计算所在显示器工作区与真实缩放比（`GetDpiForMonitor`），钳制窗口在工作区内避免遮挡光标与任务栏，先完成目标显示器缩放对齐再显示，防止跨屏首次呼出闪烁或缩放错位。
* **焦点记录与恢复**：呼出前记录原前台窗口句柄 `HWND`（及进程完整性级别摘要用于 UIPI 判断）；隐藏后调用 `SetForegroundWindow` 尽力恢复原前台；失败不阻塞。
* 不创建独立 Core、不启动独立日志层、不新增任务。

### 5.5.4 数据源与搜索

* 打开瞬间：使用 `HistoryStore` 中最近 N 条（建议 50）立即渲染，避免首帧等待；后台用 `list_history` 补页/对账。
* 搜索：
  * 输入变化后防抖（建议 200 ms）；
  * 调用 `search_history`，不本地过滤/重排；搜索结果遵循 Core 排序；
  * 搜索态只显示查询结果；清空搜索回到 Store/最近列表；
  * 新请求到来时取消旧请求（`CancellationToken` + 请求代次），丢弃过期结果；
  * 查询中显示轻量加载态；无结果/失败有明确文案。
* 列表虚拟化，滚动不卡顿；状态徽标（Ready / NeedsDownload / Fetching / Failed）与缩略图占位由 Store 提供。
* 置顶条目显示置顶标识；其排序/过滤与 History 一致，由 Core 查询结果决定。

### 5.5.5 粘贴链路

不得独立实现，复用 5.4：

* Ready → `ClipboardAdapter` 写入；成功后按设置自动隐藏并恢复原前台窗口：
  * `Enter` 且启用了“自动粘贴”（默认开启）：校验原前台窗口仍存在、仍可聚焦且未受 UIPI 提权拦截 → 恢复焦点后通过 `SendInput` 发送 `Ctrl+V`；
  * `Shift+Enter`、关闭了自动粘贴、或目标窗口为高权限（UIPI 无法发键）：仅写系统剪贴板并提示非阻塞 Toast“已复制到剪贴板，请按 Ctrl+V”。
* NeedsDownload：
  1. 调用 `ensure_representation_ready` 获得 `fetch_id`；
  2. 进入 Fetching，显示进度与取消按钮；
  3. 若 `FetchHandle.already_ready == false`，等待 `RepresentationReady`（校验 `fetch_id`）→ 写入剪贴板；
  4. **自动粘贴安全阈值**：若本次拉取耗时 **≤ 800 ms** 且小窗未被关闭、原前台窗口未切换，则走上述自动粘贴；若耗时 **> 800 ms** 或用户已切换前台窗口，**严禁**盲目向未知窗口发送 `Ctrl+V`，改为仅写入系统剪贴板并弹出非阻塞 Toast“内容已就绪，请按 Ctrl+V”；
  5. 失败 → Failed，显示原因，允许再次 Enter/重试。
* 取消：调用 `cancel_fetch(fetch_id)`；UI 回到 NeedsDownload 或标记本次取消；不得把取消当成失败下载。
* 写入系统剪贴板失败（占用/冲突）：按 5.4.6 重试并提示；不额外弹窗阻塞键盘输入；不得触发重新下载。
* 写入成功后是否自动关闭由 Shell 宿主偏好决定（默认关闭）；关闭后恢复前台。
* 关闭小窗不得取消尚未完成的 Core 内容拉取，除非用户显式取消；重新打开可继续显示状态。

### 5.5.6 窗口 UI 结构

三块区域：

* **顶部**：SearchBox + 小型状态指示（在线设备数、采集是否暂停、当前 Core 状态摘要——均来自 Stores，不显示业务日志）。
* **中部**：历史列表（类型图标、预览、来源设备、时间、置顶标识、状态徽标、进度条）。
* **底部**：提示行（快捷键帮助、错误提示、拉取进度、取消按钮）。

### 5.5.7 验收

* 热键稳定呼出/隐藏；失焦自动隐藏；不进入任务栏；多显示器定位正确。
* 至少 500 条列表滚动不卡顿；搜索可用；搜索态与最近列表切换正确。
* Ready 与 NeedsDownload 两类粘贴成功；大内容显示进度并可取消；取消/竞态不写错内容。
* 写回剪贴板不产生重复 ingest；写失败重试与提示符合 5.4.6。
* 关闭后焦点恢复“尽力而为”，失败不阻塞。

---

## 5.6 独立日志层（`cb_log_store` + Core 日志流 + Monaco）

### 5.6.1 目标与归属

* **Core 只输出日志流**：通过单一的 `LogSinkCallback` 推送有界批量结构化日志（时间戳、级别、模块、trace_id、结构化字段）；Core 不持有 `logs.db` 查询/统计/删除面，也不向 Shell 暴露日志 API。
* **独立日志层**：Windows 通过单原生库 `cb_core_ffi.dll` 导出的独立 `cb_log_store` UniFFI namespace（独立 `logs.db`），由 Shell 的 `LogStoreBridge` 承载；负责落盘、查询、tail、过滤、删除、统计与 CSV。`cb_log_store` 与 `cb_core` 在 Rust 侧零 Cargo 耦合。
* **合并流**：Core 日志流 + C# `ILogger` + 启动前暂存日志进入同一日志写入管道，由日志层单写者分配统一单调 `log_id`。
* 保留 [ADR-007](<docs/adr/007-windows-live-log-view.md>)、[ADR-008](<docs/adr/008-windows-log-document-selection.md>)、[ADR-009](<docs/adr/009-windows-log-monaco-host.md>)、[ADR-010](<docs/adr/010-windows-logs-page-residency.md>) 的离线 Monaco 主视图、连续选区、会话内常驻与 5 分钟空闲回收体验，并继续以 [Windows 日志说明](<docs/windows-logging.md>) 的交互细节为产品基线。

### 5.6.2 日志记录模型与统一 `log_id`

每条记录至少含：

* `log_id`（日志层单写者分配的单调递增整数；删除/清空后不复用）；
* `ts_utc`；
* `level`（统一 5 级 `LogLevel`：`Trace` / `Debug` / `Info` / `Warn` / `Error`；C# `ILogger` 的 `LogLevel.Critical` 映射为 `Error` 并在 `fields_json` 中附加 `{"severity":"critical"}`）；
* `component`（Core / Shell）；
* `category`（稳定前缀，如 `Shell.Tray`、`Shell.Clipboard`、`Core.Net`、`Core.Task`）；
* `message`；
* `exception`（可空）；
* `trace_id`（可空；用于关联 Core/Shell）；
* `fields`（结构化键值：`item_id`、`endpoint_id`、`task_id`、`fetch_id`、窗口状态等；可空）。

要求：

* Core 日志的 `message` 恒为中性技术英文，结构化字段与 `trace_id` 由 Core 生成；Shell 不翻译/改写 Core 日志内容，只做通道合流与分配 `log_id`。
* 级别、消息、异常在入队时物化；不得保留对原生/临时对象的引用。
* `log_id` 是日志页分页与 tail 的唯一游标；不依赖时间排序/offset 分页。

### 5.6.3 写入与合流路径

* **启动前暂存**：
  * 在 `LogStoreBridge` 就绪前，Shell 的启动日志进入有界内存缓冲（可搭配降级文件）；每个条目保留顺序；
  * 日志层就绪后先按原顺序刷入缓冲，再接入实时 Core/Shell 流；
  * 启动缓冲溢出时只允许丢弃 Trace/Debug 并记录丢失计数；不得丢弃启动错误与安全相关错误。
* **Core 日志**：`LogSinkCallback` 在 Core 回调线程上只做有界批量接收与字段拷贝，立即入队；不得落盘、不得等 UI、不得调用 Core。
* **Shell 日志**：`ILoggerProvider` 物化消息与异常后入同一队列；Shell 的日志最小级别是宿主过滤偏好，不得过滤 Core 日志流。
* **写入管道**：
  * 单写者后台队列（有界）；批量提交到 `cb_log_store`；
  * 满队列时严禁阻塞 Core 回调或业务线程，统一按**先丢 `Trace`/`Debug`、再丢最旧记录**的策略非阻塞丢弃，并将丢失计数通过内部 `Warn` 告警持久化记录；
  * 异步提交后由日志层合并通知（≤200 ms）唤醒 Logs 页 tail；不得在每个回调中同步写库。
* **降级**：
  * `cb_log_store` 打开/写入失败时，Shell 仍能运行；日志进入有界降级文件/内存缓冲，Logs 页显示不可用状态与路径；
  * Core/Shell 日志路径不能阻塞 Core 回调；关闭时按 5.7.6 的顺序刷新。
* 日志层不调用 Core，不访问 `profiles/`；Core 不访问 `log_dir`。

### 5.6.4 查询、tail、过滤、删除、统计与 CSV

全部能力由独立日志层提供，Logs 页只调用 `LogStoreBridge`（不经过 Core）：

* 时间范围 `start/end`。
* 最小级别 `level_min`。
* 关键字（对 message/category/exception 的统一语义）。
* 分页：按 `log_id` 游标（keyset），不使用 offset；初始窗口与容量见 5.6.5。
* tail：`after_id` 增量追加；删除后的旧记录不得复活；新写入继续单调递增。
* 删除：按保留期删除 `delete_before(now - retention)`；对选中记录的删除必须在确认前捕获真实 `log_id`，删除后已加载窗口立即移除且不再出现。
* 统计：总条数、磁盘占用（由日志层提供）；删除/清理后统计正确。
* CSV：导出当前查询/可见窗口结果（包含来源字段、5 级稳定级别、Shell 当前语言消息与 Core 中性技术英文原文），**不是数据库全量导出**；结构列名与稳定级别值保持程序可读。
* 从状态条/错误提示跳转 Logs 时，可预填时间范围（如最近 10 分钟）。

### 5.6.5 离线 Monaco 主视图与会话内常驻

沿用 ADR-009/010 的成熟体验并改为消费独立日志层：

* 使用随包的离线 Monaco 只读编辑器作为唯一主视图；不加载 CDN/localhost，不从外网取资源，不引入 HTML/JSON/TypeScript 语言服务；运行时不依赖 Node/npm；只使用已安装的 WebView2 Runtime，不静默安装/下载。
* C# 拥有记录、ID、筛选、语言、详情、CSV、删除与剪贴板；WebView 不查询存储、不持有数据库句柄、不操作日志文件；页面只接收有界显示投影与增量。
* 单编辑器、单连续日志区；保留详情区（`≤ 页面高度 25%`，上限 220 DIP）；保留原生工具栏；不维护快照/备用列表两套产品路径。
* 数据窗口：初始最多 500 条；内存窗口上限 5,000 条；后台按批次追上；单行最多 1,024 UTF-16；不重放的无界积压；不使用逐行动画。
* 文本模型用 LF、UTF-16 偏移；最后一条无额外分隔符；跨批次头裁/尾增用版本化、有界增量；维持一批在途，只有 `applied` 后推进映射；失败/超时按最近可用投影恢复。
* 选中/拖拽期间冻结实时提交；禁止用通用 RPC/host object/公开文件句柄/远程脚本；复制动作由 C# 生成/校验后经 `ClipboardAdapter` 以内部写入（不回环）完成；页面不得直接调用浏览器剪贴板。
* 常驻与回收：
  * 模块化要求（对齐 5.0.7）：Logs 页不得堆叠为巨型单文件，拆分为 `LogStoreBridge`、`LogQueryController`、`LogDocumentProjection`、`MonacoBridgeHost`、`MonacoResidencyController`、`LogsViewModel`，单文件严守 ≤500 行目标（硬上限 ≤600 行）；
  * `LogsPage` 使用页面缓存（`NavigationCacheMode=Required`），会话内保持单页面/单 ViewModel；离开=挂起，不销毁 WebView2/Monaco；返回=恢复并做一次增量；
  * 页面不可见（导航离开、窗口隐藏/最小化）时停止 tail 读取与发布，并作废在途请求；**零 Core 查询**；
  * 不可见超过 5 分钟释放 WebView2（页面/VM 保留）；再次进入按需重建（约 0.6–0.8 s）；设置里关闭“日志页”时隐藏导航项、拒绝导航并释放 WebView2；
  * `EnableLogsPage` 默认开启；改变后立即影响导航与读取；
  * 窗口恢复且日志页仍为当前页时，先按需重建宿主，再做增量。
* 不采用固定 1 秒轮询 Core；日志 tail 由日志层合并通知驱动。若通知丢失，可由下一次显式进入/恢复时做一次有界对账。
* 5,000 条窗口与渲染性能门槛沿用 ADR-009 的验收（C#/Monaco 提交与可见延迟预算），并额外保证隐藏时零日志层查询。

### 5.6.6 保留期与清理

* 设置项 `LogRetentionDays` 由 Shell 宿主偏好保存；执行由日志层负责。
* 执行时机：应用启动后一次；之后每日一次（或按日志层策略）。
* 清理只作用于 `log_dir`；不得影响 `profiles/`、`exports/`、传输目标目录或宿主偏好。清理失败不影响应用运行，在 Logs 页/诊断中提示。
* 删除单个选中记录同样仅作用于日志层。

### 5.6.7 验收

* Core `LogSinkCallback`、Shell `ILogger` 与启动前暂存日志进入同一 `logs.db`，`log_id` 单调；可按 `component` 区分来源。
* 高日志量（例如 200 条/秒、5,000 条窗口）不冻结 UI；不出现 Core 日志查询/轮询。
* tail、过滤、时间范围、删除、统计、CSV 结果正确；删除后不复活；CSV 为当前可见窗口。
* 日志页隐藏/最小化期间零日志读取、零发布；5 分钟释放 WebView2；重新进入可恢复。
* 日志层故障时 Core/UI 仍可运行，降级日志路径可诊断；关闭时日志队列刷新完整。

---

## 5.7 权限、后台留存、热键与退出

### 5.7.1 目标

实现可诊断、可配置、可关闭的系统级运行能力：

* 后台留存（Close-to-tray）；
* 全局热键（可配置、冲突处理）；
* 自动启动（尊重用户与系统禁用）；
* 系统通知（可降级，不成为唯一通道）。

### 5.7.2 系统能力与降级

#### 剪贴板

* 不做运行时权限弹窗假设；以“失败可恢复”为策略：
  * 写入失败（占用）→ 短退避重试 + 明确提示（总时长 ≤2 秒）；
  * 读取失败（瞬时）→ 记录日志（不含内容）+ 延迟重试；
  * 任何失败不得导致重复 ingest 或重新下载。
* 适配器监听启停由 Core 采集策略驱动，见 5.3。

#### 全局热键

* 注册失败/冲突：状态条提示、设置页显示冲突原因、提供改键入口；不得静默失败。
* 重试不对系统造成压力：仅在用户操作/应用启动时尝试；不进行无界快速重试。

#### 系统通知

* 通知可被系统禁用；发送失败或 `Show()` 返回失败/异常时降级为应用内 InfoBar/状态条；关键提示必须在 UI 可见，不得只依赖 Toast。
* 通知激活路由（冷启动与已运行实例共用）：
  * `settings` → 设置页；
  * `devices` → 设备页/信任确认；
  * `transfers` → 传输页/接收确认；
  * 未知 action 静默忽略；不弹 TODO 对话框。
* 通知场景：
  * **网络自愈**：Core 报告网络不可用/已放弃自动重建时提示“网络不可用”，带原因与 `action=settings`；Core 从降级恢复运行时提示“网络已恢复”；首次启动进入 Running 不提示；同一轮降级只发一次；
  * **自动信任新设备**：`AutoTrustSameAccount` 生效时发“新设备已加入”，可跳转设备页撤销；不得静默加入而不告知；
  * **传输**：手动接收策略下的新任务请求需显式确认（前台对话框优先；后台用通知提醒打开）；任务完成可用通知并提供“打开目标目录”；均为非唯一通道。
* 通知激活导致的页面跳转/确认窗口不得在 Core 未就绪时触发错误操作。

### 5.7.3 后台留存（Close-to-tray）

* 设置：`CloseBehavior` = `MinimizeToTray`（默认）/ `ExitApp`；`ShowFirstCloseHint`。
* 点击窗口关闭（X）：
  * `MinimizeToTray`：取消关闭 → 隐藏主窗口 → 保持进程与托盘；核心继续工作；
  * `ExitApp`：走统一退出（5.7.6）。
* 托盘：
  * 单击可配置为显示/隐藏主窗口（默认显示）；双击显示主窗口（可选）；
  * 菜单：打开主窗口、QuickPaste、状态摘要、暂停/恢复采集（Core 命令）、暂停/恢复共享（Core 命令）、设置、退出；
  * “退出”始终可见且必须明确终止进程。
* 首次 Close-to-tray 必须提示发生了什么，并提供“下次直接退出”的设置入口；之后可不再重复提示。
* 托盘图标/提示从 Stores/健康快照更新；不轮询、不加载日志页。

### 5.7.4 自动启动

* 设置：`StartupEnabled`（用户开关）；`StartupState`（Enabled / Disabled / DisabledByUser / NotSupported / Unknown）。
* 唯一机制（Unpackaged）：
  * 安装版（MSI / 用户 EXE）与便携版（便携 ZIP）统一使用 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下的唯一启动项，启动参数附带 `--background`（静默进托盘，见 5.1.2）；
  * 便携版启用自启时同样写入该指针，并在删除/移动便携目录前提示用户先关闭自启；只保留一个启动入口，不重复注册。
* 启用/禁用：
  * 用户打开开关：调用系统机制并读取真实状态；失败显示原因；
  * `DisabledByUser`：提示用户到“启动应用/任务管理器”启用，Shell 不得自动恢复；
  * 用户关闭开关：删除指针/禁用任务，UI 立即反映。
* 不支持的 环境（无权限/无身份/系统策略拒绝）必须显示明确状态而非假装成功。

### 5.7.5 全局热键

* 设置：`HotkeyToggleQuickPaste`（默认 `Alt+V`）、`HotkeyEnabled`。
* 启动或设置变更时尝试注册；失败提示被占用并提供改键；不静默失败。
* 后台留存时热键保持有效；退出时注销；进程异常退出后残留的注册由系统释放，不持久化错误状态。
* 热键是 Shell 宿主偏好，不进入 Core 数据库/跨设备同步。

### 5.7.6 统一退出流程

退出触发：托盘“退出”、主窗口退出按钮（可选）、`CloseBehavior=ExitApp` 时点 X、系统会话结束（尽力执行）。

固定顺序：

1. 进入 `ShuttingDown`，禁用新的业务命令与 UI 操作；关闭 QuickPasteWindow。
2. 停止 `ClipboardAdapter`（停止监听、释放租约、清理自写登记）；不再产生新的 ingest。
3. 注销全局热键；停止托盘菜单触发的业务动作。
4. 停止 UI 可见性采样/计时器与页面级异步读取；事件泵停止向已释放视图提交更新。
5. 调用 `CoreHost.ShutdownAsync()` 并等待完成；**不**在退出前对传输任务调用暂停——Core 自行把非终态任务持久化为 `Queued{reason:"app_restart"}`（用户显式暂停的 `Paused{reason:"user"}` 保持）；等待回调静默闸门生效。
6. 刷新并关闭日志写入：Core `LogSinkCallback` 队列与 Shell `ILogger` 队列都写入日志层；等待日志层刷盘后关闭 `LogStoreBridge`。日志层必须在 Core 停机后仍接收最后一批日志。
7. 释放托盘资源、窗口与原生回调根引用；退出进程。

验收：

* 退出后无后台残留进程；下次启动无“上次未正常关闭”异常；重启后任务自动恢复。
* 退出过程中不再有剪贴板 ingest、热键触发或 Core 回调进入 UI。
* 日志最后一批可写入（除非日志层本身失败）。

### 5.7.7 诊断与可见性

Settings“关于与诊断”只读展示：

* `CoreState`、Core/Shell/绑定版本、活动 Profile 标识；
* `StartupState`、`HotkeyState`、通知可用性、日志层状态；
* `data_root`、`profiles/<profile_id>/`、`log_dir`、`app_data_dir`；
* 便携模式回退提示、最近初始化/回调错误摘要；
* “复制诊断信息”（经 `ClipboardAdapter` 内部写入，不回环、不产生条目）。导出内容按 5.1.9 脱敏。

诊断信息不包含日志正文或剪贴板内容；日志通过 Logs 页/日志层导出另行处理。

### 5.7.8 验收

* Close-to-tray：点 X 后仍可从托盘恢复，剪贴板/热键/传输继续工作；首次提示正确。
* Exit：托盘退出后完全退出；顺序与 5.7.6 相符；无残留进程。
* 自启：开启后重启系统自启；用户禁用后不强行恢复；便携/安装/打包渠道状态正确。
* 热键：冲突提示；改键后恢复注册；退出后注销。
* 通知：系统禁用时关键提示仍可见；网络恢复/自动信任/传输提示符合规则；激活路由正确。

---

## 5.8 UI 规划与页面规格

### 5.8.1 目标

以可实施、可测试、可迭代的方式定义主窗口页面与 QuickPaste，统一信息架构、交互规则、条目状态与命令语义，并与 Stores 数据投影一致。

### 5.8.2 信息架构（IA）

主窗口使用左侧 `NavigationView`：

* Home（主页）
* History（历史）
* Transfers（传输）
* Devices（设备）
* Logs（日志）
* Settings（设置）

QuickPasteWindow 独立于主导航（顶层小窗），共享 Stores 与命令。

### 5.8.3 主页（Home）

#### 5.8.3.1 目标

主页是“剪贴板共享控制台”，提供三类能力，避免与 History/Devices/Settings 重复：

1. 最近元数据横向卡片条：轻量预览浏览、显式触发写剪贴板、置顶、删除/清缓存。
2. 可操作的文字状态：共享策略摘要、本机资源、采集/共享开关、快捷动作。
3. 态势感知：缓存/网络轻量图表与设备连接列表。

主页不展示日志摘要；日志只在 Logs 页面排障。主页不展示业务策略的本地副本。

#### 5.8.3.2 三段式布局

自上而下固定三段（自适应宽度，小屏允许垂直滚动）：

A. 顶部：Recent Items 横向卡片条（核心功能区）
B. 中部：文字状态与操作区
C. 底部：态势区（缓存、网络、设备连接）

#### 5.8.3.3 顶部：Recent Items 横向卡片条

##### 5.8.3.3.1 可见条目与“查看更多历史”

* 默认显示 Core `list_history` 返回的最近 **10** 条；横向列表尾部固定“查看更多历史…”卡片。
* 点击后跳转 History 并定位最新条目（顶部）；Home 不在本地重排/过滤结果。

##### 5.8.3.3.2 卡片信息结构

* **预览**：Text 显示 1–2 行（80–120 字截断）；Image 显示缩略图占位 + 分辨率；FileList 显示首个文件名 + “+N”摘要；RichText 使用文本预览并标注富文本。
* **元信息**：来源设备名、相对时间（悬停显示绝对时间）、大小、置顶标识。
* **状态**：Ready / NeedsDownload / Fetching（含进度）/ Failed（短错误摘要）。
* 缩略图来自 Core 的 `previews/` 受控引用或占位；不在 UI 线程解码 30 MB 原图。

##### 5.8.3.3.3 置顶、删除与仅清缓存

* **置顶（Pin）**：卡片操作调用 `set_item_pinned`；状态以 Core 回推为准；显示置顶徽标。置顶是 Core `clipboard_items.pinned` 的持久化属性，可随同步到其他设备；不是 Shell 会话状态。
* **删除（Delete）**：默认且唯一的“删除”语义为 `delete_item`——全设备同步删除、写入 OpLog Tombstone（Core 保留 30 天防复活窗口）。执行前二次确认，明确告知影响所有设备。**不再提供“仅本机隐藏”第三态**。
* **仅清本机缓存（Evict local cache）**：另设独立操作 `evict_item_local_cache`——释放本机内容缓存/空间、保留元数据与置顶状态、不跨设备删除；条目随后显示 NeedsDownload，可重新拉取。该操作与 Delete 在 UI 上必须使用不同文案与图标。
* 删除操作不被内容拉取阻塞；删除后从当前可见窗口移除，不自动向系统剪贴板写入其他条目。

##### 5.8.3.3.4 浏览与写入分离规则（显式提交）

* **浏览不覆写剪贴板**：在 Home 横向卡片条上通过滚轮、触控板、拖拽滑动或方向键浏览卡片时，**仅切换高亮与预览**，绝不自动写入系统剪贴板（避免随手翻看历史时误覆写当前剪贴板）。
* **显式写入**：点击卡片主操作区、按 `Enter` 或点“复制”按钮，才触发 `ApplySelectedToClipboard(item_id)`（见 5.8.3.3.5）。
* Home 与 History、QuickPaste 保持一致的显式写入心智，条目标记仅保留 Core 的持久化置顶（`Pin`）。

##### 5.8.3.3.5 写剪贴板链路

##### 5.8.3.3.6 写剪贴板链路

统一命令 `ApplySelectedToClipboard(item_id)`，复用 5.4 与 5.8.10.2：

1. 所需表示 Ready：经 `ClipboardAdapter` 写入系统剪贴板。
2. 非 Ready：调用 `ensure_representation_ready`（若 `already_ready == true` 直接短路写入）→ Fetching → 等待 `RepresentationReady`/`FetchFailed` → 写入。
3. 用户切换选中：取消旧 `fetch_id`；只允许当前选中内容写入；旧结果丢弃。
4. 写入失败：按 5.4.6 重试与提示；不重新下载、不自动重试已失败的非占用类错误。
5. 不得在卡片文案或详情中显示“下载进度”以外的业务裁决结果。

##### 5.8.3.3.6 新元数据到达时的行为

* 列表更新：新条目进入最近窗口顶部，但用户正在向右翻看旧卡片时不强制拉回滚动位置；
* **远端同步自动应用至本机剪贴板**：独立于 Home 浏览状态，由 Core 共享策略与宿主偏好“远端小文本自动拉取并应用”共同控制——仅当开启且条目就绪（或命中自动拉取阈值）时写入系统剪贴板，大远端未就绪条目保持 `NeedsDownload`，绝不静默无界下载。若写入失败，显示非阻塞提示。
* 新条目的插入以 Core 顺序/游标为准；Shell 不本地重排；若事件顺序不确定，最终以 `list_history` 对账为准。

#### 5.8.3.4 中部：文字状态与操作区

必要状态（全部来自 Core/Stores）：

* **Sharing**：Outbound/Inbound 允许的设备数（来自 `PeerStore`）；当前 Space 名称（当前仅 `default`）；共享模式说明。
* **Local Resources**：缓存当前大小/配额（`health_snapshot` + `PolicyStore`）、活跃传输数量（`TransferStore`）、活跃内容拉取数量（`ContentStore`，可选）。
* **Toggles**：Clipboard Capture（采集）、Clipboard Sharing（共享）。控件只发 `update_policy` 命令；状态由 `PolicyUpdated` 渲染；不保存本地影子值。Core 不可用时控件禁用。
* 主页不展示日志统计或最近错误；错误/日志入口在状态条/Logs 页。

必要操作：

1. **Pause/Resume Clipboard Capture**：发 Core 策略命令；采集关闭后适配器停止上报；不得由 Shell 直接启停本地开关。
2. **Pause/Resume Clipboard Sharing**：发 Core 策略命令；OFF 时由 Core 不广播、不接收（Shell 不接收远端元数据写入历史）；保持设备发现由 Core 决定；Shell 只渲染状态。
3. **清理可回收缓存**：调用 `trigger_gc`；二次确认；Core 按 GC 配额执行；不影响 `staging/tasks/` 与任务；执行期间显示忙碌态（非阻塞）；完成后刷新健康快照。不得由 Shell 删除目录。
4. **Open QuickPaste**（可选）：等同热键。
5. **共享设备摘要**：只展示摘要与列表；管理入口在 Devices（右键/详情），Home 不提供逐设备按钮。

#### 5.8.3.5 底部：态势区

1. **Cache usage over time**：数据来自 `health_snapshot` 的缓存占用/配额；仅在 Home 可见时按低频（建议 ≥5 s）采样形成当前会话的短窗口；不保存跨重启历史，不做全表聚合。
2. **Network throughput**：使用 `health_snapshot` 的累计收发字节计数（若 Core 提供）计算展示；不推断业务统计；无数据时显示不可用。
3. **设备连接列表**：来自 `PeerStore`；显示设备名、在线/离线/退避状态、是否接受其分享、是否向其分享；右键菜单与 Devices 一致（见 5.8.5.7）。
4. 当前不展示基于历史全表聚合的“24 小时复制活动”图；Core 若未提供轻量计数，Shell 不得自行扫描/统计历史。若未来 Core 提供分桶统计契约，再以新增 UI 呈现。

> 图表只为态势感知，不承担复杂分析；Home 隐藏/最小化时停止采样。若 `health_snapshot` 不提供某字段，显示“不可用”，不得在 Shell 本地拼造。

#### 5.8.3.6 依赖与实现约束

* 主页动作不直接调用原生互操作；全部经 `CoreHost`/Stores/Command 层。
* 写剪贴板链路与 QuickPaste/History 共用 5.4；不得三套实现。
* 高频更新（新元数据持续进入）不得卡顿：只更新最近窗口内必要项；UI 线程仅做最小 diff；统计/缩略图在后台。
* 卡片条实现应使用虚拟化/回收容器（如适用的 `ItemsRepeater`），避免为每条创建重控件。
* 图表采样由可见性门控；Home 不可见时不读 Core。

#### 5.8.3.7 验收

1. 最近 10 条显示正确；“查看更多历史”跳转并定位最新。
2. 浏览/滑动卡片条不自动覆写系统剪贴板；点击/Enter/复制才触发 `ApplySelectedToClipboard`；远端大条目保持 `NeedsDownload` 不静默下载。
3. NeedsDownload 条目触发拉取并显示进度/取消；切换选中不写错内容。
4. 置顶调用 `set_item_pinned` 并经 Core 回推显示；删除调用 `delete_item` 且全设备语义确认；仅清缓存调用 `evict_item_local_cache` 且保留元数据。
5. 浏览与写入语义与 History/QuickPaste 一致，仅在显式操作时写剪贴板。
6. 采集/共享开关只发 Core 命令，状态以 `PolicyUpdated` 为准；无影子开关。
7. 清理可回收缓存调用 `trigger_gc`，有确认与忙碌态，不影响任务。
8. 底部态势数据仅来自 Core 健康快照/Stores；页面隐藏时停止采样，UI 不阻塞。

### 5.8.4 历史页面规格（History）

#### 5.8.4.1 目标

提供全量历史浏览、搜索、精准定位与管理动作；与 Home（最近 10）和 QuickPaste（临时呼出）共享内容状态、命令与 `ClipboardAdapter` 链路。

#### 5.8.4.2 列表展示与虚拟化分页

* 控件：`ListView` + `ItemsStackPanel`，启用 UI 虚拟化；禁止放入 `ScrollViewer`/`StackPanel` 等无限高度容器。
* 数据源实现 `ISupportIncrementalLoading`，滚动到底部自动加载下一页。
* 分页使用 Core 返回的不透明**游标**（keyset），严禁 offset 页码分页，严禁 Shell 解析/构造游标；每页建议 50 条。
* 每页读取须保证一致读快照（Core 负责）；Shell 仅按 Core 返回的 `next_cursor` 连接，不自行排序。
* 列表项只绑定轻量字段（预览、来源、时间、置顶、状态、大小）；正文/大图不进入列表项数据。

#### 5.8.4.3 实时数据流（智能静默插入）

* 新条目事件到达时，遵循 Core 顺序与游标语义：
  * 用户位于顶部（`VerticalOffset ≈ 0`）：新的最近条目自然出现在顶部（`ItemsStackPanel.ItemsUpdatingScrollMode = KeepItemsInView`，集合更新在 UI 线程执行）。
  * 用户正在向下浏览（`VerticalOffset > 0`）：保持视口锚定，新数据不把当前视野“挤走”；如果新条目的 Core 位置无法由事件确定，不盲目插入 index 0，显示“有新条目”提示，回到顶部或刷新时以 `list_history` 重新对账。
  * 搜索态/筛选态：新条目只在满足当前查询时由 Core 的查询结果体现；Shell 不本地过滤全量数据。
* 任何本地增量都不得改变 Core 游标锚点；必要时以一次有界首页对账修正。

#### 5.8.4.4 选中与写剪贴板行为

由 Shell 设置 `HistorySelectionWritesClipboard` 控制：

* `false`（默认）：单击只选中并显示详情，不写剪贴板；通过显式 Copy/双击/按钮写。
* `true`：单击选中即触发 `ApplySelectedToClipboard`；对鼠标滚动/快速点击可加 150 ms 防抖。
* 双击/显式 Copy 始终可用。
* History 不自动跟随新条目写剪贴板；跨页面展示置顶与内容状态时以 Stores 为准。

#### 5.8.4.5 条目操作（Copy / Pin / Delete / Evict）

* **Copy**：`ApplySelectedToClipboard(item_id)`（5.4/5.8.10.2）。
* **Pin/Unpin**：`set_item_pinned`；显示置顶状态；不写剪贴板、不改变选中。
* **Delete**：`delete_item`；全设备同步删除，带 30 天 Tombstone 窗口（Core 内部）；二次确认，文案明确“所有设备”。这是默认删除；不存在“本机隐藏”选项。
* **仅清本机缓存**：`evict_item_local_cache`；保留元数据/置顶，释放本机内容；条目变 NeedsDownload。仅影响本机空间。
* 右键菜单与按钮提供一致动作；操作以 Core 事件回推为最终状态。

#### 5.8.4.6 过滤与搜索（FTS5 有界候选窗口）

过滤/搜索条件全部下传 Core 查询（不拉全量到 Shell 再过滤）：

* 关键字：`search_history`；遵守 Core SQLite FTS5 **有界候选窗口**（`rowid DESC` 候选集后回表过滤，禁止全表 `bm25 + timestamp` 临时排序）；目标：25,000 条历史 p95 ≤150 ms（Core 侧指标，Shell 不额外放大）。
* 类型：`text` / `rich_text` / `image` / `file_list`。
* 置顶：全部 / 仅置顶（由 Core 查询过滤）。
* 来源设备、时间范围。
* 内容缓存状态（Ready/NeedsDownload）是 Shell 会话状态，不作为 Core 全历史查询条件；不得为了“状态过滤”拉全量历史。

交互：

* 输入防抖建议 200 ms；新查询取消旧查询并带代次；过期结果丢弃。
* 搜索态只显示匹配结果；清空后回到历史列表。
* 结果分页同样使用 Core 不透明游标；不本地重排/重算分数。
* 加载中/空/失败有明确状态；搜索不阻塞 UI。

#### 5.8.4.7 验收

1. 全量历史分页加载、滚动不卡顿；游标无重复/漏项；新条目插入不抖动。
2. Copy/Pin/Delete/Evict 与 Home 语义一致；删除为全设备语义；跨页面联动正确。
3. NeedsDownload 条目可拉取、显示进度并写剪贴板；取消正确。
4. 搜索在 25,000 条下有界、p95 ≤150 ms（Core 指标）、UI 不卡顿；防抖与取消正确。
5. 无 offset 分页；列表项不持有正文/大图；无本地影子排序。

### 5.8.5 设备页（Devices）、信任准入与跨网配对

#### 5.8.5.1 目标

Devices 页面负责设备发现、信任准入、跨网首次配对票据与共享规则管理。设备主键为 `endpoint_id`（Ed25519 公钥/`DeviceId`）；信任状态机固定为：

```text
Unknown ──(账号认证 + 信道绑定通过)──► PendingTrust ──(用户确认 / 自动信任策略)──► Trusted
                                          │                                         │
                                        (拒绝)                                    (撤销)
                                          ▼                                         ▼
                                       Revoked ◄────────────────────────────────────┘
```

`Trusted` 之前不得交换任何剪贴板元数据或文件字节；任务消息同样只在 `Trusted` 后处理。

账号认证与信道绑定（RFC 7250 Raw Public Key 双向 TLS 1.3、RFC 5705 EKM、OPAQUE）完全由 Core 完成；Shell 不参与密码学判定，只展示 `PendingTrust`/SAS/信任状态。

#### 5.8.5.2 页面结构

* 顶部：本机身份摘要（当前 Profile、DeviceId/EndpointId 可折叠显示、设备名）、Space（当前 `default`）、信任策略开关、配对票据入口。
* 主体：设备列表（来自 `list_peers`，启动/重连/页面进入时对账，之后由 `PeerUpdated` 增量）。
  * 字段：设备名/本机备注、`endpoint_id`（可折叠）、在线状态（Online/Offline/Backoff）、最后见到时间、信任状态、Share to / Accept from 规则。
  * `PendingTrust` 设备置顶/高亮显示，提示“等待确认”。
  * `Revoked` 显示为已撤销，不参与收发；可等待对端重新发起认证。
* 待确认区域：SAS 首次确认、票据导入结果、接收确认等属于一次性 UI 事件；不写入 Store 业务状态。
* 页面不提供“暂停此设备 1 小时/24 小时”等 Core 未定义的规则；如需，须先由 Core 策略支持。
* 不提供按圈子的管理界面；设备分组统一预留给 Core 的 `space_id`/Space（见 5.8.5.6）。

#### 5.8.5.3 信任准入与 6 位 SAS 首次确认

* `Unknown`：完全陌生设备不在列表常驻；首次通过账号认证与信道绑定后才进入 `PendingTrust`（由 Core 事件/查询返回）。
* `PendingTrust`（`trust_policy = ManualApprove`）：
  * Shell 显示模态确认框：本机设备名、对端设备名/EndpointId 摘要、两端对照的 **6 位安全短码（SAS）**。
  * 用户必须确认对端屏幕上的 6 位码与本机一致；一致才允许点击“批准/信任”；不一致必须“拒绝”。
  * 批准调用 `approve_peer`；拒绝调用 `revoke_peer`（或 Core 提供的拒绝动作；以生成绑定为准）。
  * SAS 由 Core 按本次握手生成/提供，Shell 只显示/比对，不自行计算、不发送到日志、不写入诊断、不通过票据传播。
  * 每个设备仅首次确认一次；后续重连不再弹 SAS（信任已建立），除非撤销后重新配对。
* `Trusted`：允许交换（受 `share_to` / `accept_from` 约束）；显示“已信任”。
* `Revoked`：立即停止数据/任务交换；不会因重连自动恢复；需对端重新发起认证并再次审批。
* 若 `trust_policy = AutoTrustSameAccount`：同账号认证通过后由 Core 自动进入 `Trusted`；Shell 不弹 SAS，但必须发“新设备已加入”强通知（或应用内可见提示），并在 Devices 页可撤销。不得对非同账号自动信任。

#### 5.8.5.4 信任策略与设备规则

* 信任策略（`ManualApprove` / `AutoTrustSameAccount`）：唯一持久化在 Core `profile_policy`；通过 `update_policy` 修改；`PolicyUpdated` 回推；Devices 顶部开关与设置页（若提供摘要）使用同一 Core 状态，不保存本地副本。
* 每设备规则：`share_to`（是否向其分享元数据/内容）、`accept_from`（是否接收其元数据/内容/任务）；通过 `set_peer_policy` 修改；`PeerUpdated` 回推。
  * `accept_from=false` 是硬闸门：Core 不接收/不落库该对端元数据，也不接受其任务；`share_to=false` 时 Core 不向其发送元数据/内容。
  * 主页 Sharing 摘要与 Devices 页必须显示同一 Core 状态。
* 设备显示名/别名：`device_name` 以 Core 为准；可选的“本机备注”仅作为 Shell 显示层偏好（不同步、不参与信任/策略判定、不被用作安全标识），不得覆盖/篡改 Core 设备名。禁止在 Shell 内保存第二份用于业务判定的设备名/规则。

#### 5.8.5.5 跨网首次配对票据（`cb-pair://...`）

* 生成：用户点击“生成配对票据” → `export_pair_ticket` → Core 返回票据字符串。Shell 可：
  * 复制票据（经 `ClipboardAdapter` 以内部写入模式，不回环、不生成条目）；
  * 展示二维码（内容为完整票据字符串；QR 编码由 Shell 本地生成，不使用在线服务；票据超出 QR 容量时只提供复制/粘贴，不截断）；
  * 显示有效期/一次性提示（由 Core 返回，Shell 不自行推断）。
* 导入：`import_pair_ticket` 接收用户粘贴/输入的票据，或从二维码图片文件解析出的字符串；Shell 不解析票据内部结构、不改写、不拼接。若支持摄像头扫码，属于 Shell 本地能力，不得改变 Core 契约。
* 安全语义：
  * 票据仅用于建立首次连接/发现路径（含 Relay、地址、nonce、过期时间等由 Core 管理）；导入后仍须经过账号认证与信道绑定；`ManualApprove` 下仍弹 SAS 确认。
  * 票据不包含口令、`AccountRootKey`、`SpaceKey` 或 `DeviceKey` 私钥；Shell 不将其写入日志/诊断/持久化设置；剪贴板复制使用内部写入，避免被采集为历史条目。
  * 过期/一次性/重放保护由 Core 处理；Shell 显示失败原因，不自行重试无限次。
* 同局域网设备也可由 Core 的 mDNS 发现；票据是跨网/陌生设备首次建连的补充，不是唯一入口。
* 成功配对并审批后，Core 将地址簿持久化；Shell 不维护地址簿副本，只显示在线状态。

#### 5.8.5.6 Space 分组预留

* 当前仅存在默认 Space（`default`）；Devices/Home 显示当前 Space 名称即可，不提供创建/重命名/多空间切换 UI。
* 未来设备分组统一以 Core 的 `space_id` 为边界与密钥隔离单位；Shell 的 UI 扩展只需按 Core 返回的 Space 列表加载/切换，不重构条目模型。
* 不实现任何“圈子/分享圈”独立模型，也不在 Shell 保存分组规则。

#### 5.8.5.7 设备右键菜单与摘要

右键菜单（与 Home 设备列表一致）：

* 切换 **Share to this device**（`share_to`）；
* 切换 **Accept from this device**（`accept_from`）；
* 待确认时：批准/信任（走 SAS 流程）、拒绝/撤销；
* 已信任时：撤销信任（确认）；
* 复制设备信息（名称、`endpoint_id`、最后见到等非敏感摘要；经内部写入，不产生条目）；
* 可选“本机备注”（仅 Shell 显示，不参与信任/规则）。

Home 的 Share Targets 只展示摘要与列表，不提供管理按钮；管理入口在 Devices。

#### 5.8.5.8 验收

1. 设备列表、在线状态、最后见到、信任状态、共享规则实时可见（`PeerUpdated`）；无轮询。
2. `Unknown → PendingTrust → Trusted` 与 `Revoked` 转换正确；`PendingTrust`/`Revoked` 不交换元数据/任务。
3. SAS 弹窗可核对；不一致拒绝；一致批准；SAS 不进日志/诊断。
4. `ManualApprove` 与 `AutoTrustSameAccount` 切换由 Core 生效并回推；自动信任有可见通知且可撤销；非同账号不自动信任。
5. `share_to`/`accept_from` 切换立即生效；Home 摘要一致；Shell 无影子设备规则。
6. 票据生成/复制/二维码、粘贴/导入/二维码图片导入可用；导入不自动信任；票据不写日志/诊断；过期/无效票据提示正确。
7. 无独立圈子/分享圈模型；Space 仅默认展示。

### 5.8.6 传输任务页（Transfers）

#### 5.8.6.1 目标

承载 [ADR-011](<docs/adr/011-directed-transfer-task.md>) 的定向文件传输任务：查看、发送、接收、暂停/恢复/取消、失败重试、断点续传展示与目标目录打开。剪贴板 Lazy Fetch 不进任务调度器，不在此页面显示为任务。

#### 5.8.6.2 页面结构

* 顶栏：发送入口（选择文件/拖拽）、状态/方向/对端过滤、活跃任务统计（来自 `TransferStore`）。
* 任务列表：按 Core 返回顺序/游标分页；每项显示：
  * 方向（发送/接收）、对端设备名、文件总数/已完成、字节进度、6 状态 + `reason`、`retry_count`、失败原因/文件级失败数、目标目录（接收完成任务）。
* 详情/动作：暂停、恢复、取消、失败重试、打开目标目录（仅接收完成且有 Core 提供的目标路径）；不提供本地改目标目录按钮（目标目录由 Core `profile_policy` 决定；接收时快照到任务）。
* 无任务时引导“选择文件发送”或“从设备接收”；发送到离线已信任设备允许排队（显示等待网络/重试）。
* 列表启动/重连时 `list_transfer_tasks` 对账一次，之后仅由 `TaskUpdated`/`TransferProgress` 增量；不轮询。

#### 5.8.6.3 发送流程

1. **多入口发起发送**：
   * 在 Transfers 页选择文件/目录或拖拽到任务区，再选择一个 `Trusted` 目标设备；
   * **快捷拖拽**：支持直接将文件/目录拖拽至主窗口任意位置（自动跳转 Transfers 页并预填待发送文件），或直接拖拽至 Devices/Home 的某台 `Trusted` 设备卡片上（预选该设备并弹出简洁发送确认）；
   * 目标列表只列出 `Trusted` 设备；同账号/跨账号不作为 Shell 本地门禁（仍由 Core 判断）。
2. Shell 将本地文件路径句柄与展示元数据放入 `create_transfer_task`；**不读取/不打包文件字节**，不通过控制面传文件内容。
3. `create_transfer_task` 只做入口校验/入队并返回 `task_id`；Core 在后台流式计算 BLAKE3、落库、调度；任务先显示 `Queued`（`reason="hashing"` 或 Core 返回的等价原因）。
4. 发送到离线设备：任务保持 Queued（等待对端在线），对端上线后由 Core 自动推进；Shell 不手工重试每轮。
5. 目标目录不由此入口指定；发送侧与接收侧都不允许 Shell 任意改写对端路径。
6. 对源文件的读取/哈希/校验由 Core 负责；Shell 不复制用户文件到临时目录后再传。

#### 5.8.6.4 接收流程

* Core 依据 `profile_policy` 的接收策略与 `accept_from` 处理 `TaskOffer`：
  * **手动确认（默认）**：Core 以事件通知待确认任务；Shell 前台显示模态接收框（设备名、文件数、总大小、目标目录、磁盘/配额提示），用户接受/拒绝；分别调用 `control_transfer_task`；后台时以通知提醒，不静默接受。
  * **同账号自动接受**（若 Core 策略启用）：Core 自动接受并进入调度，Shell 仍显示任务与通知；不得在 Shell 本地决定。
* 接收框不显示对端提供的任意路径；只显示 Core 返回的相对文件名/数量/大小摘要。
* 目标目录由 Core 解析 `profile_policy` 并快照到任务；Shell 只展示，不移动文件。
* 磁盘守卫/配额失败由 Core 返回错误码/状态；Shell 展示原因并允许重试/取消。

#### 5.8.6.5 用户可见状态（固定 6 个 + `reason`）

| Core 状态 | 含义 | UI 文案示例 |
|---|---|---|
| `Queued` | 待调度，含等待接受/对端上线/退避/网络恢复/重启恢复/hashing | 排队中；等待接受；校验中；重试等待；等待网络；重启恢复 |
| `Running` | 有文件在传或在校验 | 传输中；校验中（`reason="verifying"`） |
| `Paused` | 用户或策略暂停，或系统挂起 | 已暂停；系统挂起（`reason="system_suspend"`） |
| `Completed` | 全部文件落盘并通过校验 | 已完成 |
| `Failed` | 不可重试或重试耗尽 | 失败（显示 `error_code` 与失败文件数） |
| `Cancelled` | 任一方取消 | 已取消 |

* UI 不得新增第 7 个用户可见状态；中间态用 `reason`/字段表达：`offering`、`awaiting_accept`、`hashing`、`verifying`、`retry_backoff`、`waiting_network`、`app_restart`、`user`、`system_suspend` 等。
* `Running` 到 99% 时显示校验中（以 `reason="verifying"` 为准，不以百分比猜测）。
* 错误码按 Core 提供映射为用户可读原因；保留技术错误码供诊断。文件级失败数可见。
* 只读展示 `retry_count`/`next_attempt_ts`（若已到重试时间，显示等待状态，不本地触发重试）。

#### 5.8.6.6 任务操作

* **发送**：拖拽/选择文件 → 选目标 → `create_transfer_task`；
* **接受/拒绝**：接收弹窗 → `control_transfer_task(accept/reject)`；
* **暂停/继续**：`control_transfer_task(pause/resume)`；用户暂停跨重启保持 `Paused{reason:"user"}`；恢复后回 `Queued`；
* **取消**：`control_transfer_task(cancel)` → 终态 `Cancelled`；
* **失败重试**：`control_transfer_task(retry)`（若 Core 按 ADR-011 提供重试动作）或重新发起；终态由事件决定；
* **打开目标目录**：仅对接收完成且 Core 返回 `destination_root`（`TransferTask` 公开字段）的任务展示；用 Windows 资源管理器打开，不移动/改名文件；
* 清缓存（`trigger_gc`）不影响任务暂存与状态；UI 文案需明确这一点。

#### 5.8.6.7 进度、断点续传与关闭/挂起

* 进度由 `TaskUpdated` 与 `TransferProgress` 驱动；进度事件可合并，UI 按帧更新；字节进度、文件级状态、校验状态可见。若 Core 报告续传/已恢复状态，UI 可显示“续传中/已恢复”等可恢复提示；不存在本地“已下载区间”推断，断点续传由 Core 的 16 KiB 已验组位图负责。
* 网络中断：任务回 `Queued`（等待网络/重试），不是 `Failed`；Shell 不重建任务或清空列表。
* 系统挂起（`SystemSleep`）：Core 处理为 `Paused{reason:"system_suspend"}`；`SystemWake` 后自动回 `Queued`，无需用户点继续；
* 应用退出：非终态任务持久化 `Queued{reason:"app_restart"}`；Shell 不得在退出前主动 Pause；下次启动自动恢复并按位图续传。
* 用户关闭应用/窗口到托盘不改变任务状态（继续运行）；真正退出/系统挂起才按 Core 规则处理。
* 传输完成/失败通知不阻塞任务状态；通知不作为唯一可见通道。
* 托盘/任务栏可展示正在传输的总体进度；隐藏时不得轮询 Core，依赖事件更新。

#### 5.8.6.8 宿主判断与通知

* 若 Shell 提供“计费网络/省电模式下暂停传输”宿主偏好，判断与执行由 Shell 通过 `control_transfer_task(pause/resume)` 完成；不得在本地把任务标成 Paused；恢复时由 Core 事件确认。
* 接收任务完成/失败/需要确认的通知遵循 5.7.2；打开目标目录的通知动作在任务仍可定位时有效。
* 不把剪贴板拉取显示为 Transfers 任务；不把 Transfers 任务显示为剪贴板历史条目。

#### 5.8.6.9 验收

1. 发送：多文件/目录拖拽或选择、选目标、创建成功；哈希在后台；不经过控制面传字节；离线设备可排队。
2. 接收：手动确认接受/拒绝；目标目录来自 Core；无对端路径注入；磁盘/配额错误可解释。
3. 6 状态与 `reason` 映射正确；校验中显示正确；失败/取消/重试终态正确。
4. 暂停/恢复/取消跨重启行为符合 ADR-011：用户暂停保持、系统挂起由宿主恢复、应用退出回 `Queued{app_restart}`；不出现遗留 Running。
5. 断点续传由 Core 位图保证；UI 不显示虚假的“已下载区间”；网络重建后任务回 `Queued` 并自动续传。
6. 打开目标目录只对合法完成任务；清缓存不影响任务暂存；任务不进入剪贴板历史。
7. 不轮询；事件驱动的进度与终态可见；通知/托盘不破坏状态。

### 5.8.7 设置页（Settings）

#### 5.8.7.1 目标与真相源

Settings 区分两类设置：

* **Core 权威（业务策略）**：采集/共享开关、软硬限额、网络策略（`network.mdns_enabled`/`relay_mode`/`relay_custom_urls`）、设备规则、GC 配额、自动信任策略、任务接收策略与目标目录等。Settings 只能发送 `update_policy`/`set_peer_policy` 等命令，界面由 `get_policy`/`PolicyUpdated`/`PeerUpdated` 驱动；**禁止影子开关**。
* **Shell 宿主 UI 偏好**：主题/语言、托盘、自启、快捷键、关闭行为、窗口布局、历史选中写剪贴板行为、日志页开关与日志保留期等；不进入 Core 数据库与跨设备同步。

两种设置不得互相偷换：Shell 不读取本地默认限额代替 Core 策略，也不把宿主偏好写进 Core Profile。命令提交后控件进入等待状态，收到 Core 事件后更新；失败则保持原状态并提示。

#### 5.8.7.2 设置分组

**General（Shell 偏好）**

* 主题/语言。
* 关闭行为 `CloseBehavior`、首次关窗提示。
* 自启开关与真实状态（见 5.7.4）。
* 全局热键编辑/启用/冲突提示（见 5.7.5）。
* 单实例/托盘显示偏好（如有）。
* 历史行为：`HistorySelectionWritesClipboard` 默认 `false`；QuickPaste 自动粘贴默认开启、默认热键 `Alt+V`。

**Sync & Privacy（Core 策略）**

* 两个互相独立的全局开关：Clipboard Capture、Clipboard Sharing；与 Home 双向同步（同一 Core 状态）。
  * 采集 OFF：Core 拒绝/停采，`ClipboardAdapter` 停止上报；
  * 共享 OFF：Core 不广播、不接收；保持发现由 Core 决定；
  * 允许“只采集不分享”或“只分享不采集”。
* 软/硬限额：Text、Image、Files 阈值（`soft_*` 设为 `0` 关闭软限确认）。数值以 Core `PolicyStore` 显示，提交 `update_policy`；Shell 不校验/替代 Core 裁决。
* 网络与中继（`NetworkPolicy`）：`network.mdns_enabled`（局域网 mDNS 发现）、`network.relay_mode`（`Disabled`/`Default`/`Custom`）与 `network.relay_custom_urls`（最多 8 个 HTTPS URL）；经 `update_policy` 热生效，无需重启 `CoreClient`。
* GC/缓存配额（如 `cache_max_bytes`）；清理按钮调用 `trigger_gc`。
* 设备规则摘要与进入 Devices 的入口；信任策略的完整控制以 Devices 页为准（同一 Core 状态）。
* “小文本自动拉取”等 Shell 体验偏好（若提供）；不修改 Core 的限额/共享裁决。

**Transfers（Core 策略为主）**

* 接收目标目录：显示 Core 当前值；用文件夹选择器选取后经 `update_policy` 写回；Core 在接收时快照。
* 任务接收策略：手动确认 / 同账号自动接受（默认手动）；由 Core 持久化，Shell 只发命令。
* 任务记录保留/命名冲突策略：以 Core 策略规格为准；Shell 不自行改名、清理或定义默认值。
* 不发任务级“临时覆盖目标目录”；目标目录唯一权威在 Core。
* 通知/托盘显示偏好属于 Shell；不改变 Core 状态。

**Account & Security**

* 当前 Profile、切换/新建 Profile 入口、本机 DeviceId/EndpointId（只读）。
* “在此设备上记住解锁凭据”（默认开启，走 Windows DPAPI `LocalUnlockStore`，关闭立即擦除本机凭据；下次启动进入 `Locked` 手动解锁）。
* 修改账号口令（`rotate_account_password`，见 5.1.6）；旧/新口令输入框为密码样式。
* 恢复密钥展示入口（160-bit Crockford Base32 32 字符，创建时仅展示一次；不落盘、不进日志）及离线改密告警（收到 `AccountPasswordRotated` 时引导校验/更新本机口令）。
* KeyStoreProvider 安全存储状态；不提供导出明文密钥。
* 不在设置页提供“删除密钥/清空 Profile 目录”等绕过 Core 的操作。

**Backup & Migration**

* 数据备份导出/恢复；身份迁移包导出/导入；文案与确认按 5.1.7 严格区分。
* 恢复数据备份提示：“新机恢复会成为新的设备身份，原信任关系不延续”。
* 导入身份迁移包提示：“将覆盖当前设备身份；需要迁移口令”；口令不保存/不记录。
* 恢复/导入会重启 Core；执行期间显示进度、禁用相关按钮；失败保持旧数据/身份不变。

**Logs**

* `EnableLogsPage`（默认开启；关闭后隐藏导航并释放 WebView2，见 5.6.5）。
* `LogRetentionDays`（日志层保留期，见 5.6.6）。
* Shell 日志最小级别（只影响 Shell 输出；不筛选 Core 日志流）。

**About & Diagnostics**

* 版本（Shell/Core/绑定/协议）、`CoreState`、`StartupState`、`HotkeyState`、日志层状态、数据根/Log 目录、复制诊断信息（脱敏）。
* 与 5.7.7 一致。

#### 5.8.7.3 约束

* 任何 Core 策略控件在 Core 不可用时禁用，不得回退到本地“默认业务行为”。
* 采集/共享 / 限额 / 设备规则 / GC 配额 / 自动信任 / 任务策略全部来自 Core `profile_policy`；Shell 不保存第二份。
* 修改命令不得阻塞 UI；失败回滚到 Core 状态并给出可解释错误。
* 设置页不出现“本机隐藏/仅本机删除”等废弃语义。

#### 5.8.7.4 验收

1. 采集/共享开关与 Home、托盘、适配器状态一致；无本地影子开关。
2. 限额/网络策略/GC 配额修改后由 `PolicyUpdated` 回推；核心拒绝时 UI 不被本地值污染。
3. 设备规则、信任策略、任务策略修改只经 Core；Devices/Settings 显示一致。
4. 数据备份/身份迁移/改密码流程按 5.1.6/5.1.7 执行；口令不落盘、不进日志；失败不破坏旧数据。
5. 日志页开关与保留期生效；日志正文/诊断脱敏正确。
6. 恢复/迁移/改密码期间 Core 关闭与重启顺序正确，不残留错误状态。

### 5.8.8 日志页（Logs）

> 本节是 5.6 的页面规格；Core 不参与日志查询。

#### 5.8.8.1 目标

提供排障级日志管理：时间范围、级别、关键字、tail、删除、统计与 CSV；主视图使用离线 Monaco 与 ADR-009/010 的常驻/回收体验。

#### 5.8.8.2 页面能力

* 查询：时间范围、`level_min`、关键字；按 `log_id` 游标分页。
* tail：`after_id` 增量；页面不可见时停止读取；恢复时做一次增量对账。
* 管理：按保留期删除、对选中记录删除（确认前捕获真实 `log_id`）、统计（总数/磁盘占用）。
* 导出：CSV（当前查询/可见窗口，不是全库）；包含来源（Core/Shell）、级别与当前语言消息。
* 联动：从状态条/错误提示进入时预填时间范围（如最近 10 分钟）；从诊断页跳转。
* 启用状态：由 `EnableLogsPage` 控制；禁用时导航项隐藏、导航请求被拒绝、WebView2 释放。
* 日志页不向 Core 发查询；不提供“Core 日志统计 API”。

#### 5.8.8.3 展示与交互

* 工具栏筛选与 Monaco 正文分离；单条日志紧凑显示，跨行连续选区；详情区展示完整正文/异常/字段，高度 ≤25%/220 DIP。
* 复制完整记录/仅复制消息按与选区相交的记录解析；空选区不复制整窗；由 Host 生成文本并经 `ClipboardAdapter` 内部写入（不回环）。
* 页面隐藏/最小化/离开：暂停读取与发布；5 分钟释放 WebView2；重新进入恢复。
* 选中/拖拽期间冻结实时提交；清除选区只恢复本来有效的跟随；不强行改变光标/选区。
* 中英文切换保留窗口条数与选中记录；记录 `log_id` 不变。
* 日志正文是文本数据，不执行、不注入脚本；异常/属性不传播到 WebView 之外的数据面。

#### 5.8.8.4 验收

* 时间/级别/关键字/tail/删除/统计/CSV 正确；删除不复活；删除选中目标在确认前捕获。
* 日志页隐藏时零读取、零发布；5 分钟释放 WebView2；重新进入恢复。
* 500 条初始/5,000 条窗口/高吞吐不冻结；复制文本与选区映射正确；无 Core 轮询。
* 日志层不可用时页面显示降级状态与路径，不崩溃。

### 5.8.9 QuickPasteWindow UI 规格

* 结构：顶部搜索框与状态指示；中部虚拟化历史列表（类型图标、预览、来源设备、相对时间、置顶标识、状态徽标、进度条）；底部提示行/取消按钮。
* 行为：与 5.5 一致；窗口不进入任务栏/Alt-Tab；显示置顶、隐藏释放置顶；多显示器定位；失焦/`Esc` 关闭；焦点恢复。
* 状态：Ready / NeedsDownload / Fetching / Failed；与 Home/History 共用 `ContentStore` 状态；不引入第三套状态名。
* 语义：Enter/Copy 走同一 `ApplySelectedToClipboard`；置顶/删除/仅清缓存与 5.8.10 一致；搜索走 `search_history`。
* 关闭与自动关闭：粘贴成功后的自动关闭为 Shell 偏好（默认开启）；用户显式关闭不取消传输，除非用户取消。

### 5.8.10 统一语义、命令与 UI 验收

#### 5.8.10.1 统一内容状态机

Home 卡片条、History 列表、QuickPaste 列表对条目/表示状态使用同一套语义（5.4.2）：

* `MetaOnly` / `NeedsDownload`：尚未拉取；触发 `ensure_representation_ready`。
* `Fetching`：拉取中，显示进度；可取消。
* `Ready`：本机可用，可经 `ClipboardAdapter` 写入。
* `Failed`：失败；显示短原因；可重试（再次选择/Copy）。
* 约束：UI 不得各自引入新状态名；同一 `item_id` 的状态以 `ContentStore`/`HistoryStore` 投影为唯一来源；过期的拉取结果不得改变状态或写内容。

#### 5.8.10.2 统一命令

| 命令（语义名） | Core 入口 | 使用页面 | 约束 |
|---|---|---|---|
| `ApplySelectedToClipboard(item_id)` | `ensure_representation_ready` / `cancel_fetch` + 数据面 + `ClipboardAdapter` | Home、History、QuickPaste | 三步一致：Ready 直接写；NeedsDownload 先拉取；失败按 5.4.6 重试；不产生重复 ingest |
| `TogglePin(item_id)` | `set_item_pinned` | Home、History、可选 QuickPaste | 只发 Core 命令；状态由事件回推；不本地保存 pin 集合 |
| `DeleteItem(item_id)` | `delete_item` | Home、History、可选 QuickPaste | 全设备同步删除；二次确认；无“本机隐藏”；不写本地三态 |
| `EvictLocalCache(item_id)` | `evict_item_local_cache` | History、Home 详情、可选 QuickPaste | 仅清本机缓存；保留元数据/置顶；与 Delete 分离 |
| `UpdateCapture/UpdateSharing(...)` | `update_policy` | Home、Settings、托盘 | 状态由 `PolicyUpdated` 渲染；无影子开关 |
| 任务控制 | `control_transfer_task` | Transfers、通知 | 只发命令；状态由 `TaskUpdated` 驱动 |

#### 5.8.10.3 删除与仅清本机缓存

* **删除（默认且唯一删除）**：`delete_item`；全设备同步删除，Core 写 OpLog Tombstone 并保留 30 天防复活窗口；本机缓存按引用/GC 规则释放。Shell 必须确认并说明跨设备影响；不提供“仅本机隐藏”。
* **仅清本机缓存**：`evict_item_local_cache`；只释放本机内容缓存，保留元数据/置顶/历史条目，不跨设备、不写 Tombstone；条目转为 NeedsDownload。入口与删除分开，文案明确“不删除记录”。
* **清理可回收缓存**：`trigger_gc`；按 Core GC 配额回收，不影响传输任务暂存与历史元数据；二次确认、忙碌态、结果以健康快照/事件为准。
* **核心存储约束**：删除/驱逐/GC 的物理文件操作全部归 Core；Shell 不删除 `profiles/` 内任何文件，不使用“隐藏”状态规避 Core 数据模型。

#### 5.8.10.4 页面解耦与性能预算

* 页面/ViewModel 不直接调用 FFI、不直接调用系统剪贴板 API、不直接读 `logs.db`；只调用 Service/Command/LogStoreBridge。
* 不维护影子业务策略；Core 不可用时业务控件禁用。
* 历史/QuickPaste 使用虚拟化与轻量投影；列表项不保存正文/大图；缩略图来自 Core `previews/`。
* 事件驱动 + 可见性门控：Home 图表采样、History 翻页、Logs 读取在页面不可见时停止；无背景轮询 Core。
* 与 [架构总览 §7.3](<docs/architecture.md>) 对齐的 Windows 性能目标：
  * 冷启动 → 窗口可见 **≤350 ms**；→ 首页可用 **≤600 ms**（窗口先于 Core 初始化、首屏轻量投影、异步加载）；
  * 30 MB 大图复制 → 首页/历史出现条目 **≤50 ms**（不阻塞 UI；控制面/数据面分离；不传正文）；
  * 后台托盘空闲 CPU **<0.5% 单核**（纯事件驱动、可见性门控、无轮询、健康快照无锁）；
  * 历史 25,000 条搜索 **p95 ≤150 ms**（Core FTS5 有界候选；Shell 不本地全量过滤）；
  * 95% 场景下不因日志/列表 UI 工作阻塞 Core 事件；Monaco 日志页提交预算沿用 ADR-009。

#### 5.8.10.5 UI 总体验收

1. 页面与 Stores 解耦；页面不直接调用 FFI/系统剪贴板；页面不维护影子策略。
2. Home、History、QuickPaste 的 Copy/置顶/删除/仅清缓存行为一致；浏览不误写剪贴板、切换选中与取消拉取均正确。
3. 冷启动窗口可见/首页可用满足预算（或在明确环境说明下记录偏差）；30 MB 大图出现不卡 UI；搜索 25k p95 达标。
4. 后台空闲 CPU <0.5%；页面隐藏时零 Core/日志查询；无全局 FFI 粗锁阻塞 UI。
5. 删除仅保留全设备同步删除，与“仅清本机缓存”语义清晰分离；不再出现“仅本机隐藏”第三态。
6. 日志页、QuickPaste、Transfers、Devices、Settings 的验收项全部通过；所有可见文案与状态能对应 Core 类型化事件/状态。

---

## 5.9 打包发布、版本管理与回归测试

### 5.9.1 目标与边界

形成可安装、可升级、可回归验证的 Windows 交付链路，并严格遵循仓库现行发布决议，见 [Windows 发布规范](<docs/windows-release.md>)、[Windows 构建说明](<docs/windows-build.md>)、[发行渠道实现记录](<docs/adr/005-windows-distribution-implementation.md>)：

* Windows 外壳采用单一 **Unpackaged WinUI 3** 交付形态；公开二进制只包括 **机器级 MSI、用户级 Burn EXE、便携 ZIP**（x64）。
* 普通 push/PR 不构建任何安装器；公开安装器只在显式的 [Release Windows 手动工作流](<.github/workflows/release-windows.yml>) 中构建、签名与发布。
* Windows 只维护单一 Unpackaged 交付形态，不维护应用商店打包形态或外部包管理器发布通道。
* 不引入 release-please 或任何自动版本机器人；版本与 changelog 由维护者提交。

### 5.9.2 公开发布通道（显式手动工作流）

* 唯一公开自动化入口：`.github/workflows/release-windows.yml` 的 `workflow_dispatch`；工作流定义只从 main 运行。
* 表单只提供三种可选格式（可任意组合，至少一项）：
  * `ClipBridge-<version>-win-x64-machine.msi`；
  * `ClipBridge-<version>-win-x64-user.exe`（Burn，内含 per-user MSI；内部 user MSI 不是公开资产）；
  * `ClipBridge-<version>-win-x64-portable.zip`（不需要 WiX）。
* 工作流输入遵循发布规范：`source_ref`（main/完整 SHA/已有 Windows 版本 tag）、`expected_version`、格式布尔值、`release_kind`（draft/prerelease/stable）、`allow_unsigned_prerelease`；不接受任意脚本/路径/URL/Store 身份/秘密输入。
* 版本与 tag：
  * 版本唯一真值是 [Version.props](<platforms/windows/ClipBridgeShell_CS/Version.props>)；工作流从所选提交读取并校验 `expected_version`，不自动 bump、不临时覆盖。
  * Release tag 固定为 `clipbridge-windows-<version>`；tag 创建/复用只由该手动流程控制；不移动/不强推。
* 发布产物白名单：仅公开上述三种格式及其哈希/说明；不公开内部 user MSI、PDB、原始日志、stage/obj、证书私钥或真实用户数据。
* 签名、打包与哈希顺序由发布规范负责（项目自有载荷 → MSI → Burn；ZIP 使用最终 stage；最终 hash 在全部处理之后生成）。不得为了测试而修改签名/环境设置或随意 dispatch 正式发布。
* 发布流程不创建分支或 PR；tag/Release 只由该手动工作流产生；普通 push 或版本修改本身不产生 tag/Release。

### 5.9.3 本地构建与日常 CI 边界

| 渠道 | 边界 | 入口/备注 |
|---|---|---|
| 本地打包脚本 | 维护者显式调用；不因 push 自动触发 | [build-windows-installers.ps1](<scripts/build-windows-installers.ps1>)、[build-windows-all.ps1](<scripts/build-windows-all.ps1>) 仅覆盖 MSI/EXE/ZIP |
| 日常 CI | 7 个 job / 5 个固定任务；不构建安装器、不上传发布资产；打包/发布输入只触发 `ci-config` 轻量契约检查 | [CI 架构](<docs/ci-architecture.md>)、[ci.yml](<.github/workflows/ci.yml>) |

### 5.9.4 版本、变更日志与分支约束

* 版本与 changelog 由维护者直接修改并提交到 main；引用版本源 `Version.props`，不另造版本数据库。
* 不保留 release-please 工作流/配置/生成清单，也不提供手动入口。
* CI 不创建版本分支/PR、不自动 bump；开发直接推送 main；发布会由手动工作流独立执行。
* 公开 Windows 发布必须由维护者显式触发；任何普通提交、tag/版本修改不能自动变成公开发布。
* x64 之外的架构不在当前公开交付承诺内。

### 5.9.5 发布门禁与工件

* 构建/结构验证由工作流负责：包版本、架构、原生依赖与资源、MSI 范围、Burn 载荷、便携标记/空数据布局、签名状态与最终哈希。
* 便携 ZIP 含 Rust DLL、Windows publish/stage、便携标记与说明；不需要 WiX；其数据布局遵循 5.1.3（便携 `data\`）。
* 本地历史/兼容验收不能替代正式发布候选证据；正式发布应在可丢弃 Windows 环境验证所选格式的安装/启动/卸载，以及升级保留数据（存在上一公开版时）。
* 诊断/日志等临时产物只进入短期、经检查的 Actions artifact，不进入公开资产。

### 5.9.6 卸载、升级与数据

* 安装版（MSI/用户 EXE）：卸载默认删除当前用户的 `data_root`/应用数据；UI/命令可显式保留（如移除数据参数）；升级不得误删用户数据或破坏自启配置。
* 便携版：删除目录即删除；保留 `data\` 即保留；启用过自启的需先关闭 Run 指针；安装器/卸载器清理 Run 指针。
* 用户选定的传输目标目录、用户文件不在卸载清理范围内；Core 不应在卸载时删除这些目录。
* 卸载后不得残留后台进程；自启/热键/通知注册清理干净。
* `data_root` 包含 Profile 隔离目录与 `logs/`（Shell 日志层）；卸载/保留规则以发布规范与 ADR-005 为准。
* Shell 内不提供绕过 Core 的“清空 Profile/删除身份”按钮；数据删除由卸载器或 Core 的明确入口完成。

### 5.9.7 回归测试清单（最低集）

#### 生命周期与绑定

* `new` → `shutdown` 50 次循环无泄漏/无崩溃；`shutdown` 返回后零回调；回调委托根生命周期正确。
* 绑定版本不匹配/原生库缺失/`.profile.lock` 不可用/安全存储失败 → `Degraded` 且 UI 可用。
* 单实例：第二进程激活已有实例；不产生第二个 Core/托盘/适配器。
* 冷启动：窗口可见 ≤350 ms、首页可用 ≤600 ms（在定义环境记录）；无 UI 线程同步 FFI。
* 并发：查询/摄入/导出并行不被全局粗锁串行化；回调不阻塞；事件泵关键通道不丢。

#### 剪贴板与内容

* 文本、RichText、Image、FileList 捕获；多格式不拆条；大载荷不走控制面；租约全部释放。
* 超软限返回 `CoreError::SoftLimitExceeded`，弹窗确认后以 `acknowledge_over_soft=true` 提交成功；取消/超时释放全部租约；修改 `limits.soft_*` 后 `PolicyUpdated` 同步生效。
* 写回剪贴板不重复 ingest；内部复制不产生条目；写占用重试 ≤2 秒并提示；不重新下载。
* 采集关闭后适配器停采；共享关闭 Core 不广播/不收；无影子开关。
* Ready/NeedsDownload 写入；取消/切换选中不写错内容；富文本 fallback；文件列表真实文件。

#### QuickPaste

* 热键呼出/隐藏；失焦关闭；不进入任务栏；多显示器；焦点恢复尽力而为。
* 搜索 200 ms 防抖、取消与序号；最近 500 条滚动；Ready/NeedsDownload 粘贴；取消；写失败重试。

#### History / Home

* 25,000 条搜索 p95 ≤150 ms（Core 目标）；游标分页无重复/漏项；虚拟化；智能静默插入；无 offset。
* 置顶/删除（全设备 Tombstone，30 天防复活）/仅清缓存语义正确；锁定与置顶区分；删除锁定项行为正确。
* 30 MB 大图出现 ≤50 ms 且不卡 UI；后台空闲 CPU <0.5%；Home 图表只在可见时采样。

#### Devices / 信任 / 票据

* `Unknown → PendingTrust → Trusted / Revoked` 全状态；`PendingTrust`/`Revoked` 不交换元数据或任务。
* 6 位 SAS 确认/拒绝；不一致拒绝；自动信任同账号通知与撤销；非同账号不自动信任。
* `share_to`/`accept_from` 生效；无影子规则；设备名/备注不参与安全判定。
* 票据（`cb-pair://...`）生成/复制/二维码；粘贴/二维码图片导入；不自动信任；不写日志/诊断；无效/过期提示正确。

#### Transfers

* 发送多文件/目录拖拽；目标设备选择；离线排队；不传文件字节。
* 接收手动确认/拒绝/自动接受策略；目标目录来自 Core；磁盘/配额错误可解释。
* 6 状态 + `reason` 映射；暂停/恢复/取消/重试；用户暂停跨重启保持；系统挂起/恢复；退出回 `Queued{app_restart}`。
* 断点续传/网络重建/重启恢复；清缓存不影响 `staging/tasks/`；打开目标目录正确；不轮询。

#### 日志

* Core `LogSinkCallback` + C# `ILogger` + 启动缓冲合流；`log_id` 单调；来源字段正确。
* 查询/时间/级别/关键字/tail/删除/统计/CSV 正确；删除不复活；CSV 为当前窗口。
* 隐藏时零读取；5 分钟释放 WebView2；EnableLogsPage 门禁；日志层故障降级。
* Monaco 选区/复制/冻结/版本 ACK 回归；无 Core 日志接口调用。

#### 系统集成

* Close-to-tray（首次提示、恢复、退出）；热键冲突/改键；自启启用/禁用/DisabledByUser；通知被禁用时降级。
* 统一退出顺序；无残留进程；任务退出恢复；日志最后一批落盘。
* 诊断导出脱敏；复制诊断不产生条目。

### 5.9.8 验收标准

* Release 包（MSI/用户 EXE/便携 ZIP）在干净 Windows 系统完成安装 → 启动 → 核心功能回归 → 卸载/升级；无残留后台进程。
* 普通 push/版本修改不构建安装器、不发布；公开发布只能由手动工作流按所选格式产生；公开资产白名单正确。
* 无 release-please 及其工作流/配置/生成清单；无自动版本 PR/分支。
* 用户可通过“复制诊断信息 + 导出日志（当前窗口 CSV）”提交有效问题报告；诊断/日志不含私钥、口令、SAS、票据正文或剪贴板正文。
* 5.0–5.8 的验收门槛与本节回归清单全部通过后，才能声明 Windows 交付。
