# ClipBridge 项目文档

> **定位**：ClipBridge 的总纲与系统级详细权威规格，覆盖产品定位、能力归属、演进路线、身份与密码学、iroh 组网、`cb/ctrl/1` / `cb/blob/1` 线协议以及工程与 CI 规范。
>
> **状态**：规范已定稿（2026-12-15）；代码现状以 [STATUS.md](STATUS.md) 为准。
>
> **本文不承载** Rust Core 与 Windows / macOS 外壳的正文：§4、§5、§7 是权威指针页；Android 在当前范围 / M0–M3 的最小宿主契约由本文件 §8 唯一承载。本文件唯一拥有：产品语义与能力归属、身份 / 密码学 / 握手、线协议、跨端构建约定、工程与 CI 规范以及 Android 最小宿主契约。

# 0) 项目简介与构建链

ClipBridge（简称 CB）是一个**个人多设备点对点数据交换节点（Personal P2P Data Exchange Node）**。同一套身份、加密、组网、传输与存储底座承载两个一等业务场景：

1. **剪贴板实时同步（Clipboard Sync）**：毫秒级元数据同步、多表示格式、交互优先的 Lazy Fetch、历史检索与 QuickPaste 粘贴。
2. **定向文件传输（Directed File Transfer）**：主动向指定设备发送单 / 多文件，具备持久任务队列、暂停 / 恢复、断点续传、磁盘保护与崩溃恢复。

网络形态为 **LAN 直连 + QNT NAT 穿透 + 自托管 Relay**：局域网由 mDNS 零配置发现并直连 QUIC；跨网由 QUIC 原生 NAT 穿透（QNT）与 QUIC Multipath 在 Relay 协调下升级为直连；Relay 仅转发端到端加密的 QUIC 密文，不持有账号密钥、不落盘业务数据。产品保持 **local-first / P2P 优先**：不强制依赖中心云，云端 E2EE 同步与设备分组是后续扩展的可选演进（§1）。

技术底座固定为：`iroh 1.x`（Endpoint + per-ALPN Router）、`BLAKE3 + bao-tree` 16 KiB 验证组、`UniFFI` 控制面 + 极窄零拷贝数据面、Profile 物理隔离、Per-Origin Version Vector 的 E2EE OpLog，以及从 Core 剥离的独立日志层 `cb_log_store`。

## 文档体系与单一事实源分工

根目录 4 份主文档各自唯一拥有一个主题面，**禁止互相复制正文**。`docs/architecture.md` 是顶层总览与决策导航，不是详细实现规格；`docs/adr/` 记录决策依据与已否决备选。

| 文档 | 唯一职责（只可在此处维护） |
|---|---|
| 本文件 `ClipBridge项目文档.md` | 总纲；产品语义与能力归属；身份、密码学与握手；iroh 组网与 PairTicket；`cb/ctrl/1` / `cb/blob/1` 线协议；跨端 FFI 构建约定；工程与 CI 规范；§8 Android 最小宿主契约。 |
| [ClipBridge项目核心文档.md](ClipBridge项目核心文档.md) | Rust Core 详细规格：crate / 模块、运行时与执行体、Profile 存储与 DDL、FTS5、GC、UniFFI 控制面全表、`cb_data_*` 零拷贝原语、`cb_log_store`、OpLog 同步引擎、传输引擎、定向任务、启动恢复。 |
| [ClipBridge项目Windows外壳文档.md](ClipBridge项目Windows外壳文档.md) | Windows 外壳详细规格：WinUI 3 / C# 壳的页面、托盘、全局热键、QuickPaste、生命周期、Windows 包与发布体验。 |
| [ClipBridge项目MacOS外壳文档.md](ClipBridge项目MacOS外壳文档.md) | macOS 外壳详细规格：SwiftUI / AppKit 壳的页面、菜单栏、全局热键、QuickPaste、生命周期与 Xcode 工程接入。 |
| [docs/engineering-plan.md](docs/engineering-plan.md) | 跨平台里程碑映射、工具链单源锁定、脱敏诊断包与发布前安全核对清单。 |
| [docs/architecture.md](docs/architecture.md) | 目标架构总览、层级与 crate 布局、能力边界总表、性能预算与 M0–M4 路线图。 |
| [docs/adr/](docs/adr/012-architecture-reset.md) | 架构决策记录：决策动机、替代方案与否决理由，以及被后续 ADR 承接 / 推翻的历史决策。顶层锚点为 [ADR-012](docs/adr/012-architecture-reset.md)。 |
| [docs/ci-architecture.md](docs/ci-architecture.md) | 现行 CI 契约、变更分类与平台验收标准；绑定与架构门禁的规范增补见本文件 §6，二者不得相互矛盾。 |

判定规则：

1. 同一主题冲突时，按上表的唯一职责判定；**线协议、密码学与握手细节以本文件 §3 为准**，Core 运行时与存储细节以核心文档为准，壳页面与平台交互以外壳文档为准。
2. 总览文档或 ADR 与本文件 / 核心文档出现字面冲突时，视为总览或 ADR 未同步，必须在同一变更中修正；不得把总览当作实现规格。
3. §4、§5、§7 只保留下方指针，不保留重复正文；任何需要新增的 Core 或外壳内容只能写回其唯一权威文档。

## 0.1 Core 与多端绑定构建规范

> 本节是 **Core 与多端绑定的构建契约**，以 `crates/cb_core_ffi` 为唯一跨端 crate。本文只规定当前构建面，不提供其他 FFI crate、手写头文件或替代 ABI 的说明。

### 0.1.1 唯一跨端 crate 与边界

* `crates/cb_core_ffi` 是 **Core 与独立日志层的唯一跨端原生交付库**，构建为各平台单个原生库（Windows `cb_core_ffi.dll`、Android `libcb_core_ffi.so`、macOS `libcb_core_ffi.a`；crate 同时提供 `cdylib` 与 `staticlib`，各端使用外壳文档指定的产物形态）：
  * **控制面**：Rust API 经 `uniffi` 导出；由绑定生成器自动生成 C# / Kotlin / Swift 强类型异步绑定（C# `Task<T>`、Swift `async`、Kotlin `suspend`）与类型化错误。宿主不得手写控制面胶水、字段镜像或 JSON 桥。
  * **双 UniFFI Namespace 单库分发**：`crates/cb_log_store` 保持与 `crates/cb_core` 零 Cargo 耦合，但编译链接进同一 `crates/cb_core_ffi` 原生库中，并通过**独立 UniFFI namespace `cb_log_store`**（`LogStoreClient` 等独立类型）向 C# / Kotlin / Swift 导出绑定，与 `cb_core` namespace 物理隔离、互不混入 `CoreClient`。三端每端仅分发 1 个原生库并共享唯一 `logs.db` schema。
  * **数据面**：极窄 `extern "C"` 零拷贝原语，统一以 `cb_data_*` 命名，只承载原始字节缓冲区、受控本地路径 / 句柄与生命周期令牌。大文本、图片、文件和剪贴板正文**严禁**经 JSON / Base64 或 UniFFI 大载荷 DTO 过界。
  * **回调闸门**：`shutdown()` 返回后物理保证不再有任何回调触达宿主；详见核心文档。
* `crates/cb_core` 是纯 Rust 核心引擎；`crates/cb_core_ffi` 只做类型翻译、错误映射、句柄与回调管理，不承载业务规则。`crates/cb_log_store` 是独立日志层，不依赖 `cb_core` 的运行态。
* 整个仓库的原生 FFI 导出只有这一套导出面：即 `{cb_core, cb_log_store}` 双 UniFFI namespace 与 `cb_data.h` 5 函数；禁止按平台新建第二套原生库、手写头文件或向 `CoreClient` 添加日志查询接口。三端壳通过同一锁定 UniFFI 工具链生成的强类型绑定与单个原生库通信，不各自定义协议或 Core FFI。

### 0.1.2 版本锁定

工具链版本必须**精确锁定且可复现**；不接受浮动 tag、`latest` 或“本地能生成即可”。

| 项 | 当前基线 | 锁定方式 |
|---|---|---|
| `uniffi`（Rust） | `0.31.0` | `Cargo.toml` 使用精确版本（`=0.31.0`），由 `Cargo.lock` 固化；工作区不得出现第二个 `uniffi` 版本。 |
| `uniffi-bindgen-cs`（C#） | `v0.11.0+v0.31.0`（commit `e10ce410eb3a10cc19c7928b93ea8d84e038c034`） | 仓库单一工具清单（见 [docs/engineering-plan.md](docs/engineering-plan.md)）固定该 tag 与完整 commit SHA；CI 以 `--rev` + `--locked` 安装或校验缓存二进制；禁止 `main` 或浮动 tag 升级。 |
| `uniffi-bindgen`（Kotlin / Swift） | 与 `uniffi` **同一版本** | 由锁定的 `uniffi` 版本提供 / 构建，不独立浮动。 |
| .NET SDK | .NET 10 | 仓库全局配置文件与 CI 镜像共同固定，具体补丁版本沿用 CI 架构的记录。 |
| Android NDK / Gradle / JDK | 沿用 CI 架构固定值 | 使用 Gradle wrapper 与版本目录；NDK 由平台脚本固定，不随本机默认值变化。 |
| Rust / Xcode | 由 `rust-toolchain.toml`、Xcode 工程与 CI 固定 | 不隐式切到 `latest`；升级须单独变更并全量验证。 |

升级规则：`uniffi`、官方 `uniffi-bindgen`、`uniffi-bindgen-cs`、三端生成绑定和 CI 版本 pin 必须在**同一个维护者提交**中一起升级；旧版本生成绑定不得与新版本混编。版本 pin 必须有单一来源（例如 CI 生成脚本读取的版本清单与 `Cargo.lock` 相互校验），不得在多个工作流中各自写死不同版本。

### 0.1.3 Windows（C# / .NET 10）

* 目标：`x86_64-pc-windows-msvc`；原生库产物 `target/x86_64-pc-windows-msvc/release/cb_core_ffi.dll`。
* 构建：

```powershell
cargo build -p cb_core_ffi --release --target x86_64-pc-windows-msvc
```

* 绑定：由 `uniffi-bindgen-cs`（锁定版本）从 `cb_core_ffi` 的 UniFFI 元数据生成 `cb_core` 与 `cb_log_store` 两套 C# 强类型绑定；生成结果提交到 Windows 壳的只读生成目录（具体工程布局由 Windows 外壳文档固定），作为 `.NET 10 / WinUI 3` 工程的一部分编译。单个原生 `cb_core_ffi.dll` 随应用输出（win-x64 / R2R 所需布局由外壳文档与 CI 脚本固定）。
* 要求：JIT 与 R2R / Native AOT 场景都必须能加载原生库并调用生成绑定；禁止在 C# 中手写控制面 P/Invoke 镜像。C# 壳仅可对 `cb_data_*` 数据面保留最薄的原生声明。
* 入口：继续复用 `scripts/ci/windows.ps1`；它将构建 Rust 原生库、生成并编译 C# 绑定、运行格式检查与 MSTest。Windows 安装器不在本节构建，见 §6。
* 工具链：Rust MSVC、.NET 10 SDK、Windows SDK 与 VS 2022 MSBuild；具体版本沿用 CI 架构。不得用 Debug 配置绕过 Release 依赖，也不得接受降级为通过的冒烟测试。

### 0.1.4 Android（Kotlin + NDK）

* 目标 ABI：`arm64-v8a` 与 `x86_64`；产物分别为 `target/aarch64-linux-android/release/libcb_core_ffi.so` 与 `target/x86_64-linux-android/release/libcb_core_ffi.so`。
* 构建（在仓库根目录执行，`cargo-ndk` 与 Android Rust targets 已按仓库配置安装）：

```bash
cargo ndk -t arm64-v8a -t x86_64 \
  -o platforms/android/ClipBridgeShellAndroid/app/src/main/jniLibs \
  build -p cb_core_ffi --release
```

* 绑定：由与 `uniffi` 同版本的官方 `uniffi-bindgen` 生成 `cb_core` 与 `cb_log_store` 两套 Kotlin 绑定（Kotlin 绑定依赖 JNA，JNA 版本由生成器与版本目录固定），生成结果提交到 Android 壳的只读生成目录，具体包路径由 §8 固定。单一 `libcb_core_ffi.so` 由 Android 工程按标准 JNI 库方式加载，并校验 16 KB ELF 页对齐。
* NDK / API / AGP / Gradle 固定沿用 CI 架构；原生 Android API level 26、NDK 26.3.11579264、AGP 8.13.2、Gradle 8.13 与 JDK 21 为当前基线。变更这些版本必须同时验证两个 ABI 与 APK 内容。
* 日常 CI 产出 debug APK，不承诺设备 / 模拟器实跑、正式签名或 AAB 验收；不得把“APK 构建成功”表述为 Android 运行验收。
* 入口：`scripts/ci/android.sh` 将构建 Rust `.so`、生成并编译 Kotlin 绑定，并执行现有 APK 内容与 JNI / ABI 检查。

### 0.1.5 macOS（Swift / Xcode）

* 目标：`aarch64-apple-darwin`（首期范围；Intel / universal 另行验证）；产物包括 `target/aarch64-apple-darwin/release/libcb_core_ffi.a`（macOS 壳静态链接）与同目录 `libcb_core_ffi.dylib`（按需产出）。
* 构建：

```bash
cargo build -p cb_core_ffi --release --target aarch64-apple-darwin
```

* 绑定：由与 `uniffi` 同版本的官方 `uniffi-bindgen` 生成 `cb_core` 与 `cb_log_store` 两套 Swift 绑定与 C 模块声明，提交到 macOS 壳的只读生成目录（`Generated/`，具体布局由 macOS 外壳文档固定）；Xcode 目标仅静态链接单一原生静态库 `libcb_core_ffi.a`（内含 `cb_core` 与 `cb_log_store`）。Swift 异步调用通过生成绑定完成，不再使用 `dlopen` 手工桥，也不以 SwiftPM 桩作为验收对象。
* 目标 / 工具链：沿用 CI 架构固定的 Xcode 版本、macOS SDK、部署目标与共享 scheme（当前基线为 Xcode 26.0.1 / macOS SDK 26.0 / deployment target 15.7 / scheme `ClipBridge`）。升级须显式修改工程与 CI 并全量验证。
* 入口：`scripts/ci/macos.sh` 将构建 Rust 静态库、生成 Swift 绑定并构建真实 Xcode 应用目标；不得用占位工程或“嵌入阶段失败仍返回成功”的脚本结果冒充通过。

### 0.1.6 生成绑定与本地 / CI 共用入口

* **生成入口**：M0 建立 `scripts/ci/generate-bindings.ps1` 与 `scripts/ci/generate-bindings.sh`，本地与 CI 共用；它们只调用上述锁定版本生成器。工具安装例（C#，锁定上游 tag）：

```bash
cargo install uniffi-bindgen-cs \
  --git https://github.com/NordSecurity/uniffi-bindgen-cs \
  --rev e10ce410eb3a10cc19c7928b93ea8d84e038c034 --locked
```

* **只读快照**：C# / Kotlin / Swift 生成文件都提交到仓库的生成目录，文件头必须标明生成器名称与版本、并注明禁止手工修改。生成目录的精确路径与工程挂接由各端外壳文档固定，但不得把生成文件分散手抄到业务目录。
* **确定性**：同一源码、同一锁定工具、同一目标必须产生逐字节相同的生成结果（行尾统一 LF）。CI 在固定宿主上重新生成并与提交快照比较；出现 diff 即失败，并提示先运行生成入口后再提交。不得在 diff 检查中排除生成文件，也不得以格式化工具改写生成文件来消除 diff。
* **禁止事项**：不得提交手改的控制面绑定；不得只在一个语言上更新绑定；不得在生成产物中回填手工逻辑；不得把 `uniffi` 绑定生成当作可选步骤跳过平台编译。
* **编译与冒烟**：三端 CI 必须编译生成绑定并至少覆盖：异步调用、类型化错误、回调静默闸门、`cb_data_*` 零拷贝路径、关闭后零回调。C# 覆盖 JIT 与 R2R / Native AOT 场景，Android 至少通过生成绑定的 APK 构建与 JNI 契约检查，macOS 通过真实 Xcode 目标。

# 1) 功能与演进路线（M0–M4）

## 1.1 产品阶段总览

| 阶段 | 核心形态 | 里程碑 | 完成定义 |
|---|---|---|---|
| **首个版本** | LAN 直连 + NAT 打洞 / 自托管 Relay；多格式剪贴板；定向文件传输；Windows 主力壳 | M0–M3 | Windows 端完成闭环并可日常使用；多端共享的协议、绑定与安全底座已落地；Android / macOS 完成真实绑定与最小集成验收。 |
| **后续版本** | Android 完整移动体验（含 ADR-006 通知栏手动发送）；macOS / Linux 外壳；QuickPaste 与系统级延迟渲染粘贴；多端体验补齐 | M3 之后持续迭代 | 移动端与 macOS 外壳达到与 Windows 对等的产品级体验；协议仍以版本区间与能力位与首个版本互通。 |
| **后续扩展** | 可选云端 E2EE 账号与离线同步（官方轻服务 / 自建 / S3 / WebDAV）；同账号设备分组共享（Space） | M4 | 复用现有 E2EE OpLog、不可变 Blobs 与 SpaceKey 体系；服务端零明文，无内核重构。 |

> **口径约束**：当前范围不交付云端同步或多 Space 分组。**Core 永不自动预取剪贴板正文**：Lazy Fetch 是唯一默认路径；外壳可在用户明确交互或可配置的体验优化中通过**显式命令**请求确保某表示就绪，但不得把该行为描述为 Core 的自动拉取，也不得在移动计量网络或后台语境下隐式触发（详见 §2.2.1）。

## 1.2 M0–M4 里程碑与验收

| 里程碑 | 目标 | 核心交付与验收门禁 |
|---|---|---|
| **M0：基础骨架与 FFI 探针** | 按 [工程计划](docs/engineering-plan.md) 建立 workspace、锁定工具链与验证跨端 FFI | ① 建立 `crates/cb_core`、`crates/cb_core_ffi`、`crates/cb_log_store` 骨架；② `uniffi =0.31.0` + `uniffi-bindgen-cs` 在 .NET 10 WinUI 3（含 R2R / Native AOT）、Swift / Kotlin 下生成 `cb_core` + `cb_log_store` 双 namespace 并编译；③ 最小异步调用、回调静默闸门、`cb_data_*` 零拷贝测试通过；④ 绑定生成入口与 diff 门禁可运行。 |
| **M1：安全组网底座 + 剪贴板核心闭环** | 跑通 `iroh 1.x`、身份与信道绑定、Profile 存储、文本 / 图片 / 文件剪贴板同步 | ① Endpoint + per-ALPN Router、mDNS、自托管 Relay 配置、OPAQUE + EKM 双向绑定与 `PendingTrust` 状态机；② Profile 隔离 SQLite（`blobs` / `clipboard_items` / `item_representations` / `oplog` / 策略 / 信任表）与 FTS5 有界搜索；③ 双节点端到端文本、图片、文件 Lazy Fetch；④ 25,000 条历史检索性能基线达标；⑤ 统一传输引擎接缝落地，剪贴板先接入；⑥ 二维码 / 文本票据与确定性 SpaceKey 收敛见 §3。 |
| **M2：统一 bao-tree 传输引擎与定向文件任务** | 落地 `BLAKE3 + bao-tree` 边收边验与 ADR-011 定向文件任务 | ① `TransferRef` / `ByteSource` / `ByteSink` 三接缝与 16 KiB 流式校验；② 剪贴板与任务共享全路径多流续传、崩溃恢复与跨卷原子落盘；③ 2 GB 传输 finalize < 50 ms；④ 任意 16 KiB 组篡改立即拒绝；⑤ 任务消息与单队列调度按 ADR-011。 |
| **M3：多端薄壳升级** | Windows 壳切到 UniFFI 绑定与零拷贝；Android / macOS 接入 | ① Windows 壳使用 UniFFI C# 绑定、唯一 ClipboardAdapter、独立日志层承接日志页、消除影子开关与粗锁；② macOS 真实绑定与 Xcode 集成、Android §8 最小宿主契约（ADR-006 + SAF + Keystore）接续；③ 三端绑定编译与冒烟通过。 |
| **M4：云端 E2EE Sync 与设备分组（Space）** | 释放远期架构潜力，零内核重构 | ① `SyncTransport` 云端适配器复用现有 E2EE OpLog 与 Blobs，支持自托管 / S3；② 激活多 `space_id`、Space 密钥分发与组内权限；③ 云端 per-blob 加密与密文哈希边界（§3.5.5）；④ 不改变既有任务状态机。 |

## 1.3 明确的非目标与克制边界

* **不引入 `iroh-docs` / `iroh-gossip`**：只用 `iroh 1.x` 的传输、发现、NAT 穿透与中继能力，业务控制面保持自有协议。
* **不做 TCP 降级**：`cb/ctrl/1`、`cb/blob/1` 只走 `iroh` 的 QUIC；连接失败进入退避 / 熔断，不切换到明文或自定义 TCP。
* **不做中心云强依赖**：默认 P2P；Relay 只转发密文；云端同步是后续的可选 `SyncTransport`。
* **不做通用插件总线 / 动态能力框架**：只有 Clipboard 与 Transfer Task 两个领域，保持静态分层。
* **不做 Transactional Outbox / 分布式共识 / 多级抢占式优先级车道**：Core 与外壳同进程，单写者事务 + 单调变更水位 + 启动对账闭环；剪贴板交互直通传输引擎，定向任务单队列。
* **不做“仅本机隐藏”删除语义**：条目删除默认是全设备同步（OpLog Tombstone）；仅清本机缓存是独立命令且保留元数据（§2.2.2）。
* **不在消息层直接做大载荷**：正文与文件字节一律走 `cb/blob/1`；控制帧是元数据与调度。
* **不伪造平台验收**：CI 成功不等于 Windows 10 最低版本、真机 Android、正式签名或 Store / winget 渠道验收（以 CI 架构为准）。

# 2) 功能细节与能力归属

## 2.1 Core / Shell 能力唯一归属矩阵

| 能力 / 数据 | 唯一归属 | 关键契约 | 禁止越界 |
|---|---|---|---|
| 设备身份密钥（`DeviceKey`）的持久化 | **Shell 的 OS Keystore 适配层** | 按 `clipbridge/profile/<profile_id>/device_key` 生成 / 读取 / 删除；启动时将私钥种子经受控入口注入 Core，Core 仅在内存持有。 | Core 不得把明文私钥写入普通配置 / 数据库 / 日志；Shell 不得直接读取后自用或绕过 Core 进行认证。 |
| 身份认证、密钥派生、加密、信任判定 | **Core**（identity / mesh / crypto） | OPAQUE、EKM 绑定、KeyConfirmation、SAS、信任状态机与策略判定唯一实现；Shell 只展示结果和提交本地确认。 | Shell 不得自行判定 Trusted / Revoked、不得删除或改写信任库、不得直接访问密钥目录绕过身份层。 |
| 领域策略：采集与共享开关、软 / 硬限额、设备规则、信任模式、GC 配额、传输目标目录与接受策略、Relay 模式 | **Core**，持久化于当前 Profile | 支持热更新；变更后 Core 广播类型化事件；策略判定与数据面门禁同源。UI 遵循 `UI Intent → Core Command → Core State / Event → UI Render`。 | Shell 不得保存业务影子开关；页面不得在本地重算策略结果；不得用 UI 默认值覆盖 Core 策略。 |
| 系统剪贴板读取 / 写入与自写防回环 | **Shell 的唯一 `ClipboardAdapter`** | 读取、写入、写后回环抑制、图片 / 文件物化与交付统一收口；失败可回滚；同一时刻每个 Profile 仅一个适配器生效。 | 页面 / ViewModel / 业务服务不得直接调用系统剪贴板 API；Core 不得直接访问 OS 剪贴板。 |
| 剪贴板语义：条目、多表示、预览、删除、搜索、Lazy Fetch、同步与配额 | **Core** | 多表示条目、内容寻址 Blob、Tombstone、版本向量与策略的唯一事实源。 | Shell 不得自行发起第 2 条元数据协议或维护影子条目表；不得绕过 Core 直接拉取对端字节。 |
| 字节搬运、分块、校验、续传、并发流调度 | **Core 的 `transfer` 单一引擎** | Clipboard 与 Task 都只通过 `TransferRef` / `ByteSource` / `ByteSink` 接缝使用；16 KiB 验证组、位图、流数与落盘收口。 | Clipboard 域与 Task 域禁止各自实现字节读取、分块或校验；Shell 禁止参与字节校验。 |
| 定向文件传输任务：状态机、单队列、接受策略、落点安全、磁盘守卫 | **Core 的 `domain::tasks`** | 6 个用户可见状态 + `reason` 字段；暂停 / 继续 / 取消 / 重试；目标目录从 Core 策略取值；对端输入全部不可信。 | Shell 不得自建任务队列或把任务字节当缓存清理对象；Task 层不得直接使用 `iroh` / bao 证明符号。 |
| 诊断日志的持久化、检索、分页与清理 | **独立日志层**：`cb_log_store` 或宿主日志组件 | Core 只向外发单一结构化日志流（时间、级别、模块、trace_id、结构化字段）；日志落盘与查询不进入 Core 主契约。 | Core 不得重新内置日志查询 / 分页 / 删除 API；不得把日志表混入业务主模型；Shell 不得绕过日志流自行截获 Core 内部日志。 |
| 宿主 UI 偏好：主题、自启、托盘 / 菜单栏、快捷键、窗口布局、日志页常驻策略 | **各平台 Shell** | 本地持久化；不进入 Core 数据库，不跨设备同步。 | 不得把 UI 偏好当领域策略；不得让 Shell 偏好改变 Core 的共享 / 信任判定。 |
| 备份 / 身份迁移导出与恢复 | **Core 负责密码学容器与密钥材料，Shell 负责触发、授权确认与 UI** | 数据备份与加密身份迁移包严格区分（§2.2.6）；`DeviceKey` 只在显式、重新认证后的迁移包中导出。 | 普通备份、日志、遥测、剪贴板数据路径不得带出 `DeviceKey` 或 RecoveryKey 明文。 |
| FFI 边界 | **`crates/cb_core_ffi` 唯一导出面** | 控制面 UniFFI 生成绑定；数据面仅 `cb_data_*` 零拷贝原语；静默关闭闸门。 | 不得按平台新建独立 FFI crate 或手写控制面绑定；不得在 DTO 中塞入大载荷。 |
| 宿主生命周期与网络信号 | **Shell 上报，Core 响应** | Shell 通过受控接口上报网络变化、前后台、睡眠 / 唤醒、窗口可见性等信号；Core 决定降频、暂停、重试与任务恢复。 | 不得把平台生命周期策略硬编码进 Core 的跨平台协议；不得让 UI 线程阻塞 FFI、哈希或磁盘 I/O。 |

核心原则：**策略归 Core 并被热更新，Shell 只表达意图和渲染状态；系统剪贴板只经由唯一 ClipboardAdapter；日志只经单一结构化流落到独立日志层。**

## 2.2 核心产品语义

### 2.2.1 多表示剪贴板（Text / RichText / Image / FileList）

* **条目模型**：每次有效复制在逻辑上产生一个条目；条目可携带多个表示（`item_representations`），每个表示以 MIME 标识（如 `text/plain`、`text/html`、`image/png`、`application/octet-stream`）并可带 `rel_name`（仅 FileList 子文件）。物理字节统一由内容寻址的 Blob 账本管理，哈希为 `BLAKE3`；条目、表示与 Blob 的映射由 Core 维护。
* **支持类型**：`text`（纯文本）、`rich_text`（纯文本 + 富文本等表示）、`image`（图像字节与缩略图）、`file_list`（一次复制的多文件集合）。列表与 QuickPaste 只渲染轻量投影（`preview_text` ≤ 256 B、缩略图 / 类型 / 大小），绝不为了展示而拉取正文。
* **Lazy Fetch**：元数据随 OpLog 同步到已信任设备；正文按需由 `cb/blob/1` 拉取并落入本机缓存（CAS）。**Core 永不自动预取正文**。外壳在用户选中、粘贴、保存或执行明确交互时，通过 Core 的“确保某表示就绪”命令触发拉取；这是显式命令，不改变协议语义。
* **小文本预热口径**：外壳如实现小文本预取以改善粘贴延迟，只能在 **用户设置显式开启** 时，对已收到元数据的小文本（推荐阈值 ≤ 64 KiB）调用同一个显式“确保就绪”命令；当前默认关闭。该行为属于外壳体验优化，不得表述为 Core 自动预取，也不得在移动网络 / 后台语境中隐式触发。
* **复用与去重**：同一物理字节以 BLAKE3 内容寻址；本机 `local_source` 受保护，不因缓存容量被误删；远程缓存按配额可驱逐并按需重拉（§2.2.2）。
* **来源与准确语义**：元数据同步不保证正文已在本机；UI 必须能区分“条目存在”“正文就绪”“正在拉取”“缓存已清”。正文缺失时按正常 Lazy Fetch 路径补齐，不显示空洞内容为成功。
* **FileList 与缩略图读取闭环**：FileList 子文件一一映射到表示 Blob；粘贴物化通过 Core 控制面租约接口（`materialize_item_export` / `release_export`）按需在 `exports/` 生成受控硬链接 / 复制视图并在消费后释放，不得由 Shell 直接遍历或拼接 `blobs/`。缩略图（`preview_thumb_hash`）通过数据面受控打开标志（`CB_DATA_OPEN_PREVIEW`）读取只读租约。对端文件名必须通过 `util::path` 路径闸门，不能因剪贴板来源而放松。

### 2.2.2 删除：全设备同步删除 vs 仅清本机缓存

| 操作 | 语义 | 协议 / 数据影响 | 禁止混淆 |
|---|---|---|---|
| **删除条目（默认）** | 全设备同步删除剪贴板条目 | Core 追加删除型 OpLog 记录（Tombstone）并广播；其他已信任设备应用删除。Tombstone 默认保留 **30 天**防复活窗口，窗口内离线设备重连不得把已删条目复活；窗口与回收由 `profile_policy` 与核心文档的保留策略定义。 | 不得把“本机隐藏”当作删除；不得让删除只影响当前设备。 |
| **仅清本机缓存** | 仅清理本机的远程缓存与剪贴板缓存 / 暂存 | 保留条目、表示与元数据，不产生 OpLog，不影响其他设备；需要时可重新拉取。**只清剪贴板缓存 / CAS 暂存，不触碰 `staging/tasks/`，不把传输任务标为失败，也不影响在途任务。** | 不得把“清缓存”宣传为删除历史；不得清理 `local_source` 或任务暂存。 |

* 剪贴板删除语义在当前范围只有上述两类；`local_source` 默认受保护，仅随历史保留策略或用户显式删除清理。被删除条目的正文与 Blob 引用释放、过期 Tombstone 回收与防复活不变量由核心文档规定。
* 操作名、UI 警告与事件必须区分“删除（跨设备）”与“清本机缓存”。删除了历史但正文仍在远端缓存中的状态应由 Core 正确建模，不得在 UI 层用本地缓存推断全局删除。

### 2.2.3 定向文件传输（单队列）

* **任务 = 发送方发起的单文件或多文件集合**，接收方在控制面同意，再逐文件以“接收方拉取”方式取字节。一个任务 = N 个文件 = N 次传输尝试；接收方是“还缺哪些 16 KiB 已验证组”的权威。
* **状态**：6 个用户可见状态 `Queued / Running / Paused / Completed / Failed / Cancelled`，中间态由 `reason` 字段表达（如 `offering`、`awaiting_accept`、`waiting_network`、`retry_backoff`、`verifying`、`app_restart`、`user`、`system_suspend`），不做状态爆炸。
* **调度**：Core 单队列；全局最多 2 个文件在传、每 peer 最多 1 个文件；单次传输默认 1 条发送流并按 RTT / 体积自适应到至多 6 条 `cb/blob/1` 控制流；交互剪贴板不走任务队列，直通传输引擎并优先取得流配额。
* **落点**：任务暂存独立于 CAS（`staging/tasks/<task_id>/<file_index>.part`），不进入 `blobs` 的缓存淘汰；终验后原子提交到接收方目标目录。目标目录、接受策略与配额由 Core `profile_policy` 唯一决定；任务提议不携带绝对路径，只带 `rel_name`、大小与哈希，所有落点必须通过 `util::path` 三个闸门与磁盘守卫。
* **生命周期**：暂停 / 继续 / 取消由用户或策略触发；`TaskOffer → TaskReply → 拉取缺失区间 → TaskFileDone`。进程退出或重启时，非终态任务回到 `Queued`（原因 `app_restart`），不得写成用户暂停；系统挂起用 `Paused` + `system_suspend`，宿主恢复后可自动续传。启动时对账并对已验组位图续传。
* **事件**：类型化 `TaskUpdated` 与节流后的 `TransferProgress`；壳只在启动 / 重连时拉取列表，之后靠事件增量，不轮询。
* **不变量**：对端输入全部不可信；`trusted_peers` 与任务接受策略是硬闸门；未知任务 / 文件 / 未授权目标不得成为读取任意 Blob 的预言机；任务与剪贴板共用同一传输引擎、同一验证组与同一落点安全出口，但任务不进 CAS、不写剪贴板条目。

### 2.2.4 跨网首次配对：LAN mDNS + `cb-pair://...` 票据

* **LAN 首次配对**：`iroh` mDNS 提供零配置候选地址；设备可主动拨号并完成控制面握手。mDNS 只提供可达性线索，不授予信任；**账号标识哈希等账号侧信息绝不进入 mDNS**。在 OPAQUE + 信道绑定通过前，任何发现到的对端都只是候选。
* **跨网首次配对票据**：支持导出 / 复制 / 扫码一次性连接票据：

```text
cb-pair://<base64url(cbor(PairTicket))>
```

  票据由等待被扫码的设备（出票方）生成，包含自己的 `EndpointId`、home relay（0..=4）、直连候选地址（0..=8）、签发 / 过期时间、防重放 nonce 以及出票方 `DeviceKey` 的 Ed25519 签名；格式、字段、TTL（默认 600 秒）与两阶段防重放规则见 §3.2.4。
* **票据不是信任**：票据只提供路由与一次性引导；扫码后仍必须完成 §3.3 的 OPAQUE、TLS EKM 绑定与 KeyConfirmation，再进入 `PendingTrust / ManualApprove` 或 `AutoTrustSameAccount` 判定。票据不能跳过口令证明、不能自动信任、不能在过期或重放后继续使用。
* **配对后**：只有 `Trusted` 设备的直连地址与 relay 信息才写入持久化地址簿；网络切换或 mDNS 被隔离后，Core 仍可按地址簿 / Relay 重连。未知或仅被 mDNS 发现的对端不得写入地址簿。
* **入口边界**：票据不携带账号标识哈希、口令派生标签或策略内容；二维码 / 文本的展示、扫描与取消属于外壳，票据的生成、校验、一次性消费与信任判定属于 Core。

### 2.2.5 信任准入（ManualApprove / AutoTrustSameAccount）

* **信任状态**：所有对端以不可伪造的 `EndpointId`（Ed25519 公钥）为主键维护 `Unknown → PendingTrust → Trusted / Revoked`；`Trusted` 之前严禁交换剪贴板元数据、OpLog、SpaceKey 或文件字节。
* **`ManualApprove`（默认）**：OPAQUE + KeyConfirmation 通过后两端展示同一 6 位安全短码（SAS），由用户对照确认；用户在各设备上本地确认后该设备被标为 `Trusted`。SAS 由 §3.3 派生，不落盘、不记录日志。每台设备对同一对端只需首次确认一次；已信任设备的后续会话仍每次重做 OPAQUE + KeyConfirmation，但不再要求人工确认。
* **`AutoTrustSameAccount`**：账号口令证明与信道绑定通过后自动将 `Unknown` 置为 `Trusted`，并向用户发出强通知（设备名、短指纹、“新设备已加入”），可随时一键撤销。此模式接受“口令泄露即可被自动接入”的风险，必须由用户显式启用，不计入默认。
* **撤销与拒绝**：`PendingTrust` 被拒绝或任何 `Trusted` 被撤销后进入 `Revoked`；该对端所有控制面数据请求立即失去授权，在途 Blob 流被取消，后续连接以相应关闭码结束。解除撤销必须由用户对这台设备显式操作，之后重新握手才能回到待确认 / 信任流程；不得自动恢复。
* **授权分层**：信任状态决定“能否作为数据对端”；`share_to` / `accept_from`、采集与共享开关、限额与配额由 Core 策略决定“允许哪些数据流动”。判定顺序固定为失败关闭：未认证 / 未信任 / 策略拒绝 → 拒绝；只有全部通过才交换数据。
* **协议层约束**：`PendingTrust` / `Unknown` 对端发来的数据类消息必须丢弃并计数，不得进入业务状态，不得仅因为消息被接收就显示“已信任”；是否响应拒绝错误码不改变丢弃语义。详见 §3.3。

### 2.2.6 数据备份 vs 加密身份迁移包

两者用途、内容和恢复后果严格不同，UI 与导出入口必须使用不同名称与警告。

| 项目 | 数据备份 | 加密身份迁移包 |
|---|---|---|
| 目的 | 保留剪贴板历史、Blob、策略等数据；可迁移到新设备 | 迁移完整设备身份，延续原 `EndpointId` 的信任关系 |
| 包含 `DeviceKey` 私钥 | **否**；恢复后生成新 DeviceKey 与新 EndpointId | **是**；必须恢复原 DeviceKey |
| 包含信任库 / 地址簿 | 否；恢复后对端必须重新配对 / 批准 | 是；恢复后已有信任关系继续有效 |
| 包含 Profile 数据（条目、表示、Blob、策略、SpaceKey 包裹） | 是（可按用户选择裁剪） | 是 |
| 恢复结果 | 新身份；不会冒充旧设备；对端 UI 看到“新设备” | 原身份；对端无感知延续信任；必须按“迁移”而非“克隆”使用 |
| 加密 | 支持可选的用户独立备份口令加密（`passphrase: Option<String>`，推荐启用；Argon2id `m=64 MiB, t=3, p=1` + XChaCha20-Poly1305）；未设口令的明文备份导出必须向用户显示强风险警告并按敏感文件保护 | **强制**使用用户独立迁移口令加密，绝不以账号密码代替 |
| 额外风险 | 数据泄露、旧设备未清理 | 私钥泄露、身份克隆（新旧设备同时在线会破坏 EndpointId 唯一性） |

* **密码学边界**：身份迁移包以用户独立口令经 Argon2id（`m=64 MiB, t=3, p=1`，随机盐）派生封装密钥，使用 XChaCha20-Poly1305 加密；容器格式与版本由核心文档定义。迁移口令不得等于账号密码，也不得写入任何持久化日志。迁移包不含 RecoveryKey 本身；账号口令仍用于解锁账号根密钥。
* **操作约束**：导出 / 导入必须显式由用户触发并经重新认证；普通数据备份、日志或遥测不得带出 `DeviceKey`、RecoveryKey 或迁移包密钥。导入完成后应安全擦除临时明文材料；原设备继续使用同一身份前必须清除本地身份，避免同一 `EndpointId` 在多台在线设备并存。

## 2.3 两类一等宿主模式

| 宿主模式 | 平台 | 运行特征 | 壳 → Core 必须上报的宿主信号 |
|---|---|---|---|
| **Desktop 常驻模式** | Windows / macOS / Linux | 托盘 / 菜单栏常驻；持续监听剪贴板；全局热键（如 `Ctrl+Shift+V`）呼出 QuickPaste；维持长期控制会话；关闭窗口可驻留 | 经 `on_host_signal(HostSignal)` 上报：`NetworkChanged`、`SystemSleep`、`SystemWake`、`WindowVisibility`（必要时可并报 `AppForeground` / `AppBackground`） |
| **Mobile 按需模式** | Android（ADR-006 / §8）、未来 iOS | 受系统后台与剪贴板焦点限制；剪贴板读取由用户在通知栏点击“发送剪贴板”，经短暂透明 Activity 获得焦点后读取一次并关闭；没有后台持续监听；大文件传输可由前台服务承载；系统可能随时杀进程 | 经 `on_host_signal(HostSignal)` 上报：`NetworkChanged`、`AppForeground`、`AppBackground`（以及前台服务受系统 / Doze 限制时的对应状态） |

* **Android 通知栏手动发送（ADR-006 / §8）**：沿用“通知操作按钮 → 短暂透明 Activity → 获得焦点后读取一次文本 → 关闭 Activity → 经 `cb_data_ingest_bytes` + `ingest_clipboard_meta` 交给 Core 后台同步”的交互；不通过轮询、日志监听或常驻服务读取剪贴板。首期只承诺文本，不把图片 / 文件 URI 或厂商历史面板算作已支持；读取成功不等于送达成功，UI 必须区分“已读取 / 已交给发送 / 发送中 / 对方已收到”。详细接入见 §8。
* **宿主信号边界**：OS 生命周期、焦点、后台限制和网络切换由 Shell 观察并上报；Core 只依据显式信号决定降频、暂停、重试与任务恢复，不猜测平台生命周期。网络切换不得直接清空信任或把传输任务误判为永久失败；任务应回到 `Queued` 并按已验证组续传。
* **跨端薄壳四律**：
  1. **唯一 ClipboardAdapter**：所有系统剪贴板读写与自写防回环只存在于单一平台适配层；页面 / ViewModel 禁止直接调用系统剪贴板 API。
  2. **全异步非阻塞**：UI 线程永不执行阻塞 FFI、大文本哈希或磁盘 I/O；历史列表只绑定轻量投影并有界缓存。
  3. **延迟渲染粘贴预留（Desktop）**：底层多表示模型支持未来在系统声明格式占位，在真正粘贴时再触发 Lazy Fetch；当前默认仍由显式“确保就绪”后写入系统剪贴板提供确定性体验。
  4. **可控内存常驻**：日志 / 历史等重页有可见性门控与空闲回收；不可见期间不轮询 Core；日志页只消费独立日志层的查询接口。
* **两端能力不默认对等**：Windows、Android、macOS 的可见能力由各自外壳文档定义；Core 能力按策略与宿主模式启用，不在 UI 层假设三端完全相同。

# 3) 技术实现：密码学、组网与线协议详细规范

> **权威范围**：本章是身份与密码学握手、`iroh 1.x` 组网、`cb/ctrl/1` 与 `cb/blob/1` 线协议的唯一权威规格。Core 的模块、运行时、存储与 UniFFI 控制面实现见 [ClipBridge项目核心文档.md](ClipBridge项目核心文档.md)；顶层决策见 [docs/architecture.md](docs/architecture.md) 与 [ADR-012](docs/adr/012-architecture-reset.md)。
>
> **约定**：字符串字面量 `"..."` 均为 ASCII 域分离标签，按字节拼接且不含 NUL；`||` 表示字节串接；多字节整数在密码学 AAD / 拼接中一律大端；CBOR 整数按 RFC 8949 自身编码；`bytes(n)` 为定长字节串；`BLAKE3(...)` 为默认 32 字节输出的 BLAKE3 哈希；`BLAKE3-Keyed(k, m)` 为 BLAKE3 keyed mode；`BLAKE3::derive_key(ctx, m)` 为 BLAKE3 的 KDF 模式；`CSPRNG(n)` 为 n 字节密码学随机数。

## 3.1 三层密钥体系与身份治理

### 3.1.1 密码原语与编码

| 用途 | 规格 |
|---|---|
| 内容寻址与完整性根 | **BLAKE3**（32 字节输出）；大对象以 bao-tree `BlockSize(4)`（16 KiB 验证组）验证，见 §3.5。 |
| 子密钥派生 | `BLAKE3::derive_key(context, material)`，`context` 为固定 ASCII 标签，输出 32 字节。 |
| 对称认证加密 | **XChaCha20-Poly1305**（24 字节 nonce + 16 字节 tag）；SpaceKey 包裹、OpLog 出站载荷、身份迁移包等均使用它并各自带域分离 AAD。 |
| 账号证明（aPAKE） | **OPAQUE**（Ristretto255 + TripleDh（SHA-512）套件），KSF 使用 **Argon2id**；角色与参数见 §3.3.5。 |
| 设备签名 / 身份 | **Ed25519**；公钥原始 32 字节即 `EndpointId` / `DeviceId`。 |
| 口令派生 | **Argon2id**（`v=0x13`、type ID）；账号根密钥参数为 `m=64 MiB, t=3, p=1`，输出 32 字节。 |
| 线协议编码 | **CBOR（RFC 8949）**，整数键映射；外层流帧为 `u32be` 长度前缀；见 §3.4.1。 |

约束：所有私钥、口令、口令派生密钥与恢复密钥只存在于内存或 OS Keystore；不得写入普通文件、数据库、日志、崩溃转储或遥测。Core 退出或 Profile 锁定时对其清零（zeroize）。算法与参数变更视为协议不兼容变更，必须提升协议版本或能力位并重新验证矢量。

### 3.1.2 DeviceKey 与 Profile 身份

* **每个 Profile 独立一份 Ed25519 `DeviceKey`**：首次初始化时由 `CSPRNG(32)` 生成 32 字节种子；每个 Profile 独立生成，同机多账号在网络层不可关联。切换 Profile 时停止旧 Profile 的 Endpoint 与 MeshManager，再以新 Profile 的设备密钥启动。
* **Keystore 命名空间**：`clipbridge/profile/<profile_id>/device_key`。Shell 的 OS Keystore 适配层负责生成 / 读取 / 删除，并在启动时经受控入口将种子注入 Core；Core 只在内存持有，不直接访问 OS 密钥库文件。
* **公钥即身份**：Ed25519 公钥的原始 32 字节就是 `EndpointId` 与 `DeviceId`，也是 iroh Endpoint 的传输身份。`device_name` 只是可变展示名，不参与身份、授权或信任判定；自报设备名不能抢注身份。
* **短指纹（仅用于展示）**：可在设备列表显示 `lowerhex(BLAKE3("cb-device-fp" || device_id)[0..8])`；信任判定与数据门禁只使用完整 32 字节 `EndpointId`。设备名与短指纹都不得替代 OPAQUE / 信道绑定。
* **私钥导出边界**：`DeviceKey` 只在用户显式发起并经重新认证的加密身份迁移包中导出（§2.2.6）；数据备份、日志、诊断包与控制面 DTO 永不包含私钥。
* **身份恢复后果**：数据备份恢复到新设备会生成新 `DeviceKey` / `EndpointId`，对端必须重新配对；只有加密身份迁移包恢复才会保留原 EndpointId 与既有信任关系。

### 3.1.3 AccountRootKey（ARK）

* **规范化账号标识**：`canonical_account_uid = UTF-8(lowercase_unicode(NFKC(account_uid).trim()))`，其中小写为与区域设置无关的 Unicode 默认小写转换。空串、含控制字符或规范化后长度超出 `1..=254` UTF-8 字节的标识无效。展示名可保留原始大小写，但所有设备必须使用同一规范化结果；不同账号标识产生不同盐，账号口令可能相同。
* **派生**：

```text
salt = BLAKE3("cb-ark-salt" || canonical_account_uid)
ARK  = Argon2id(password_utf8, salt,
                m = 65536 KiB, t = 3, p = 1, version = 0x13, type = Argon2id,
                output_len = 32)
```

* `password_utf8` 对用户输入口令仅做 **Unicode NFKC 规范化**后取 UTF-8 字节，不做大小写折叠、不 trim 掉用户有意输入的首尾空格。创建 Profile 与修改口令时 Core 强制校验门槛：规范化文本 Unicode 标量值数量 **≥ 12**、UTF-8 字节数 **≤ 256**、无控制字符/退化序列，且按 [ADR-003](docs/adr/003-account-password-entropy.md) 粗估熵 **≥ 60 bit**；**解锁路径**输入上限放宽至 **1024 UTF-8 字节**且不设强度门槛（只做核验）。口令与 ARK 均不落盘、不写入日志；Core 解锁账号时派生 ARK 并仅在内存使用，锁定时 `zeroize` 清零。
* **用途**：① 作为 §3.3.5 中 OPAQUE 的确定性注册材料根；② 作为 §3.1.5 中 SpaceKey 的账号侧包裹 KEK 根；③ 未来云端同步的账号根密钥（后续扩展）。ARK 不直接出现在线上，也不作为会话密钥。`account_id_hash` 由 §3.3.4 从规范化账号标识派生，不从 ARK 派生。
* **口令变更**：改密码会改变 ARK；不改变 DeviceKey、EndpointId、SpaceKey 字节。改密码后的设备必须重新包裹 SpaceKey 的账号侧包裹；所有参与设备必须使用同一新口令，否则 OPAQUE 会失败。详见 §3.1.6。

### 3.1.4 RecoveryKey

* 账号初始化时生成 **160-bit（20 字节）随机 `RecoveryKey`**，由 `CSPRNG` 产生；仅向用户展示用于离线保存，Core 不持久化其明文。
* 展示与输入编码统一采用 **Crockford Base32**（无填充，固定 32 字符，不含易混淆字符 `I/L/O/U`，可分组连字符展示；解码自动将 `I/L → 1`、`O → 0` 并忽略连字符与空白）；用户可将其存入密码管理器或离线介质。它属于 Profile 账号恢复密钥，不属于设备网络身份密钥。
* **每 Profile 独立 X25519 非对称恢复包裹**：创建 Profile 时，从 20 字节 `RecoveryKey` 派生静态 X25519 密钥对：
  ```text
  recovery_sk = x25519::StaticSecret::from(
    BLAKE3::derive_key("cb-recovery-x25519-sk", &recovery_key_20)
  )
  recovery_pub_key = x25519::PublicKey::from(&recovery_sk)   // 32 字节公钥
  ```
  `recovery_pub_key` 持久化于 `profile_policy` 的内部保留键 `account.recovery_pub_key`（不暴露给普通 `get_policy`/`update_policy`，**绝不持久化 `recovery_sk` 或 `RecoveryKey` 明文**）。因此设备在日常收敛新 `SpaceKey`（§3.1.6）时无需用户再次输入 `RecoveryKey` 也能重新密封生成本机 `wrapped_by_recovery`。
* `RecoveryKey` 只用于派生 `recovery_sk` 解开本机 `wrapped_by_recovery` 中的 `SpaceKey`；它不能单独完成 OPAQUE、不会替代账号口令。用户忘记口令时，显式经 `CoreAuthMode::RecoverWithKey` 提供 `RecoveryKey` 与新口令，解开所有 `SpaceKey` 后重派生新 ARK 并重新包裹 `wrapped_by_account`；详见 §3.1.6。
* 允许未来轮换 RecoveryKey：重新生成 20 字节、派生新的 `recovery_pub_key` 并重新密封 `wrapped_by_recovery`，`SpaceKey` 字节不变；轮换不改变 `space_epoch` / `space_key_id`。当前不要求自动轮换，但格式支持替换公钥。

### 3.1.5 SpaceKey 与双包裹

每个共享空间（`space_id`；当前范围只有 `"default"`）拥有独立随机 32 字节 **SpaceKey**：

```text
SpaceKeyRecord {
  space_id            : UTF-8 字符串（1..=64 字节）
  space_key           : [u8; 32]（CSPRNG 生成；只存于内存与密文包裹）
  space_key_id        : [u8; 16] = BLAKE3("cb-space-key-id" || space_key)[0..16]
  space_epoch         : u64      // 初始 0；仅在 SpaceKey 字节本身被轮换时 +1
  created_ms          : u64      // 该 SpaceKey 首次生成的设备时钟（毫秒）
  wrapped_by_account  : bytes    // 73 字节：0x01 || nonce(24) || ct(32) || tag(16)
  wrapped_by_recovery : bytes    // 105 字节 Sealed-Box（仅本机存储）：0x01 || ephem_pk(32) || nonce(24) || ct(32) || tag(16)
}
```

* **双包裹**：SpaceKey 明文 32 字节分别由账号侧对称 KEK 与恢复侧 X25519 Sealed-Box 加密；`SpaceKey` 以随机字节生成，不通过口令或 ARK 直接派生，因此改口令只需重做账号侧包裹。

```text
wrap_aad(kind, record):
  "cb-space-wrap"
  || u8(kind)                                // 1 = account, 2 = recovery
  || u16be(len(space_id)) || space_id
  || u64be(space_epoch) || u64be(created_ms) || space_key_id
  // 严禁将 account_key_epoch 放入此 AAD（确保改密不影响其他设备的 SpaceKeyOffer 解包）

wrap_account(ARK, record):                   // 输出 73 字节
  key   = BLAKE3::derive_key("cb-wrap-account", &ARK)
  nonce = CSPRNG(24)
  ct    = XChaCha20-Poly1305(key, nonce, plaintext = space_key, aad = wrap_aad(1, record))
  return 0x01u8 || nonce || ct               // 1 + 24 + 48 = 73 字节

wrap_recovery(recovery_pub_key, record):     // 仅本机存储，绝不上网；输出 105 字节
  ephem_sk = x25519::EphemeralSecret::random_from_rng(CSPRNG)
  ephem_pk = x25519::PublicKey::from(&ephem_sk)
  shared   = ephem_sk.diffie_hellman(&recovery_pub_key)
  require(shared.was_contributory())         // 拒绝小阶点 / 全零共享秘密
  key      = BLAKE3::derive_key("cb-wrap-recovery",
               shared.as_bytes() || ephem_pk.as_bytes() || recovery_pub_key.as_bytes())
  nonce    = CSPRNG(24)
  ct       = XChaCha20-Poly1305(key, nonce, plaintext = space_key, aad = wrap_aad(2, record))
  return 0x01u8 || ephem_pk.as_bytes() || nonce || ct   // 1 + 32 + 24 + 48 = 105 字节
```

  校验解包时先检查版本号 `0x01` 与固定长度（account 73 字节 / recovery 105 字节；恢复侧解包亦必须检查 `shared.was_contributory()`），用对应 KEK 解密并要求明文恰为 32 字节，重新计算 `space_key_id` 并比对；任何一步失败即拒绝该包裹，不得“尽力解析”。**注意：`account_key_epoch` 不参与 AAD**。
* **`space_epoch`**：初始为 0。它标识 SpaceKey 的密钥代次，不是包裹代次。改密码仅换 `wrapped_by_account`，**不递增** `space_epoch`；只有将来轮换 SpaceKey 字节（导致不同 `space_key_id`）时才递增。当前不执行 SpaceKey 轮换，但接收方必须能处理更高的 epoch。
* **`created_ms`**：取该 SpaceKey 首次在本地生成时的设备 UTC 毫秒时间；生成后随记录迁移，不因改密码、重包裹或收敛而改变。
* **本地持久化与线协议统一**：本地 `oplog.payload_blob` **落盘即以当前权威 `SpaceKey` 加密**（与线协议 `OpLogEntry.ciphertext` 共享完全相同的密文信封与 AAD，见 §3.4.4），同步时直接复制密文、零重加密。本地条目投影（`clipboard_items`、`item_representations`）与 Blob CAS 在当前范围为明文（受 OS 目录权限与全盘加密保护），LAN 传输由 QUIC TLS 1.3 端到端加密（§3.5.5）。

### 3.1.6 离线双初始化与确定性收敛

每台设备在创建或首次登录账号时都生成自己的随机 SpaceKey，不依赖中心服务，也无法在离线时知道其他设备已生成什么。两台设备首次在 `Trusted` 状态下相遇时，必须按以下全序收敛到唯一权威 SpaceKey：

1. **比较键**：`(space_epoch, created_ms, space_key_id)`（依次比较）。
   * `space_epoch` **较大者**胜出；
   * 相等时，`created_ms` **较小者**（更早初始化）胜出；
   * 仍相等时，`space_key_id` 按无符号字节字典序 **较小者**胜出。
2. **唯一性**：该全序对同一 `space_id` 产生唯一胜者；`space_key_id` 由 SpaceKey 派生，因此相等 `space_key_id` 视为同一密钥（极低概率哈希碰撞除外，此时视为协议异常并拒绝该对端记录）。
3. **交换与败方单事务原地重加密**：会话达到 `Trusted` 且对端具备剪贴板同步能力（§3.3.4）时，双方各自发送当前 `SpaceKeyOffer`（**仅携带 73 字节 `wrapped_by_account`，绝不传输 `wrapped_by_recovery`**）。收到合法且严格更优的记录时，接收方用 ARK 解开其 `wrapped_by_account` 并校验 `space_key_id`，然后在**单个 SQLite `BEGIN IMMEDIATE` 事务内**完成收敛：
   * 用本机旧 `SpaceKey` 解密本机尚未以胜方密钥封装的所有 `oplog.payload_blob`（并重算使用胜方 `space_key_id` 与新 CSPRNG nonce 的密文写回 `oplog.payload_blob`），**完整保留本机全部历史条目、已同步的第三方 origin 操作、pin 与 tombstone，零数据丢失且不清空 `oplog` / `sync_watermarks`**；
   * 用本机 `ARK` 与本机 `profile_policy` 中的 `account.recovery_pub_key` 重新封装 73 字节 `wrapped_by_account` 与 105 字节 `wrapped_by_recovery`，连同胜方的 `(space_epoch, created_ms, space_key_id)` 原子更新 `spaces` 行；
   * 提交后 `zeroize` 旧密钥并推进内存活跃密钥。若本地有多个空间未解或旧密钥缺失，事务全部回滚。收到的记录不优于本地时，不得替换，并以 `SpaceKeyAck(accepted=false, SPACE_KEY_NOT_NEWER)` 拒绝。
4. **确认**：接受方在持久化后返回 `SpaceKeyAck(accepted=true)` 并附 `key_check`（§3.4.4），发送方必须验证该值。`key_check` 失败、包裹无法解开或 `space_key_id` 不符时，双方不得进入 OpLog 同步；保留本地记录并等待重试 / 用户处理。
5. **收敛顺序**：SpaceKey 收敛完成前不得发送 `OpLogVector` / `OpLogBatch` / `SnapshotMeta`；`SpaceKeyOffer` / `SpaceKeyAck` 本身也不得在未 `Trusted` 时发送或处理。收敛后本地条目、Blob 与经原地重加密的 `oplog` 历史均保持完整，随后以相同的权威 `space_key_id` 直接交换 `OpLogVector` 与密文 `OpLogBatch`。
6. **改密码**：每台设备通过 `rotate_account_password` 在本地以旧 ARK 解开 `SpaceKey`（或经显式 `CoreAuthMode::RecoverWithKey` 走恢复路径），设定新口令并派生新 ARK，重做 73 字节 `wrapped_by_account` 并递增本机 `account.key_epoch`；`space_key`、`space_key_id`、`space_epoch`、`created_ms` 与 `wrapped_by_recovery` 均不变（且 `account_key_epoch` 不进入包裹 AAD）。`SpaceKeyOffer` 不是分发新口令的通道；其他设备须在各自本地更新口令。若已知 `Trusted` 对端在 `Hello`/`HelloAck` 中呈现不同的 `account_key_epoch` 且 OPAQUE 失败，返回 `Close(ACCOUNT_PASSWORD_ROTATED)` 并触发本机改密引导事件（不对未信任对端暴露该信号）。
7. **恢复**：忘记旧口令时，宿主**必须显式使用 `CoreAuthMode::RecoverWithKey`** 提供 `RecoveryKey` 与新口令（普通 `Unlock` 错密不得静默尝试恢复或重置）。Core 从 `RecoveryKey` 派生 `recovery_sk` 解开本机 105 字节 Sealed-Box `wrapped_by_recovery` 得到 `SpaceKey`，校验新口令满足门槛并派生新 ARK，重包 `wrapped_by_account` 并递增 `account.key_epoch`（`wrapped_by_recovery` 保持不变）。`RecoveryKey` 不参与 OPAQUE；恢复后设备按新口令与同账号设备完成 OPAQUE。
8. **轮换（未来）**：若 SpaceKey 字节变更，必须生成新随机密钥、`space_key_id` 与递增的 `space_epoch`，同时保留旧代密钥记录用于解密既有对象，直到旧代对象被迁移或回收；当前不实现轮换，但不得把 `space_epoch` 当作包裹版本号复用。

### 3.1.7 密码学对象的生命周期约束

* **初始化**：生成 / 载入 DeviceKey → 用户输入账号标识与口令 → 派生 ARK → 生成 RecoveryKey、随机 SpaceKey 与双包裹 → 持久化 Profile。ARK、RecoveryKey 与 SpaceKey 明文不落盘（`DeviceKey` 仅由 OS Keystore 保存，SpaceKey 仅以密文包裹保存，ARK 由输入口令在内存中派生）。具体原子性与首次启动流程由核心文档定义。
* **解锁 / 锁定**：解锁时派生 ARK、解开账号侧 SpaceKey 包裹并建立会话能力；锁定时清零 ARK、SpaceKey 明文、OPAQUE 会话密钥与任何 SAS 中间值，取消未认证握手；已建立的网络会话因失去密钥而关闭。Shell 在系统锁屏 / 休眠时上报以触发锁定（宿主模式见 §2.3）。
* **迁移包**：导出的 DeviceKey 种子与 Profile 仅以 §2.2.6 的独立迁移口令封装；导入后临时口令与明文密钥须清零。普通数据备份不含 DeviceKey / 信任库 / 地址簿，不能用于恢复旧 EndpointId。
* **零化与日志**：所有密钥、口令、OPAQUE 载荷、KeyConfirmation MAC、SAS、PairTicket nonce 不得进入持久化日志；需要诊断时只记录 EndpointId、错误码与会话阶段。

## 3.2 传输底座与 iroh 1.x 组网

### 3.2.1 Endpoint、Router 与 ALPN

* 每个**活跃 Profile** 只维护一个 `iroh::Endpoint`（底层 `noq` QUIC）。Endpoint 的传输密钥就是该 Profile 的 `DeviceKey`；不存在额外证书、CA 链或自建 TLS 层。`iroh` 以 RFC 7250 Raw Public Key 完成双向 TLS 1.3；握手完成即密码学确认对端 `EndpointId`。
* 通过 `iroh::protocol::Router` 按 ALPN 分发入站连接：

| ALPN | 处理器 | 职责 | 约束 |
|---|---|---|---|
| `cb/ctrl/1` | 控制面处理器 | Hello / OPAQUE / KeyConfirmation、心跳、SpaceKey 收敛、OpLog 同步、任务控制消息 | 每条连接仅一条长期双向控制流；元数据小帧，认证后单帧 ≤ 256 KiB。 |
| `cb/blob/1` | 数据面处理器 | `BLAKE3 + bao-tree` 区间字节流（剪贴板 Lazy Fetch 与任务文件） | 只对当前 `Trusted` 且与控制会话绑定的对端开放；不承载业务控制消息。 |

* **不注册其它 ALPN**；未知 ALPN 由 iroh 拒绝。**不引入 `iroh-docs` / `iroh-gossip`**，不依赖任何外部状态同步或 gossip 协议。
* **不做 TCP fallback**：没有明文 TCP 旁路，没有自定义 TLS 或 `quinn` 手动端点。QUIC 不可达时表现为传输失败、退避或离线，而不是切换到另一传输。
* Endpoint 在以下情况重建：Profile 切换、DeviceKey 变化、Relay 配置变更需要重建、应用关闭；**不得为每条业务连接重建 Endpoint**。对端身份与路由只由 `EndpointId` 决定，IP / 端口变化不改变身份。
* 入站连接首先由 iroh 完成 TLS 公钥认证；Router 处理器只负责把连接交给 MeshManager。认证完成前不读取任何业务帧；`EndpointId` 等于本机时拒绝连接（自连接）。

### 3.2.2 mDNS 零配置 LAN 发现

* 启用 `iroh` 的 mDNS 局域网发现（可按 Profile 策略关闭），发现结果只提供“端点身份 + 可达地址”候选；是否连接、是否信任由后面的握手与策略决定。mDNS 为零配置 LAN 直连提供入口，不依赖外部服务。
* **隐私红线**：Core 不得把 `account_id_hash`、账号口令派生值、任何账号派生标签、策略开关、设备展示名、信任状态或 SpaceKey 信息写入 mDNS 广播 / TXT。发现数据只包含端点可达性所必需的内容；同账号判定在 TLS 内由 §3.3 完成。
* 发现到未信任设备不产生任何数据发送；候选连接仍须通过 OPAQUE、EKM 绑定与信任准入。不得用 mDNS 标签做“同账号自动信任”或“同账号过滤”的授权依据。
* mDNS 只是线索：可能过时、伪造或被抑制。Core 不得因发现结果而修改信任库或地址簿；只有经过认证的会话才能沉淀地址簿条目（§3.2.5）。由 mDNS 引发的拨号受 §3.2.6 的并发与退避约束。

### 3.2.3 QNT、QUIC Multipath 与自托管 Relay

* **NAT 穿透**：跨子网 / 公网场景使用 `iroh 1.x` 的 QUIC 原生 NAT 穿透（QNT）与 Relay 协调；先可经 Relay 建立加密连接，随后在可打洞时升级为直接的 QUIC 路径。打洞、路径选择与迁移由 `iroh` / `noq` 负责，Core 不实现第二套打洞协议或自定义 TCP 中继。
* **QUIC Multipath / 连接迁移**：Wi-Fi ↔ 5G、换 IP、多网卡切换由 QUIC 路径与 `iroh` 连接管理兜底；对端身份仍是原 `EndpointId`。路径迁移不等于新会话；Core 不应仅因宿主报告网络变化就清空信任或终止可迁移的传输。真正的连接断开才进入退避与重连流程。
* **Relay 配置**：Profile 策略固定三种模式：

| 模式 | 语义 |
|---|---|
| `Disabled` | 纯 LAN / 直连（使用 mDNS 与地址簿中的直连地址），不配置 Relay；跨网无直连路径时表现为不可达。 |
| `Custom(urls)` | 只使用给定的一组自托管 `iroh-relay` URL（每个 URL 使用 iroh `RelayUrl` 规范；公网部署必须 TLS）；不回退到任何内置 / 公共 Relay。 |
| `Default` | 使用 iroh 的默认 Relay 配置（用于无自建 Relay 时的跨网引导与回退）。 |

* **默认与同意**：未显式配置的 Profile 按 `Disabled` 行为运行；切换到 `Default` 或新增 `Custom` 必须由用户在设置中显式确认，不得静默启用第三方 Relay。Relay 配置属于 Profile 策略，变更由 Core 持久化并发出变更事件；需要重建 Endpoint / 会话时由 Core 受控执行，不静默回退到未配置的模式。
* **网络策略归属**：`NetworkPolicy { mdns_enabled, relay: RelayConfig }` 属于 `ProfilePolicy`（而非启动期静态 `CoreConfig`），由 `get_policy` / `update_policy` 热读取与修改并触发 `PolicyUpdated`（如需重建 Endpoint / 重新注册 Relay，由 Core 受控平滑切换，不破坏已认证会话或强制销毁 `CoreClient`）。
* **无状态中继与 `tools/relay/` 运维边界**：`iroh-relay` 仅转发端到端加密的 QUIC 密文，不持有账号 / 设备密钥，不落盘业务数据；它能看到必要的连通性元数据，但无法读取剪贴板、OpLog 或文件内容。`tools/relay/` 提供自托管部署模板与说明，必须满足最小运维与安全基线：① 公网入口强制启用 TLS 1.3（反向代理透传 HTTPS / HTTP/1.1 Upgrade / WebSocket）；② 部署层提供访问控制或连接/带宽限流策略，防止未授权公网滥用（白嫖）；③ 明确锁定与客户端 `iroh 1.x` 协议兼容的 `iroh-relay` 版本；④ 客户端对 `RelayConfig::Custom(urls)` 按列表依次尝试并在健康/诊断输出中暴露**逐 URL 连接诊断**（仅含脱敏 URL/状态/错误码）。
* 双方必须有可用的共同路径（直连或共同 Relay）才能建立会话；不具备时是传输层“不可达 / 离线”，不是控制面 Close 错误。Relay 本身不是账号或信任的根。票据 / 地址簿中的 relay URL 同样受当前 `relay_mode` 过滤，不得绕过 `Disabled` 或 `Custom` 列表静默使用未授权 Relay。

### 3.2.4 `PairTicket` 与 `cb-pair://...`

**用途与方向**：票据由“等待被扫描的设备”（出票方 / 被拨号方）生成；扫描方从票据获得被拨号方的 `EndpointId` 与网络路径并作为连接发起方拨号。票据是**一次性连接引导**，不是信任凭证、不是会话票据、不携带口令。

```text
PairTicket = CBOR map {
  1: v             : u8       = 1
  2: endpoint_id   : bytes(32)          // 出票方的 DeviceKey 公钥
  3: direct_addrs  : [text]             // 0..=8 条规范 ip:port 或 [ipv6]:port 文本（不带协议前缀/主机名）
  4: relay_urls    : [text]             // 0..=4 个 iroh RelayUrl；公网需 TLS
  5: issued_at_ms  : u64
  6: expires_at_ms : u64
  7: nonce         : bytes(32)          // CSPRNG；防重放的一次性票据标识
  8: sig           : bytes(64)          // 出票方 DeviceKey 对 "cb-pair-ticket" || canonical_cbor(map{1..=7}) 的 Ed25519 签名
}

URI = "cb-pair://" || base64url_nopad(canonical_cbor(PairTicket))
```

* **编码限制与离线验签**：`PairTicket` 的 CBOR 总长 ≤ 1024 字节，URI ≤ 2048 字符；base64url 使用 RFC 4648 §5 字母表且**无填充**；CBOR 使用确定编码（明确长度、整数键按升序）。`direct_addrs` 至多 8 条合法套接字地址文本（去重，不带主机名）；`relay_urls` 至多 4 条合法 URL（公网为 `https://`，仅开发测试配置可允许 `http://`，长度 ≤ 512 字节且不含 userinfo/fragment）。解析方必须校验字段约束并用键 2 的 `endpoint_id`（32 字节 Ed25519 公钥）验证键 8 `sig` 对 `"cb-pair-ticket" || canonical_cbor(map{1..=7})` 合法；版本不符、截断、超限、尾随数据或验签失败统一返回 `InvalidPairTicket`。
* **有效期**：`issued_at_ms <= expires_at_ms <= issued_at_ms + 3_600_000`；**默认 TTL 600 秒（10 分钟），允许范围 `[60, 3600]` 秒**。双方接受的时钟偏差窗口为 ±120 秒；超出窗口、已过期或 `endpoint_id` 不为 32 字节的票据无效。票据编号 / 防重放标识就是 `nonce`。
* **Relay 模式不被票据改写**：票据里的 `relay_urls` 是拨号候选，不改变当前 Profile 的 `relay_mode`。`Disabled` 下忽略这些 Relay、只尝试直连；`Custom` 只使用列表内与之匹配的 URL；`Default` 才可按票据 / 地址簿使用默认或票据给出的 Relay。若没有可用路径，UI 应提示用户显式启用 / 配置 Relay，不得静默启用。
* **两阶段防重放规则**：出票方在内存中维护已签发票据状态表（上限 8 张；过期 + 120 秒后清除；重启后内存票据全部失效），每张票据状态为 `Unused → Reserved → Consumed`。连接发起方在其 `Hello` 中附 `pair_ticket_nonce`（§3.3.4），出票方校验：
  * 不存在或已过期 → `Close(PAIR_TICKET_INVALID)`；
  * 处于 `Consumed` 或已被另一正在进行握手的连接占为 `Reserved` → `Close(PAIR_TICKET_REPLAYED)`；
  * 处于 `Unused` → 原子标记为 `Reserved` 并绑定当前控制连接，继续握手。
  * **消费与释放边界**：仅当该连接进入 **`KeyConfirmation` 成功** 或发生明确认证失败（`OPAQUE_FAILED` / `KEY_CONFIRM_FAILED`）时，才将 `Reserved` 永久转为 `Consumed`；若连接在到达 OPAQUE 认证前因纯网络/传输瞬断结束（且未超时），则释放回 `Unused` 允许同次扫码自动重拨。
  * 扫描方自身也应记录已消费的票据 nonce（防止重复拨号）；票据过期后不得重试。用同一票据重复握手不得到第二次成功。
* **不是信任**：即使票据合法且完成连接，也仅表示“到达了票据上的 EndpointId”；仍必须完成 OPAQUE + EKM 绑定 + KeyConfirmation + 信任准入。票据中的 relay / 地址仅用于拨号；扫描方必须 TLS 校验实际连接的对端 `EndpointId` 与票据一致。不得因携带票据就跳过 SAS 或自动写入信任库。
* **票据内容红线**：不包含 `account_id_hash`、口令派生字段、设备展示名、策略、SpaceKey 或 OPAQUE 材料。票据被篡改最多导致扫描方连到错误端点并由 TLS / OPAQUE / SAS 发现，不得被当作免认证通道。

### 3.2.5 持久化地址簿

* Core 在 Profile 内持久化已知 **`Trusted`** 设备的端点地址簿（DDL、压缩与淘汰归核心文档）：至少包括 `EndpointId`、经过信任后记录的展示名、最近可用的直连地址、home relay 列表与最近成功认证 / 使用时间。地址与 relay 都是**可达性线索**，不是身份或授权依据。
* 写入来源只能是成功完成认证并进入 `Trusted` 的连接、用户确认的票据配对，或身份迁移包恢复；仅凭 mDNS 发现或未认证的 Hello 不得写入。地址簿不跨 Profile 共享。
* 直连地址是短期线索：最近一次成功使用超过 7 天（或多次连续拨号失败）的直连地址应视为过期并重新发现；relay URL 在用户策略未变更且对端仍可用时保留。`Revoked` 或未信任后，删除其地址簿条目（`Revoked` 信任记录本身保留以继续阻止）。
* 地址簿只用于拨号与快速重连；每次新连接都重新执行完整握手。任何地址变化都不改变对端 `EndpointId`。对端离线时，任务仍可留在 `Queued`，由地址簿 / mDNS / Relay 后续重连触发。
* 保存身份迁移包时可选择包含地址簿（§2.2.6）；普通数据备份不包含地址簿与信任库。

### 3.2.6 全局唯一 `MeshManager`

每个活跃 Profile 只有一个 `MeshManager`，它是 Endpoint、控制会话、信任门禁与地址簿的单一治理者；不得出现第二套会话管理、并行拨号状态机或按业务域自建的连接池。

**槽位与 epoch**

* 以对端 `EndpointId` 为键维护唯一槽位。槽位包含：`session_epoch: u64`（初始 0；每次安装新的已认证控制会话时 +1）、当前控制会话句柄、受控的 `cb/blob/1` 子连接集合、候选握手、拨号退避 / 熔断状态与信任缓存（权威信任仍来自 Core 信任库）。
* 槽位内同一时刻只能有一个**当前控制会话**。会话被替换后，旧会话及其 Blob 连接必须关闭 / 取消；旧的连接断开、超时或迟到的异步事件都携带其 `session_epoch`，当纪元小于槽位当前值时一律丢弃，**不得把已重连在线的对端误标为离线**。epoch 为进程内单调值，不持久化；进程重启后不存在旧事件。
* 只有完成 §3.3 全部步骤（OPAQUE + KeyConfirmation）的候选会话才可安装为当前会话；未认证候选不得影响当前会话。

**双拨与并发候选的确定性裁决**

当同一对端同时存在多个已认证候选（双方同时拨号或拨号重试竞态）时，双方用同一规则选出唯一当前会话；比较对象为已通过 KeyConfirmation 的候选：

```text
priority(candidate) = (
  initiator_is_smaller_endpoint_id,   // 1 if QUIC 发起方是两边 EndpointId 字典序较小者，否则 0
  initiator_hello_nonce,              // 发起方 Hello 中的 32 字节 nonce
  responder_hello_nonce               // 响应方 HelloAck 中的 32 字节 nonce
)
```

按上述元组做字节字典序比较，优先级高者保留。也就是：**字典序较小 EndpointId 发起的连接优先**；若同一方并发多条，以握手 nonce 元组的确定性结果打破平局。当前会话优先级低于新候选时，新候选安装并使 epoch +1，旧会话以 `Close(SESSION_SUPERSEDED)` 关闭；当前优先级更高时，新候选以 `Close(DUPLICATE_SESSION)` 关闭。双方都按同一规则收敛，重复建连只会留下一个当前会话。

**拨号、退避与熔断**

* 只有槽位没有当前会话，或当前会话被确认失败后，才发起新的主动拨号；候选握手不得终止仍在工作的当前会话。入站连接始终可被接受（用于对端拨入或当前会话恢复）。
* 传输 / 拨号失败采用指数退避：初始 1 秒，每次 ×2，上限 60 秒；每次延时叠加 ±20% 的随机抖动，避免同时重连风暴。成功认证、宿主报告网络变化、用户手动重试或收到该对端成功入站认证会话时重置退避。
* **熔断**：连续 6 次拨号失败后打开熔断器 300 秒，暂停对端主动拨号；到期后以一次探测尝试（仍带退避 / 抖动）恢复。入站认证成功可立即复位。认证失败（`AUTH_ACCOUNT_MISMATCH` / `OPAQUE_FAILED` / `KEY_CONFIRM_FAILED`）不是瞬时故障：停止对该对端的自动拨号，直到用户重新确认 / 重新配对、账号 / 口令改变、网络变化后的用户触发或新的成功入站认证会话；不得以高频自动重试轰炸错误账号对端。
* 所有计数、退避与熔断都只属于当前 Profile / 当前对端槽位；不得用全局粗锁阻塞其它对端的连接与 UI 读取。

**心跳**

* 已认证的控制会话空闲时发送 `Ping`（建议空闲 15 秒后），期望 5 秒内收到 `Pong`；连续 3 次失败按传输失败处理并关闭会话。心跳只允许在 KeyConfirmation 之后发送；预认证阶段没有心跳。
* 心跳超时不等同于撤销信任；会话关闭后由退避 / 槽位规则重连。任务与剪贴板传输在会话消失后进入等待 / 重新排队，不把传输任务永久标为失败。

**信任联动与子连接**

* 信任被撤销时，立即以 `Close(TRUST_REVOKED)` 关闭该对端的当前控制会话（若可达）并取消其 Blob 连接与在途请求；信任被批准时触发 SpaceKeyOffer / OpLogVector 的发送（§3.4.8）。信任判定只来自 Core 信任库，MeshManager 不自行修改。
* `cb/blob/1` 连接是当前控制会话的从属资源：只允许在双方 `Trusted` 且当前控制会话已认证后建立；控制会话被替换 / 关闭 / 信任被撤销时，对应 Blob 连接必须关闭并由传输层按已验证组续传。数据面的会话授权证明见 §3.5.1。

**关闭**

* 每个 MeshManager 拥有独立的 `CancellationToken`；关闭信号不得经可能被业务命令挤满的队列投递。关闭流程：取消 token → 停止接受 / 拨号 / 定时器 → 对当前会话尽力发送 `Close(GOING_AWAY)` 并在有界时间内 flush → 取消所有 Blob 流、关闭连接与 Endpoint → 等待内部任务退出。
* 关闭期间不产生新的“在线”事件；FFI 的关闭闸门保证 `shutdown()` 返回后不会再有回调触达宿主。旧会话 / 旧 epoch 的迟到回调一律丢弃。

## 3.3 字节级安全握手（OPAQUE + iroh RFC 5705 EKM 信道绑定）

### 3.3.1 握手总时序

设 `I` 为 QUIC 连接发起方，`R` 为响应方；两端在 TLS 后都已知 `(local_id, remote_id)`。另设 `C` 为 OPAQUE Client、`S` 为 OPAQUE Server，角色只由 §3.3.5 的 `EndpointId` 字典序决定，**与连接发起方向无关**。

```text
1. QUIC / TLS 1.3（RFC 7250 Raw Public Key）完成双向认证
   → 两端获得对端 EndpointId，并按 §3.3.2 导出 tls_ekm_32
2. I 打开 cb/ctrl/1 的唯一控制流（10 秒预认证计时开始）
   I → R : Hello       （min/max version、capabilities、device_name、nonce、account_id_hash，可选票据 nonce，仅已知 Trusted 可选 account_key_epoch）
   R → I : HelloAck    （选定的 version、能力交集、nonce、device_name、account_id_hash，仅已知 Trusted 可选 account_key_epoch）
3. OPAQUE（C = 较小 EndpointId，S = 较大 EndpointId）
   C → S : OpaqueMsg1
   S → C : OpaqueMsg2
   C → S : OpaqueMsg3
4. 派生 opaque_session_key 与 bind_key（§3.3.5）；C 发送 KeyConfirm（role_tag = 0x01）
   S 依次验证 OpaqueMsg3 与客户端 KeyConfirm，再发送 KeyConfirm（role_tag = 0x02）
   C 验证服务端 KeyConfirm
5. 进入信任准入（§3.3.7）：Unknown → PendingTrust → Trusted / Revoked
```

* 顺序约束：每条新控制流的第一条**握手类**消息必须是 `Hello`；`HelloAck` / `OpaqueMsg*` / `KeyConfirm` 只有在规定前驱到达且方向正确时才可接受，否则以 `Close(PROTOCOL_ERROR)` 终止。首条消息若是数据类消息（如 `TaskOffer`），按 §3.3.8 丢弃并计数，不当作握手消息处理；未知消息类型按 §3.4.2 忽略。
* OPAQUE 角色可能不同于连接角色（例如 `I = S` 或 `R = C`），此时 `OpaqueMsg1` 由 `C` 在其发送 `HelloAck`（若 `C = R`）或收到 `HelloAck`（若 `C = I`）之后发送。
* 握手成功后，`cb/ctrl/1` 的控制流复用为长期控制流；`cb/blob/1` 连接按 §3.5.1 另行建立。**每个控制连接都重新执行完整握手**，不使用 PSK 恢复、会话票据或 0-RTT 跳过步骤。
* 方向 / 消息类型 / 字段的线格式以 §3.4.3 为准；本节定义语义与密码学绑定。

### 3.3.2 TLS EKM 信道绑定

在控制连接上、发送 `Hello` 之前，双方都必须从该 `iroh` QUIC 连接导出 32 字节信道绑定材料：

```rust
let mut tls_ekm_32 = [0u8; 32];
connection.export_keying_material(&mut tls_ekm_32, b"cb-ekm", &[])?;
```

* `connection` 是承载 `cb/ctrl/1` 控制流的 `iroh::endpoint::Connection`；标签固定为 `"cb-ekm"`，context 为空切片 `&[]`，输出缓冲恰为 32 字节。
* 导出失败视同传输层失败：不发送 `Hello`、不进入 OPAQUE，直接终止本次连接；不得以全零缓冲、可预测值或空值继续。
* 该 32 字节随后进入 `KeyConfirm` 与 SAS 的输入，见 §3.3.6、§3.3.7。这样任何中继拼接、跨连接转录或非同一 TLS 通道的会话都无法通过验证。
* 数据面 `cb/blob/1` 的会话绑定使用控制会话密钥派生的会话授权证明（§3.5.1），不使用本节的 `tls_ekm_32`；两者不互相替代。

### 3.3.3 预认证硬上限与资源预算

以下限制是协议的一部分，不得以“对端可信后就放宽”或配置项关闭：

| 限制 | 规则 |
|---|---|
| 预认证阶段 | 从 `cb/ctrl/1` 控制流打开（第一条 `Hello` 之前）到双方均验证 `KeyConfirm` 完成；**硬超时为 10 秒**。超时以 `Close(HANDSHAKE_TIMEOUT)` 终止（若连接仍可写）；CPU 上的 KSF 排队时间计入这 10 秒。 |
| 预认证单帧 | CBOR 帧负载 ≤ **64 KiB**；先检查 4 字节长度前缀再分配内存。超限 → `Close(FRAME_TOO_LARGE)`，不得尝试截断后继续。 |
| 认证后单帧 | 控制面单帧负载 ≤ **256 KiB**；超限 → `Close(FRAME_TOO_LARGE)`。 |
| 对端字符串 | `Hello` / `HelloAck` 的 `device_name` 最多保留 64 个 UTF-8 字节，在字符边界截断；控制字符与非法 UTF-8 编解码失败时替换 / 丢弃。设备名只作展示，**不得写入持久化日志**；只有在 `Trusted` 之后才允许作为展示名持久化到信任记录。 |
| 保密字段 | `account_id_hash`、OPAQUE 载荷、`KeyConfirm` MAC、SAS、票据 nonce、口令 / 密钥永不进入持久化日志、崩溃转储或遥测。 |
| 每对端候选 | 同一 `EndpointId` 同时最多 1 个预认证控制连接；全局未认证控制连接上限初值 32。 |
| KSF 资源 | OPAQUE KSF 只能通过有界 CPU 槽位（初值 4，且不阻塞异步运行时）；超出队列仍受 10 秒总预算约束。资源耗尽或超过并发上限 → `Close(PREAUTH_LIMIT_EXCEEDED)`。 |

握手失败后清除该候选的临时密钥、nonce 与 SAS；不得留下“半认证”信任条目。10 秒超时按单调时钟计算，不因收到缓慢帧而重置。

### 3.3.4 Hello / HelloAck 与账号标识哈希

* **版本协商**：`Hello` 携带 `min_protocol_version` 与 `max_protocol_version`；当前两端都发送 `1 / 1`（与 ALPN `cb/ctrl/1` 对齐）。双方取区间交集并选择其中最高共同版本；无交集 → `Close(UNSUPPORTED_VERSION)`。`HelloAck` 返回 `selected_version` 与能力交集。当前只接受共同版本 1；未知的非关键扩展字段按 §3.4.1 忽略。Hello / HelloAck 固定使用当前信封；后续消息使用协商版本的线格式，当前即为本章格式。
* **账号标识哈希**：

```text
account_id_hash = BLAKE3("cb-acct" || canonical_account_uid)
```

  它是 32 字节、跨设备稳定、与 ARK 无关的账号快速识别值。`Hello` 与 `HelloAck` 都携带它，双方以常时间比较校验；不一致 → `Close(AUTH_ACCOUNT_MISMATCH)`。它**只在已认证的 TLS 连接内传输**：不得出现在 mDNS、`PairTicket` / QR、日志、地址簿、崩溃报告或遥测中。它只是快速失败与诊断提示，**不是**认证或授权依据；哈希相等仍必须完成 OPAQUE、KeyConfirmation 与信任判定。
* **nonce**：每端为每条控制连接生成新的 32 字节 `CSPRNG` nonce；发起方放进 `Hello`，响应方放进 `HelloAck`。它们进入 KeyConfirmation 与 SAS。不得为零、不得复用、不得从时间戳派生。
* **能力位**：`capabilities` 是 u64 位图；位 `n` 的值为 `1 << n`。两端各自发送本地能力，`HelloAck.capabilities` 返回双方交集；接收方忽略未知位。当前实现必须置位 BIT0–BIT3，必须不置位 BIT4：

| 位 | 名称 | 语义 | 当前实现 |
|---|---|---|---|
| BIT0 | `CLIPBOARD_MULTI_MIME` | 多表示剪贴板（RichText / Image / FileList 与多表示条目） | 必须置位；缺失时剪贴板同步只允许单一 `text/plain` 的文本条目，其余条目不发送。 |
| BIT1 | `OPLOG_VECTOR_SYNC` | Per-Origin Version Vector 的 OpLog 增量同步 | 必须置位；缺失时**不进行任何剪贴板 OpLog / SpaceKey 同步**（握手与任务仍可独立工作）。 |
| BIT2 | `TASK_TRANSFER` | 定向文件任务消息与拉取 | 必须置位（当前实现完整支持）；缺失时不得发送任务消息，本地任务到该对端以 `TASK_UNSUPPORTED` 失败；收到任务消息回 `Error(CAPABILITY_REQUIRED)`。 |
| BIT3 | `BAO_MULTI_RANGE` | 一次传输多条流 / 一个请求集合多个 16 KiB 组区间 | 必须置位；缺失时每次传输只允许 1 条 `cb/blob/1` 流、每个 `BlobRequest` 只请求覆盖完整对象的一个连续区间。 |
| BIT4 | `SNAPSHOT_BOOTSTRAP` | 快照引导（`SnapshotMeta` 及后续扩展） | **当前必须不置位**；当前收到 `SnapshotMeta` 必须忽略并计数，不得启动快照逻辑。 |

* 能力缺失只影响对应特性，不得因此关闭会话；不得用未知能力位推断功能。`SpaceKeyOffer` / `OpLog*` 只在 BIT1 协商成功且已 `Trusted` 后使用；任务消息只在 BIT2 协商成功且已 `Trusted` 后使用。
* **设备名**：`device_name` 仅在展示层使用；按 §3.3.3 截断与清洗。不得作为身份、账号、权限或加密输入。UI 应同时显示由 EndpointId 派生的短指纹，避免同名混淆。
* **`pair_ticket_nonce`**：只有当连接发起方扫描了某张 `cb-pair://` 票据并主动拨打票据所有者时才携带；响应方（出票方）按 §3.2.4 校验并一次性消费。该字段为空 / 缺省表示普通拨号；不得用伪造值绕过票据规则。票据字段不参与 KeyConfirmation；票据不是信任。
* **`account_key_epoch`（仅对已知 `Trusted` 携带，防未认证 Oracle）**：**仅当**经 RFC 7250 TLS 认证的对端 `EndpointId` 在本机 `trusted_peers` 表中已处于 `Trusted` 状态时，`Hello`（键 8）与 `HelloAck`（键 6）才携带本机当前的 `account_key_epoch: u64`；对于 `Unknown`、`PendingTrust`、`Revoked` 对端**必须省略该字段**，确保不向陌生或未批准设备泄露任何改密状态。
* 双方都必须检查对方发送的 `HelloAck` 字段与预期一致（版本在自己的区间内、能力是自己能力的子集、账号哈希一致、nonce 正确）；不合法 → 以对应 Close 码终止。`Hello` / `HelloAck` 的 `id / re` 关联规则见 §3.4.3。

### 3.3.5 确定性 OPAQUE

* **角色**：比较双方 32 字节 `EndpointId` 的无符号字典序。**较大者为 OPAQUE Server（S），较小者为 OPAQUE Client（C）**。该分配与谁拨号、谁先发送 `Hello` 无关；两端都可从 TLS 身份独立计算，无需协商。服务器身份并不意味着授权或持久化账号，只决定 OPAQUE 消息方向。
* **实现锁定与套件**：精确锁定 **`opaque-ke = "=4.0.1"`**（RFC 9807）、`Ristretto255 + TripleDh<Ristretto255, Sha512>` 密码套件、内部线编码使用 **`postcard`**、确定性注册 PRNG 锁定 **`rand_chacha = "=0.3.1"`**（`ChaCha20Rng`）。
* **域分离派生与自定义 KSF**：禁止直接复用 raw `ARK` 作为 OPAQUE 口令输入。从 `ARK` 派生独立的 OPAQUE 口令与确定性注册 DRBG 种子；KSF 使用自定义 `Argon2idKsf` 实现 `opaque_ke::ksf::Ksf`（因 `opaque_password` 已源自 64 MiB 每账号加盐 `ARK`，此处采用 19 MiB 兼顾预认证 DoS 面）：

```text
opaque_password  = BLAKE3::derive_key("cb-opaque-password", &ARK)   // 32B，Ksf 输入
opaque_drbg_seed = BLAKE3::derive_key("cb-opaque-reg-drbg", &ARK)   // 32B，ChaCha20Rng 种子

// 自定义 Argon2idKsf 实现 opaque_ke::ksf::Ksf：
// Argon2::new(Algorithm::Argon2id, Version::V0x13, Params(m=19456 KiB (19 MiB), t=2, p=1, output=len(input)))
// 固定 16 字节域分离盐：b"cb-opaque-argon2"（exact 16 bytes）
```

* **确定性注册材料**：账号没有中心服务器；每台设备解锁后在内存中用 `mut rng = ChaCha20Rng::from_seed(opaque_drbg_seed)` 完整执行一次 RFC 9807 确定性注册生成 `(ServerSetup, ServerRegistration)` 并按 Profile 缓存于内存（锁定时 `zeroize`）：
  1. `ServerSetup::<CbOpaqueCipherSuite>::new(&mut rng)`；
  2. `ClientRegistration::<CbOpaqueCipherSuite>::start(&mut rng, &opaque_password)`；
  3. `ServerRegistration::<CbOpaqueCipherSuite>::start(&server_setup, reg_req, b"cb-opaque-cred")`；
  4. `ClientRegistration::<CbOpaqueCipherSuite>::finish(&mut rng, &opaque_password, reg_resp, ClientRegistrationFinishParameters::new(Identifiers::default(), Some(&ksf)))`；
  5. `ServerRegistration::<CbOpaqueCipherSuite>::finish(reg_upload)`。
  登录阶段两端统一传入 `Identifiers::default()`（`client = None, server = None`）与固定应用上下文 `context = Some(b"cb-opaque-ctx")`；连接登录期的客户端 / 服务端临时随机性必须使用真实 `CSPRNG`（每次连接重新生成）。**不可**跳过完整注册而手动拼接结构字段，以保证与 `opaque-ke 4.0.1` 的逐字节兼容性。
* **消息**：`OpaqueMsg1` 为凭证请求（KE1），`OpaqueMsg2` 为凭证响应（KE2），`OpaqueMsg3` 为最终化（KE3）。载荷按 `opaque-ke 4.0.1` 的线编码直接放入 CBOR `payload` 字段，不带有自定义认证或额外加密；消息方向固定为 C→S、S→C、C→S。每个载荷 ≤ 8 KiB，超出或无法解码 → `Close(OPAQUE_FAILED)`。
* **威胁模型诚实声明与入站 KSF DoS 防护**：由于无中心服务器且注册材料由共享 `ARK` 确定性派生，监听者观察到一次合法登录握手后仍可进行离线口令猜测（单次猜测需约 64 MiB + 19 MiB Argon2id 计算），**系统不宣称“传统 OPAQUE 服务端抗离线猜测”，抗离线猜测强度来自 ≥ 60 bit / 160-bit 强口令（[ADR-003](docs/adr/003-account-password-entropy.md)）**。此外，因为较小 `EndpointId` 固定扮演 OPAQUE Client（与拨号方向无关），入站响应方在角色上是 Client 时同样会在预认证阶段执行 KSF；因此预认证必须受每 `EndpointId` / 每来源并发 1、全局预认证上限 32、10 秒硬超时与有界 CPU 槽位（初值 4）严格约束。
* **会话密钥（禁用 `export_key`）**：`opaque-ke 4.0.1` 的 `ServerLoginFinishResult` **只返回 64 字节 `session_key`，没有 `export_key`**。因此两端在客户端 `finish` 与服务端 `finish` 成功后，严格使用同一 `session_key` 派生三把对称域密钥：

```text
opaque_session_key = BLAKE3::derive_key("cb-session", session_key.as_bytes())   // 32B
bind_key           = BLAKE3::derive_key("cb-bind-key", &opaque_session_key)     // 32B
blob_auth_key      = BLAKE3::derive_key("cb-blob-auth", &opaque_session_key)    // 32B
```

  三者均只在本次控制会话内于内存中使用；关闭、失败或替换会话时 `zeroize` 清零，不持久化、不跨连接复用。
* **失败语义与改密提示**：任何 OPAQUE 解码 / 验证失败、KSF 资源拒绝或方向错误，均在默认情形下以 `Close(OPAQUE_FAILED)`（资源拒绝用 `PREAUTH_LIMIT_EXCEEDED`）结束；例外：若对端在本机已处于 `Trusted` 状态且双方已交换 `account_key_epoch` 且不相等（§3.4.3 / §3.4.7），则以 `Close(ACCOUNT_PASSWORD_ROTATED)` 结束并向本地触发改密提示。任何情形均不得降级为“跳过账号证明”或“仅 TLS 认证”。账号哈希不匹配在 Hello 阶段即失败，不进入 OPAQUE。

### 3.3.6 双向 KeyConfirmation

`bind_key` 派生后，OPAQUE Client 立即计算并发送自己的 `KeyConfirm`；服务端验证 `OpaqueMsg3` 与客户端 `KeyConfirm` 后计算并发送自己的 `KeyConfirm`，客户端再验证服务端值。任一步失败 → `Close(KEY_CONFIRM_FAILED)`，不进入信任准入。

MAC 的精确定义（所有分量在位串中无歧义，ID / nonce / EKM 均为定长 32 字节）：

```text
base_transcript = min(idA, idB) || max(idA, idB) || tls_ekm_32 || client_nonce || server_nonce  // 160B

bind_mac(role_tag) = BLAKE3-Keyed(
  bind_key,
  "cb-bind" || role_tag || base_transcript
)

role_tag = 0x01u8 (OPAQUE Client) 或 0x02u8 (OPAQUE Server)
```

* `idA`、`idB` 是双方原始 32 字节 `EndpointId`；`client_nonce` 是较小 EndpointId（OPAQUE Client）在 `Hello` 或 `HelloAck` 中的 nonce，`server_nonce` 是较大 EndpointId 的 nonce。即使连接发起方与 OPAQUE Client 不同，映射仍按 OPAQUE 角色。
* 发送方使用**自己的** `role_tag` 计算；接收方按发送方角色重算并常时间比较。MAC 输出 32 字节，放在 `KeyConfirm.mac`。
* 该 MAC 同时绑定账号证明（`bind_key`）、双方传输身份、控制连接 TLS 通道（`tls_ekm_32`）与双方 nonces。即使攻击者知道账号口令并能在别处完成 OPAQUE，也不能把另一个 TLS 连接上的证明拼接到本连接；连接中继 / 转录尝试必然失败。
* 客户端与服务端都必须等待对方 MAC 校验通过后才能把会话视为已认证；校验顺序为服务端先验证客户端 MAC，再发送自己的 MAC。未见 `KeyConfirm` 成功前不得发出任何数据类消息。

### 3.3.7 6 位安全短码（SAS）与信任状态机

双方成功验证 `KeyConfirm` 后计算同一 6 位 SAS，用于 `ManualApprove` 的人工对照：

```text
sas_mac = BLAKE3-Keyed(
  bind_key,
  "cb-sas" || base_transcript
)
sas = format!("{:06}", u64::from_be_bytes(sas_mac[0..8]) % 1_000_000)
```

SAS 必须保留前导零（6 位十进制字符串），两端显示完全相同的值；不得把它发送给对端、写入日志或作为长期密钥。SAS 包含角色对称的 ID、EKM 与 nonces，因此任一环节不同（MITM、错误连接、口令被用于另一条会话）都会导致短码不一致。

```text
Unknown
  │ KeyConfirmation + account_id_hash 校验通过
  ▼
PendingTrust ──(用户确认 / AutoTrustSameAccount)──► Trusted
  │                                                        │
  └────────────(用户拒绝)────────────► Revoked ◄──(用户撤销)─┘
                                          ▲
                                          └─ 仅“解除撤销”可回到 Unknown，之后重新握手
```

| 当前状态 | 触发 | 下一状态 | 数据权限 |
|---|---|---|---|
| `Unknown` | KeyConfirmation 成功（首次见到该 EndpointId） | `PendingTrust`（Manual）或立即 `Trusted`（Auto） | 身份认证完成前 / 未信任时：无任何剪贴板、OpLog、任务、Blob 数据。 |
| `PendingTrust` | 用户在本地确认（Manual）或策略 `AutoTrustSameAccount` | `Trusted` | 仅在本地进入 `Trusted` 后允许数据；入站数据同样要求本地 `Trusted`。 |
| `PendingTrust` | 用户拒绝 | `Revoked` | 拒绝；关闭已建立的数据流量。 |
| `Trusted` | 用户撤销 | `Revoked` | 立即停止授权；关闭控制会话与 Blob 连接。 |
| `Revoked` | 用户显式“解除撤销” | `Unknown` | 仍需重新握手与（Manual 下）再次确认；不会自动恢复信任。 |

* **默认与选择**：`trust_policy` 默认 `ManualApprove`；`AutoTrustSameAccount` 必须由用户显式开启。`ManualApprove` 下两端各自展示同一 SAS，并在各自设备上本地确认；信任判定是单边的，但两端必须各自都进入 `Trusted` 才可能双向交换数据。每台设备对同一 `EndpointId` 在首次确认后不再要求人工确认；每次新会话仍要重新 OPAQUE + KeyConfirmation。已信任设备的 SAS 可不在主流程再次展示。
* **身份恢复的影响**：同一 DeviceKey（身份迁移包恢复）保持对端记录中的 `Trusted`；新生成 DeviceKey（数据备份恢复 / 重新安装）是新 EndpointId，从 `Unknown` 开始，对端必须重新批准。
* **自动信任的风险边界**：`AutoTrustSameAccount` 下，任何掌握账号口令的端点都会在 KeyConfirmation 后直接进入 `Trusted`；因此必须向用户显示强通知，并提供立即撤销入口。它不得作为默认值，也不得偷偷覆盖 `Revoked` 状态。
* **数据门禁**：在本地状态不是 `Trusted` 时，剪贴板元数据、OpLog、SpaceKeyOffer/Ack、任务消息与 Blob 请求一律不进入业务处理；收到时应丢弃并计数（无需为被丢弃的消息建立业务状态）。`Revoked` 对端的新会话在 KeyConfirmation 后以 `Close(TRUST_REVOKED)` 终止（若可写）。`share_to / accept_from` 策略在 `Trusted` 之后继续生效，判定失败同样不得交换数据。

### 3.3.8 失败处理与安全性质

**确定性的 Close 映射**（错误码全表见 §3.4.7）：

| 条件 | 结果 |
|---|---|
| 无共同协议版本 | `Close(UNSUPPORTED_VERSION)` |
| `account_id_hash` 不一致 | `Close(AUTH_ACCOUNT_MISMATCH)` |
| OPAQUE 解码 / 验证失败 | `Close(OPAQUE_FAILED)` |
| `KeyConfirm` 任一方向失败 | `Close(KEY_CONFIRM_FAILED)` |
| 10 秒预认证超时 | `Close(HANDSHAKE_TIMEOUT)`（如仍可写） |
| 预认证资源 / 并发限制 | `Close(PREAUTH_LIMIT_EXCEEDED)` |
| 票据不存在 / 已过期 | `Close(PAIR_TICKET_INVALID)` |
| 票据 nonce 已被消费 | `Close(PAIR_TICKET_REPLAYED)` |
| 控制帧超过预认证 / 认证后上限 | `Close(FRAME_TOO_LARGE)` |
| 握手消息乱序、重复 Hello、方向错误 | `Close(PROTOCOL_ERROR)` |
| 本地 `Revoked` 对端完成认证 | `Close(TRUST_REVOKED)` |
| 本地已知 `Trusted` 对端 OPAQUE 失败且 `account_key_epoch` 不等 | `Close(ACCOUNT_PASSWORD_ROTATED)` |
| 硬件 / TLS / EKM 导出失败 | 传输层终止；不进入握手（非协议 Close） |

* **预认证数据消息**：在 `KeyConfirm` 之前收到 `SpaceKeyOffer`、`OpLog*`、`Task*`、`Ping` 等非握手消息，按“未信任数据”丢弃并计数，不执行、不改变状态、不把会话判为已认证；随后是否仍能完成握手取决于 10 秒预算（ADR-011 的任务消息忽略语义）。握手类消息乱序仍按上表关闭。
* **无会话恢复**：不复用密钥、不接收 0-RTT 数据、不接受对端已缓存的 OPAQUE 会话；每次连接重新完成完整 10 秒握手。失败后不保留半认证状态。
* **安全性质**：传输层的 Ed25519/RFC 7250 证明设备身份；OPAQUE 在不在线路上暴露口令的前提下证明账号成员关系；EKM 与 KeyConfirmation 将账号证明绑定到当前 TLS 通道且防跨连接转录；SAS 为手动批准提供可对照的 MITM / 口令错误检测；QUIC TLS 与 OPAQUE 临时密钥提供前向保密；预认证的帧、时间、字符串与资源上限限制慢速与内存 DoS。
* **不被宣称的性质**：Relay 看不到业务明文，但不等同于隐藏流量元数据；`AutoTrustSameAccount` 不保护已知口令的恶意设备；被用户批准的恶意设备、宿主设备被完全控制、以及操作系统 / Keystore 被攻破不在协议可防范围内。所有错误日志只记录 EndpointId、阶段与错误码，不记录敏感材料。

## 3.4 控制面线协议 `cb/ctrl/1`

### 3.4.1 分帧与 CBOR 规则

控制连接上只有一条长期双向流（§3.2.1），消息按帧串行传输：

```text
+----------------------+-------------------------------------------+
| 长度: u32 大端        | CBOR 负载（恰好 len 字节）                 |
+----------------------+-------------------------------------------+
```

* `len` 只统计其后的 CBOR 字节，不含 4 字节前缀。预认证负载 ≤ 64 KiB，认证后 ≤ 256 KiB；先检查 `len` 再分配内存。超限以 `Close(FRAME_TOO_LARGE)` 终止。
* 每帧的 CBOR 负载必须是 **单个确定长度 map**（信封）；其 `b` 字段是一个 map（消息体）。禁止不定长 map / 数组、标签（tag）、浮点数与未定义简单值；允许标准布尔、整数、字节串、文本串、确定长度数组与 map。控制面帧与票据的 CBOR 编解码使用 `minicbor`，仓库不引入第二套 CBOR 实现。
* 所有已知 map 使用**无符号整数键**。未知的整数键必须跳过，不得视为错误；出现非整数键视为格式错误。重复键、非法 UTF-8、截断 CBOR 或帧内尾随字节均为格式错误 → `Close(PROTOCOL_ERROR)`（预认证或认证后均如此，因为流已无法可靠继续）。
* 信封格式错误以外的语义错误（已知类型、必需字段缺失、字段值非法、类型错误）在认证后以 `Error(BAD_MESSAGE)` 回复；预认证阶段的握手类消息错误直接 `Close(PROTOCOL_ERROR)`。
* 未知消息类型码：解码信封后**忽略并计数**，不得关闭会话、不得回复错误；只有能解析出信封时才判断类型。该规则为后续增量演进留出空间。
* 所有数组与字符串都有明确长度上限；不得用“CBOR 能解码”作为接受依据。任何已知消息体超限、必需字段缺失或取值不在枚举内，都按上述规则处理。`Message` / `reason` 等展示字符串在发送前做与 `device_name` 同类的清洗与截断，接收后只作展示，不参与逻辑。

### 3.4.2 信封与消息类型总表

```text
Envelope = CBOR map {
  1: t  : u32             // 消息类型码
  2: id : u64             // 发送方本控制流的单调消息 ID；必须 >= 1，禁止重用
  3: re : u64             // 可选；响应所针对的对端消息 id
  4: b  : map             // 消息体；无字段时为空 map
}
```

* `id` 由每个方向独立分配，从 1 开始严格递增；同一控制流内不得重用。响应消息也占用新的 `id`。`re` 指向**对端**此前发出的消息；跨方向关联没有意义。
* 需要直接响应的消息必须被对应类型的响应关联（`re` 正确）；握手阶段缺失 / 不匹配按 `Close(PROTOCOL_ERROR)`，认证后的业务响应缺失 / 不匹配按 `Error(BAD_MESSAGE)`，无法关联的响应忽略并计数。`Error` / `Close` 的 `re` 可选，用于指向触发它们的消息。
* 消息体字段号从 1 开始、由各消息类型独立定义。完整的类型总表如下（“阶段”见 §3.4.8）：

| 类型码 | 消息 | 发送方 / 方向 | 阶段 | 期望回应 |
|---|---|---|---|---|
| `0x01` | `Hello` | 连接发起方 → 响应方 | 预认证 | `HelloAck` |
| `0x02` | `HelloAck` | 响应方 → 发起方 | 预认证 | 无（随后进入 OPAQUE） |
| `0x03` | `OpaqueMsg1` | OPAQUE Client → Server | 预认证 | `OpaqueMsg2` |
| `0x04` | `OpaqueMsg2` | Server → Client | 预认证 | `OpaqueMsg3` |
| `0x05` | `OpaqueMsg3` | Client → Server | 预认证 | 服务端 `KeyConfirm` |
| `0x06` | `KeyConfirm` | 先 Client → Server；后 Server → Client | 预认证 | 服务端以 `KeyConfirm` 回应客户端；客户端不回应服务端 |
| `0x07` | `Ping` | 双方任意方向 | 已认证会话 | `Pong` |
| `0x08` | `Pong` | 双方任意方向 | 已认证会话 | 无 |
| `0x10` | `SpaceKeyOffer` | 双方任意方向 | `Trusted` + BIT1 | `SpaceKeyAck` |
| `0x11` | `SpaceKeyAck` | 双方任意方向 | `Trusted` + BIT1 | 无 |
| `0x12` | `OpLogVector` | 双方任意方向 | 同步就绪 | 对端向量 / `OpLogBatch`（非固定 Ack） |
| `0x13` | `OpLogBatch` | 双方任意方向 | 同步就绪 | `OpLogAck` |
| `0x14` | `OpLogAck` | 双方任意方向 | 同步就绪 | 无 |
| `0x15` | `SnapshotMeta` | 双方任意方向 | 预留（BIT4） | 当前不发送、不处理 |
| `0x20` | `TaskOffer` | 发送方 → 接收方 | `Trusted` + BIT2 | `TaskReply` |
| `0x21` | `TaskReply` | 接收方 → 发送方 | `Trusted` + BIT2 | 无 |
| `0x22` | `TaskFileDone` | 接收方 → 发送方 | `Trusted` + BIT2 | 无 |
| `0x23` | `TaskControl` | 双方任意方向 | `Trusted` + BIT2 | 无固定 Ack；错误用 `Error` |
| `0x7E` | `Error` | 双方任意方向 | 认证后（预认证禁用） | 无；不关闭会话 |
| `0x7F` | `Close` | 双方任意方向 | 任意 | 无；发送后结束会话 |

未列出的类型码保留；`0x0100` 等不是消息类型码而是错误码。

### 3.4.3 握手消息

**`Hello`（0x01）**：连接发起方在控制流上的第一条握手消息。

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `min_protocol_version` | u32 | 是 | 当前恒为 1。 |
| 2 | `max_protocol_version` | u32 | 是 | 当前恒为 1；不得小于 min。 |
| 3 | `capabilities` | u64 | 是 | 位图定义见 §3.3.4；当前置位 BIT0–BIT3，不置位 BIT4。 |
| 4 | `device_name` | tstr | 是 | 清洗后 ≤ 64 UTF-8 字节；仅展示，不是身份。 |
| 5 | `nonce` | bstr(32) | 是 | 本次控制连接新生成的 CSPRNG nonce。 |
| 6 | `account_id_hash` | bstr(32) | 是 | `BLAKE3("cb-acct" || canonical_account_uid)`；只在 TLS 内传输。 |
| 7 | `pair_ticket_nonce` | bstr(32) | 否 | 仅扫码 / 复制票据拨号时携带，见 §3.2.4。 |
| 8 | `account_key_epoch` | u64 | 否 | **仅当对端在本机已处于 `Trusted`** 时发送；未信任 / 未知 / 已撤销对端必须省略。 |

**`HelloAck`（0x02）**：响应方对 `Hello` 的应答；`re` = 对应 `Hello` 的 `id`。

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `selected_version` | u32 | 是 | 双方版本的合法交集上限；当前只能为 4。 |
| 2 | `capabilities` | u64 | 是 | 双方能力的交集；不得包含发送方自己未声明或未知的位。 |
| 3 | `nonce` | bstr(32) | 是 | 响应方本次控制连接新生成的 nonce。 |
| 4 | `device_name` | tstr | 是 | 同 `Hello`。 |
| 5 | `account_id_hash` | bstr(32) | 是 | 同 `Hello`；不匹配即关闭。 |
| 6 | `account_key_epoch` | u64 | 否 | **仅当对端在本机已处于 `Trusted`** 时发送；未信任 / 未知 / 已撤销对端必须省略。 |

**`OpaqueMsg1`（0x03） / `OpaqueMsg2`（0x04） / `OpaqueMsg3`（0x05）**：

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `payload` | bstr | 是 | 锁定 OPAQUE 版本的 KE1 / KE2 / KE3 编码；每项 ≤ 8192 字节；内容对外层协议不透明。 |

方向固定为 C→S（Msg1）、S→C（Msg2）、C→S（Msg3）；`OpaqueMsg2.re` = `OpaqueMsg1.id`，`OpaqueMsg3.re` = `OpaqueMsg2.id`。消息内容不得带有自定义字段或压缩。

**`KeyConfirm`（0x06）**：

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `mac` | bstr(32) | 是 | 按 §3.3.6 使用发送方 `role_tag` 计算。 |

客户端先发（无需 `re`）；服务端验证后发，`re` = 客户端 `KeyConfirm.id`。客户端不回复服务端。客户端 / 服务端以 MAC 成功校验为唯一完成信号，`id / re` 仅用于关联与日志诊断。

### 3.4.4 心跳、SpaceKey 与 OpLog 消息

**`Ping`（0x07） / `Pong`（0x08）**：

| 消息 | 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|---|
| `Ping` | 1 | `seq` | u64 | 是 | 本会话发送方单调递增；用于匹配 Pong 与 RTT 计算。 |
| `Pong` | 1 | `seq` | u64 | 是 | 回显对应 Ping 的 `seq`；`Pong.re` = `Ping.id`。 |

心跳只允许在 KeyConfirmation 成功后发送；默认空闲 15 秒触发、5 秒等待、连续 3 次失败按会话失败处理（§3.2.6）。预认证阶段收到则按未信任数据丢弃。

**`SpaceKeyOffer`（0x10）**：

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `space_id` | tstr | 是 | 1..=64 UTF-8 字节；当前范围仅 `"default"`。 |
| 2 | `space_key_id` | bstr(16) | 是 | `BLAKE3("cb-space-key-id" || space_key)[0..16]`。 |
| 3 | `space_epoch` | u64 | 是 | 密钥代次。 |
| 4 | `created_ms` | u64 | 是 | 该 SpaceKey 首次生成时间（毫秒）。 |
| 5 | `wrapped_by_account` | bstr(73) | 是 | `0x01 || nonce(24) || ct(32) || tag(16)`；AAD 见 §3.1.5（**不含 `account_key_epoch`**）。不传输 `wrapped_by_recovery`。 |

该消息是未请求的主动提议；`re` 省略。接收方必须校验字段长度、按 §3.1.5 的 AAD 校验账号侧包裹（在需要解开时）、比较 `(space_epoch, created_ms, space_key_id)`，并在拥有该 SpaceKey 时以 `SpaceKeyAck` 回应（`re` = Offer `id`）。接收方不是 `Trusted` 或未协商 BIT1 时不得处理本消息。

**`SpaceKeyAck`（0x11）**：

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `space_id` | tstr | 是 | 回显 Offer 的 `space_id`。 |
| 2 | `space_key_id` | bstr(16) | 是 | 回显 Offer 的 `space_key_id`。 |
| 3 | `space_epoch` | u64 | 是 | 回显 Offer 的 `space_epoch`。 |
| 4 | `accepted` | bool | 是 | 是否接受该记录的权威密钥。 |
| 5 | `code` | u32 | 条件 | `accepted=false` 时必填；例如 `SPACE_KEY_NOT_NEWER`、`SPACE_KEY_UNWRAP_FAILED`、`SPACE_KEY_ID_MISMATCH`。 |
| 6 | `key_check` | bstr(32) | 条件 | `accepted=true` 时必填：`BLAKE3-Keyed(space_key, "cb-space-ack" || u16be(len(space_id)) || space_id || u64be(space_epoch) || space_key_id)`；此处 `space_key` 是接受方已持有且与 Offer 的 `space_key_id` 相符的 32 字节密钥。 |

接受规则：若本地无该空间记录，或 Offer 的比较键严格大于本地，接受方必须解开账号侧包裹、验证 `space_key_id`，并在**单个 `BEGIN IMMEDIATE` SQLite 事务内**用旧 `SpaceKey` 解密本机已有 `oplog.payload_blob` 并以胜方 `SpaceKey` 原地重加密，同时用本机 `ARK` 与本机 `account.recovery_pub_key` 重新生成 73 字节 `wrapped_by_account` 与 105 字节 `wrapped_by_recovery` 原子持久化（§3.1.6）；若比较键相等且密钥一致，接受但不替换本地包裹（`key_check` 仍按 Offer 的元组计算）；若本地严格更高，则 `accepted=false, code=SPACE_KEY_NOT_NEWER`。解开失败 / `space_key_id` 不符时 `accepted=false`，不得改写本地记录。发送方验证 `key_check` 后才能把该空间视为收敛；`key_check` 失败按 `SPACE_KEY_UNWRAP_FAILED` / `SPACE_KEY_ID_MISMATCH` 处理。

**`OpLogVector`（0x12）**：

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `space_id` | tstr | 是 | 所属空间。 |
| 2 | `heads` | array<Head> | 是 | ≤ 4096 项；按 `origin_id` 升序、无重复；`max_seq` 为 0 的项必须省略。 |

```text
Head = map { 1: origin_id : bstr(32), 2: max_seq : u64 }
```

语义：对 `space_id` 的每个 Origin，`max_seq` 表示“从 1 到 `max_seq` 的连续操作都已持有”；0 或未出现的 Origin 表示 0。持有方必须用连续前缀计算向量，不能跳过缺口。`OpLogVector` 是 Per-Origin Version Vector 的线传输形式。该消息无固定 Ack；收到后的行为见 §3.4.8。

**`OpLogBatch`（0x13）**：

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `space_id` | tstr | 是 | 所属空间。 |
| 2 | `space_key_id` | bstr(16) | 是 | 发送方出站封装所用 SpaceKey 的 ID；必须是双方已收敛的当前权威密钥。 |
| 3 | `ops` | array<OpLogEntry> | 是 | 非空；**≤ 128 项**；整帧 ≤ 256 KiB。 |

```text
OpLogEntry = map {
  1: origin_id   : bstr(32)
  2: seq         : u64        // >= 1；同一 origin 连续递增
  3: hlc_ts_ms   : i64        // 混合逻辑时钟毫秒；用于 LWW 冲突裁决，受 AAD 保护
  4: hlc_counter : u32        // 同一毫秒内的 HLC 计数器；受 AAD 保护
  5: ciphertext  : bstr       // 0x01u8 || nonce(24) || XChaCha20-Poly1305 密文 || tag(16)
}
```

* **载荷加密**：发送方以当前权威 `SpaceKey`（与 `space_key_id` 对应）对明文载荷做 XChaCha20-Poly1305；明文是核心文档定义的变更载荷的确定 CBOR 编码。每个 Entry 使用新的随机 24 字节 nonce；禁止确定性 nonce 或重复 nonce。**本地 `oplog.payload_blob` 与线协议 `ciphertext` 共享完全相同的密文信封与 AAD，同步时直接复制密文字节、零重加密**。AAD 固定为：

```text
aad = "cb-oplog"
      || u8(1)
      || u16be(len(space_id)) || space_id
      || space_key_id
      || origin_id
      || u64be(seq)
      || i64be(hlc_ts_ms)
      || u32be(hlc_counter)
```

* `(origin_id, seq)` 是操作的身份；接收方按该键幂等应用。发送方按 `origin_id` 升序、同一 Origin 按 `seq` 升序填充批次，且不得跳过接收方尚未拥有的低序号；同一任务 / 空间的批次受“单飞”约束。
* 接收方必须以**整批原子**方式应用（全部条目成功或全部不应用）；重复条目幂等跳过。出现缺口、同一 `(origin_id, seq)` 已有不同内容、无法解密或 AAD 不匹配时，整批不应用，并按 `OpLogAck` 报告原因。批次的 `Encryption Key != 当前权威 SpaceKey`、`space_key_id` 不符时不得尝试解密应用。
* 删除操作（Tombstone）与创建操作走同一批次通道；当前范围的 30 天防复活保留窗口由核心存储策略实现，不增加线协议消息。`hlc_ts_ms` 不得作为“删除是否生效”的唯一判据。

**`OpLogAck`（0x14）**：

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `space_id` | tstr | 是 | 回显批次空间。 |
| 2 | `status` | u8 | 是 | 0 = 全部应用（含幂等重复）；1 = 暂时失败，可重试；2 = 拒绝，不可重试。 |
| 3 | `heads` | array<Head> | 是 | 接收方处理后的当前连续向量（≤ 4096 项，规则同 OpLogVector）。 |
| 4 | `code` | u32 | 条件 | `status != 0` 时必填；`status=1` 用于可重试码（如 `OPLOG_GAP`、`INTERNAL`），`status=2` 用于不可重试码（如 `OPLOG_APPLY_FAILED`、`OPLOG_DECRYPT_FAILED`）。 |

`OpLogBatch` 的发送方必须**每个空间同一时刻只有一个未确认批次**；仅在收到 `status=0` 后才推进该 Origin 的发送位置。`status=1` 按错误码与退避重发同批或缺失区间；`status=2` 不得自动重试。`status=0` 的 `heads` 是接收方应用后的权威水位，发送方不得假设批次之外的操作仍未应用。

**`SnapshotMeta`（0x15，预留）**：以下字段固定用于前向兼容，但 BIT4 不协商时双方不得发送；当前收到后必须忽略并计数。

| 键 | 字段 | 类型 | 必填 |
|---|---|---|---|
| 1 | `space_id` | tstr | 是 |
| 2 | `snapshot_id` | bstr(32) | 是 |
| 3 | `base_heads` | array<Head> | 是 |
| 4 | `item_count` | u64 | 是 |
| 5 | `blob_count` | u64 | 是 |
| 6 | `total_bytes` | u64 | 是 |
| 7 | `created_ms` | u64 | 是 |

快照引导的完整数据面规则在启用 BIT4 的后续版本中定义（后续若启用将在 `cb/blob/1` 独立传输流中实现）；**当前不实现快照传输、不做 OpLog compaction、不做 Snapshot Rebase**，不因收到该消息修改本地状态。

### 3.4.5 定向任务消息

任务消息在双方均 `Trusted` 且协商出 `BIT2 TASK_TRANSFER` 后处理；任务数据本身永不进入控制帧或 OpLog。任务字节只通过 §3.5 的数据面按文件拉取。

**`TaskOffer`（0x20）**：发送方 → 接收方。

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `task_id` | tstr | 是 | 发送方生成的全局唯一任务标识，UUIDv7 规范小写形式；≤ 128 字节。 |
| 2 | `files` | array<TaskFileOffer> | 是 | 1..=512 项（初值上限 512，且必须保证整帧 ≤ 256 KiB）；`index` 从 0 开始连续、唯一，数组按 index 升序。 |
| 3 | `total_bytes` | u64 | 是 | 必须等于全部 `size_bytes` 之和；受策略 / 配额限制。 |
| 4 | `created_ts_ms` | i64 | 是 | 发送方创建任务时的 UTC 毫秒时间戳。 |

```text
TaskFileOffer = map {
  1: index      : u32
  2: rel_name   : tstr    // 相对名；禁止目录分隔符、绝对路径、盘符、URI、NUL
  3: size_bytes : u64
  4: blake3_hex : tstr    // 32 字节根哈希的 64 位小写十六进制（与数据面 bstr(32) 同值）
}
```

* 提议只携带相对名、大小与哈希，**不携带任何路径**；接收方必须用 `util::path` 三个闸门校验每个 `rel_name`，拒绝路径穿越、Windows 保留名、超长名与符号链接落点。目标目录、磁盘守卫、接受策略与单任务上限全部来自接收方 Core 的 `profile_policy`，对端不能覆盖。
* 接收方以 Core 策略处理：手动确认或按配置的自动接受（同账号自动接受仅可在 `Trusted` 后配置），任何拒绝都返回 `TaskReply(accepted=false, code=...)`。文件数、总字节、单文件大小、离线 / 磁盘不足分别使用对应 `TASK_*` 码或 `TOO_MANY_FILES` / `TASK_TOO_LARGE`。不做部分接受；不支持 `rejected_indices` 形态的部分接受。
* 重复 `TaskOffer` 按 `task_id` 幂等：已有非终态任务且文件集合一致时，接收方返回 `accepted=true` 并继续；已有终态任务或同 ID 不同内容时返回 `accepted=false, TASK_CONFLICT`。发送方可对未获答复的任务重发同一 `task_id`，不得因此创建新任务。
* 只有在接收方接受后，双方才可对该任务发起 `cb/blob/1` 的 `TaskFile` 拉取，并在接收方完成验证提交后发送 `TaskFileDone`。发送方不得推送字节，也不得先发数据后补 `TaskOffer`。

**`TaskReply`（0x21）**：接收方 → 发送方；`re` = `TaskOffer.id`。

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `task_id` | tstr | 是 | 回显。 |
| 2 | `accepted` | bool | 是 | 全部接受为 true，否则 false。 |
| 3 | `code` | u32 | 条件 | `accepted=false` 时必填，取 §3.4.7 的任务错误码（如 `TASK_DENIED`、`TASK_NO_SPACE`、`TASK_TOO_LARGE`、`TASK_UNSUPPORTED`、`TASK_CONFLICT`）。 |
| 4 | `message` | tstr | 否 | 仅供展示的短原因（≤ 256 字节，清洗后）；不参与逻辑。 |

**`TaskFileDone`（0x22）**：接收方 → 发送方，在目标文件已通过验证并提交之后发送。

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `task_id` | tstr | 是 | 任务 ID。 |
| 2 | `file_index` | u32 | 是 | 文件下标。 |
| 3 | `blake3_hex` | tstr | 是 | 已提交文件的 32 字节根哈希（小写十六进制）；必须与 Offer 及实际校验值一致。 |

发送方验证后推进本侧文件状态；接收方不得在提交前发送、也不得重复改变同一文件的终态。未知任务 / 文件由发送方以 `Error(TASK_NOT_FOUND)` 回应（不关闭会话）。双方在全部文件完成后独立到达 `Completed`；不另设任务完成消息。

**`TaskControl`（0x23）**：双向；对已存在的任务执行控制动作，幂等。

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `task_id` | tstr | 是 | 任务 ID。 |
| 2 | `action` | u8 | 是 | 0 = Pause，1 = Resume，2 = Cancel。 |
| 3 | `reason` | tstr | 否 | 展示用原因，≤ 256 字节。 |

* Pause / Resume / Cancel 不另设 Ack；结果通过类型化任务状态事件体现；对同一动作重复发送必须幂等。取消会令双方取消在途流（接收方 reset `cb/blob/1` 流）并终止该任务的进一步拉取。
* 接收方或发送方在本地无权操作该任务时，以 `Error`（通常 `POLICY_DENIED` / `TASK_NOT_FOUND`）回应，`re` 指向该 `TaskControl`；不得借控制消息创建/修改其他任务。
* `Retry` 是本地调度动作，不新增线协议消息；网络 / 对端恢复由 `Queued` 状态与 `TaskOffer` 重发 / 拉取续传完成。任务状态机、单队列、落点提交与磁盘守卫的权威定义在 [ADR-011](docs/adr/011-directed-transfer-task.md) 与核心文档。

### 3.4.6 错误与关闭消息

```text
Error = map { 1: code : u32, 2: message : tstr (<=256), 3: retryable : bool }
Close = map { 1: code : u32, 2: reason : tstr (<=256), 3: retryable : bool }
```

* `Error` 表示**非致命**错误：会话继续；`re` 指向触发消息（若可关联）。`Close` 表示**终止会话**：发送方在 flush 后 FIN 控制流并关闭连接，之后不得再发消息；接收方收到后结束该会话并按错误码的 `retryable` 与 §3.2.6 决定重连。二者分别使用 §3.4.7 的 Error 码表与 Close 码表，不得跨用。
* `retryable` 对已知码必须与表一致；对未知的新码，接收方可依赖该字段判断是否允许退避重试。`message` / `reason` 只作展示，发送前清洗截断；不得据此做安全或状态判定。对端提供的错误文本不得作为 HTML / 富文本渲染。
* **错误反馈通道优先级**：`Hello` / `HelloAck` / `OpaqueMsg*` / `KeyConfirm` 失败或乱序 → 直接 `Close`（预认证不使用 `Error`）；`SpaceKeyOffer` → `SpaceKeyAck.code`；`OpLogBatch` → `OpLogAck.status + code`；`TaskOffer` → `TaskReply.code`；`TaskControl` / `TaskFileDone` / `Ping` / 无法归类的请求错误 → `Error`（带 `re`）；数据面错误在 §3.5 用 `BlobResponse` / 流 reset 表达。任务码、SpaceKey 码、Blob 码定义在同一码表中，可用于各自专用字段。
* 未知消息类型被忽略；未知字段被忽略；未知枚举值 / 缺失必需字段 / 语义非法在认证后通常以 `Error(BAD_MESSAGE)` 表示。任何 CBOR 解码失败或帧边界错误 → `Close(PROTOCOL_ERROR)`（握手期间或认证后均如此）。
* **预认证数据消息**（Hello/HelloAck 之外的业务消息）按 §3.3.8 丢弃并计数，不回复 `Error`，不断开（保留 10 秒预算）；握手类消息乱序仍关闭。**已认证但未 Trusted** 的数据消息：不执行业务，丢弃并计数；可在确认已认证后最多发送一次 `Error(NOT_TRUSTED)`，不得借此泄露数据或变更信任状态。
* 支持 `Error` 的速率限制：对同一对端的高频错误 / 无效消息以 `RATE_LIMITED` 回应并丢弃；持续滥用可按传输失败终止并退避。

### 3.4.7 协议错误码全表

`retryable` 表示“该失败在适当退避后可以自动重试”；`closes_session` 表示该码只能在 `Close` 中发送并结束当前会话。两者均是协议语义，不是业务成功保证。任务 / SpaceKey / Blob 专用字段使用的码，其 `retryable` 同样供调度层参考。

**Close 码（仅用于 `Close`，`closes_session = 是`）**

| 码 | 名称 | retryable | 语义 / 触发 |
|---|---|---|---|
| `0x0100` | `NORMAL` | 否 | 正常结束会话（无错误）。 |
| `0x0101` | `GOING_AWAY` | 是 | 应用关闭、Profile 切换、Endpoint 重建；对端可按退避重连。 |
| `0x0102` | `DUPLICATE_SESSION` | 否 | 双拨 / 并发候选中未胜出的连接被关闭；不得立即重拨，保留胜者。 |
| `0x0103` | `SESSION_SUPERSEDED` | 否 | 被更高优先级候选替换；新会话已安装。 |
| `0x0104` | `PROTOCOL_ERROR` | 是 | 握手乱序、重复握手、非法帧 / CBOR 等；可在退避后重连。 |
| `0x0105` | `UNSUPPORTED_VERSION` | 否 | 版本区间无交集。 |
| `0x0106` | `AUTH_ACCOUNT_MISMATCH` | 否 | `account_id_hash` 不一致。 |
| `0x0107` | `OPAQUE_FAILED` | 否 | OPAQUE 解码 / 验证失败。 |
| `0x0108` | `KEY_CONFIRM_FAILED` | 否 | 任一方向 KeyConfirmation MAC 校验失败。 |
| `0x0109` | `HANDSHAKE_TIMEOUT` | 是 | 10 秒预认证超时。 |
| `0x010A` | `PREAUTH_LIMIT_EXCEEDED` | 是 | 预认证并发 / 资源上限触发。 |
| `0x010B` | `PAIR_TICKET_INVALID` | 否 | 票据不存在、已过期或格式错误。 |
| `0x010C` | `PAIR_TICKET_REPLAYED` | 否 | 同一票据 nonce 已被消费。 |
| `0x010D` | `TRUST_REVOKED` | 否 | 本地信任状态为 `Revoked`；需用户显式解除撤销。 |
| `0x010E` | `FRAME_TOO_LARGE` | 是 | 超过当前阶段单帧长度上限（预认证 64 KiB / 认证后 256 KiB）。 |
| `0x010F` | `ACCOUNT_PASSWORD_ROTATED` | 否 | 本地已知 `Trusted` 对端在 `Hello`/`HelloAck` 交换的 `account_key_epoch` 不等且 OPAQUE 失败，提示旧代次设备本地更新口令。 |

**Error 码（仅用于 `Error` 或各专用错误字段，`closes_session = 否`）**

| 码 | 名称 | retryable | 语义 / 触发 |
|---|---|---|---|
| `0x0001` | `BAD_MESSAGE` | 否 | 已知消息体缺字段、字段值非法、未知枚举或无法关联。 |
| `0x0002` | `INTERNAL` | 是 | 本地暂时性内部错误。 |
| `0x0003` | `RATE_LIMITED` | 是 | 消息 / 请求频率超限。 |
| `0x0004` | `UNSUPPORTED_MESSAGE` | 否 | 已协商范围外的已知消息；未知类型应被忽略而非使用此码。 |
| `0x0005` | `CAPABILITY_REQUIRED` | 否 | 未协商对应能力位却发送了任务 / 高级数据面请求。 |
| `0x0006` | `POLICY_DENIED` | 否 | Core 策略拒绝（共享 / 接受 / 配额 / 任务控制）。 |
| `0x0007` | `NOT_TRUSTED` | 否 | 已认证但本地尚未 `Trusted`；不得据此执行任何数据操作。 |
| `0x0008` | `SPACE_KEY_REQUIRED` | 是 | SpaceKey 尚未收敛，或批次的 `space_key_id` 不是当前权威密钥。 |
| `0x0009` | `SPACE_KEY_UNWRAP_FAILED` | 否 | 账号侧包裹无法解开或 AAD 不符。 |
| `0x000A` | `SPACE_KEY_ID_MISMATCH` | 否 | 解出的密钥与 `space_key_id` 不符。 |
| `0x000B` | `SPACE_KEY_NOT_NEWER` | 否 | Offer 不优于本地记录（用于 `SpaceKeyAck.code`）。 |
| `0x000C` | `OPLOG_GAP` | 是 | 接收方检测到 Origin seq 缺口，需补发缺失区间。 |
| `0x000D` | `OPLOG_APPLY_FAILED` | 否 | 整批应用失败、同一 `(origin_id, seq)` 内容冲突或存储拒绝。 |
| `0x000E` | `OPLOG_DECRYPT_FAILED` | 否 | 批次密文或 AAD 验证失败。 |
| `0x000F` | `SNAPSHOT_UNSUPPORTED` | 否 | 未协商 BIT4 或当前版本不支持快照。 |
| `0x0020` | `TASK_DENIED` | 否 | 接收方用户 / 策略拒绝任务。 |
| `0x0021` | `TASK_CONFLICT` | 否 | task_id 冲突、任务已处终态或重复 Offer 内容不一致。 |
| `0x0022` | `TASK_NO_SPACE` | 是 | 目标磁盘 / 配额不足；空间释放后可重试。 |
| `0x0023` | `TASK_TOO_LARGE` | 否 | 单任务 / 单文件 / 总字节超过策略上限。 |
| `0x0024` | `TASK_OFFLINE` | 是 | 对端暂时离线或路径不可用。 |
| `0x0025` | `TASK_SOURCE_CHANGED` | 否 | 发送源文件大小 / mtime / 哈希发生变化。 |
| `0x0026` | `TASK_VERIFY_FAILED` | 否 | 任务文件验证失败或结束时哈希不符。 |
| `0x0027` | `TASK_UNSUPPORTED` | 否 | 对端不支持任务能力或任务类型。 |
| `0x0028` | `TASK_NOT_FOUND` | 否 | 未知任务 / 文件 / 已取消文件。 |
| `0x0029` | `TASK_LIMIT_EXCEEDED` | 否 | 文件数、任务数或并发超过协议 / 策略上限。 |
| `0x0030` | `BLOB_NOT_FOUND` | 否 | 目标 Blob 不存在、未授权或已删除。 |
| `0x0031` | `BLOB_RANGE_INVALID` | 否 | 区间越界、重叠、未按升序、数量超限或空集。 |
| `0x0032` | `BLOB_VERIFY_FAILED` | 否 | bao-tree 验证失败或根哈希不符；整个尝试中止。 |
| `0x0033` | `BLOB_SOURCE_CHANGED` | 否 | 源对象在传输期间发生变化。 |
| `0x0034` | `BLOB_LIMIT_EXCEEDED` | 否 | 对象大小或传输配额超限。 |
| `0x0035` | `TRANSFER_ABORTED` | 是 | 被取消 / 中断；可建立新 `transfer_id` 重试。 |
| `0x0036` | `TRANSFER_REF_INVALID` | 否 | `TransferRef` 非法、与顶层哈希不一致或指向不允许的对象。 |
| `0x0037` | `BLOB_UNSUPPORTED_BLOCK_SIZE` | 否 | `block_size` 不为 4（16 KiB 验证组）。 |
| `0x0038` | `BLOB_SESSION_INVALID` | 否 | 数据面会话授权证明无效或控制会话已替换。 |
| `0x0040` | `INVALID_REL_NAME` | 否 | 相对名未通过路径安全闸门。 |
| `0x0041` | `INVALID_ARGUMENT` | 否 | 其他参数 / 状态非法。 |
| `0x0042` | `TOO_MANY_FILES` | 否 | 文件数超过协议 / 策略上限。 |
| `0x0043` | `PAYLOAD_TOO_LARGE` | 否 | 帧未超限但策略上的载荷过大。 |
| `0x0044` | `NOT_IMPLEMENTED` | 否 | 已识别但未实现（未协商能力时优先用 `CAPABILITY_REQUIRED`）。 |

说明：`0x0020`–`0x0029` 可用于 `TaskReply.code`；`0x0008`–`0x000B` 可用于 `SpaceKeyAck.code`；`0x0030`–`0x0038` 可用于 `BlobResponse.code` 或数据流 reset 的应用错误码。`retryable` 只表示允许自动重试，任务重试次数、退避与终态仍由 Core 任务策略决定。

### 3.4.8 阶段门禁与同步时序

**阶段门禁**

| 阶段 | 进入条件 | 可处理的消息 | 其它消息 |
|---|---|---|---|
| 预认证 | 控制流打开 | `Hello` / `HelloAck` / `OpaqueMsg*` / `KeyConfirm` / `Close`（`Error` 禁用） | 数据类消息丢弃并计数；未知类型忽略；握手乱序关闭。 |
| 已认证未信任 | KeyConfirmation 成功，本地状态 `Unknown` / `PendingTrust` / `Revoked` | `Ping` / `Pong` / `Error` / `Close`（`Revoked` 以 `Close(TRUST_REVOKED)` 终止） | 数据类消息丢弃并计数；可至多一次 `Error(NOT_TRUSTED)`；不得执行任何数据动作。 |
| 已信任、密钥未就绪 | 本地 `Trusted` | 上述 + `SpaceKeyOffer` / `SpaceKeyAck`；若协商 BIT2，还可 `Task*` | `OpLog*`、`SnapshotMeta` 丢弃；可回 `SPACE_KEY_REQUIRED`。 |
| 同步就绪 | 每个空间的 SpaceKey 双向确认完成（见下） | 上述 + `OpLogVector` / `OpLogBatch` / `OpLogAck` | `SnapshotMeta` 仅在 BIT4 协商后可用；当前始终不处理。 |

`Trust` 变更（用户批准 / 撤销）即时生效：批准后触发该空间 SpaceKeyOffer 与（如已就绪）向量发送；撤销后按 §3.2.6 关闭控制 / Blob 连接。`Task*` 仅依赖 `Trusted` 与 BIT2，不等待 SpaceKey；剪贴板 OpLog 才依赖 SpaceKey 就绪。

**SpaceKey 就绪（每空间）**

在本地 `Trusted` 且 BIT1 已协商时，双方各自发送当前 `SpaceKeyOffer`。某空间在本会话达到**就绪**必须同时满足：本机已发送 Offer；已收到并处理对端 Offer（并在需要时回 Ack）；已收到对端对本机 Offer 的合法 `SpaceKeyAck`（`key_check` 校验通过，或 `accepted=false` 的合法拒绝码）。只有就绪后才发送 `OpLogVector`。Offer 被拒但本机已收到并接受对端更优 Offer 时，仍以对端 Ack 到达为就绪条件，确保双方对权威密钥有共同认知。

`wrapped_by_recovery` 绝不在线路上传输；各 Profile 仅用本机 `account.recovery_pub_key` 生成本地 X25519 Sealed-Box 包裹。SpaceKey 的改口令重包裹不改变比较键；同键记录仅做幂等确认。

为消除“一方先 `Trusted`、另一方后批准”导致先发的 Offer 被丢弃的问题：收到合法 `SpaceKeyOffer` 时，若本机尚未收到对端对本机当前 Offer 的 `SpaceKeyAck`，允许重发本机当前 Offer；重发采用指数退避（`1s → 2s → 4s → 8s → 16s`），**单控制会话最多重发 5 次**，幂等且不得生成新密钥或重置比较键；若仍未完成收敛则保持连接不发 `OpLogVector`，等待对方批准或重连。

**向量与批次**

1. 进入同步就绪或本地 OpLog 头变化时，发送（可短时合并的）`OpLogVector`；每空间同时只有一个未确认 `OpLogBatch`。
2. 收到 `OpLogVector` 时记录对端连续水位；对每个 `origin_id`，若本地连续前缀大于对端声明，则按 §3.4.4 的批次规则补发缺失操作（受单飞与 256 KiB 上限约束）。若本机尚未在本会话发送过当前向量，则发送；已经发送过则无需重复。
3. 每次发送新向量后，发送方也必须依据最后一次收到的对端向量即时规划批次（不等待对方回发向量），否则新操作可能延迟。对端在会话内始终能看到新向量时，只补发它缺少的 Origin 即可。
4. 收到 `OpLogBatch` 后原子应用并 `OpLogAck`；`status=0` 后发送方可发送下一批；`status=1` 依据码重试或补齐；`status=2` 不得自动重试，按需要重新交换向量或向用户暴露冲突。
5. 批次内容的加密密钥必须与 `space_key_id` 对应；接收方 SpaceKey 未就绪 / 不匹配时以 `SPACE_KEY_REQUIRED` 拒绝，不尝试猜测密钥。任一 AAD / 密文 / 序列验证失败按对应码拒绝整批。

Ack 的 `heads` 是接收方处理后的连续水位；发送方用其更新“对端已知”的推进位置。接收方在重启 / 重连后从持久化 OpLog 计算连续水位，不能以内存缓存代替。

**任务与数据面**

* 任务消息在 `Trusted` 且 BIT2 后可用；`TaskOffer` 的重发只针对未获答复 / 仍在 `Queued` 的任务，同一 `task_id` 幂等。接收方接受后才建立接收任务状态并拉取。
* 数据面不经过 `cb/ctrl/1`：Blob 拉取由文件级请求触发，使用 `cb/blob/1`（§3.5）。控制会话被替换或关闭时，对应该会话的 Blob 连接关闭；接收方按已验证组位图重新排队 / 续传，不把网络故障当永久失败。
* 会话关闭 / 进程退出时，停止发送并取消在途控制批与 Blob 流；未完成的任务按 ADR-011 保留暂存与位图并回到 `Queued`，由后续会话继续。

## 3.5 数据面线协议 `cb/blob/1`（BLAKE3 + bao-tree 0.16）

### 3.5.1 连接、会话授权与生命周期

* 数据面是**接收方拉取**模型：需要字节的一方向持有者发起 `cb/blob/1` 连接并打开双向流，在流上发送 `BlobRequest`，持有者以 `BlobResponse` 头与原始 bao-tree 切片回应。源端永不主动推送字节；剪贴板 Lazy Fetch 与任务文件共用这一通道。
* 只有双方当前均 `Trusted` 且存在本会话已认证的控制连接时，才允许建立 / 接受 `cb/blob/1` 连接。Blob 连接是当前控制会话的从属资源：控制会话被替换、关闭、超时或信任被撤销时，MeshManager 关闭该控制会话对应的 Blob 连接并取消在途流；传输层随后按已验证组位图重新排队 / 续传。对未信任或没有当前控制会话的对端，必须在 ALPN 连接阶段直接拒绝，不建立任何业务流。
* `cb/blob/1` **不重新执行 OPAQUE / KSF**，但必须证明请求 / 响应属于当前控制会话，避免“只持有 DeviceKey、没有账号会话”的端点绕过 OPAQUE 直接读数据。每个 `BlobRequest` 与 `BlobResponse` 都携带会话授权证明：

```text
blob_auth_key = BLAKE3::derive_key("cb-blob-auth", &opaque_session_key)  // 同 §3.3.5

session_proof(role) = BLAKE3-Keyed(
  blob_auth_key,
  "cb-blob"
  || role_tag
  || min(idA, idB) || max(idA, idB)
  || client_nonce || server_nonce
)

role_tag = 0x01u8（发送方是 OPAQUE Client / 较小 EndpointId）
       或 0x02u8（发送方是 OPAQUE Server / 较大 EndpointId）
```

  `opaque_session_key`、nonce 与角色都来自**当前**控制会话的 §3.3 握手；`session_proof` 长度为 32 字节。请求方与响应方分别以自己的角色计算并校验；证明无效 → 不返回任何数据，以 `BLOB_SESSION_INVALID` 结束（可通过控制面 `Error` 辅助通知），并关闭该 Blob 连接。旧控制会话的证明在会话替换或 nonce 变化后自然失效。
* TLS 层仍由 `iroh` 以 Raw Public Key 保证对端确为声称的 `EndpointId`；会话授权证明在其上绑定了 OPAQUE 账号会话与当前控制会话。两层缺一不可。数据面不传递 `account_id_hash`、口令或 SpaceKey。
* 每个对端方向在一个控制会话内**复用一条** `cb/blob/1` 连接承载多个双向流；两个方向各自按需建立（最多两条连接）。连接空闲可超时释放，但任何会话级失效都必须立即关闭。数据库 / 任务 / 剪贴板状态不得持有跨会话的连接句柄。
* 同一 `cb/blob/1` 连接上，每条双向流恰好承载一次拉取尝试中的一个 `BlobRequest` 及其响应；控制消息、任务消息、元数据不得放在此 ALPN 上。请求与响应头共用 §3.4.1 的 `u32be + CBOR` 帧格式；请求帧 ≤ 64 KiB，响应头帧 ≤ 4 KiB；响应头之后是**无帧封装**的原始 bao-tree 字节流。若对端发送超出上限的帧，按流错误 / 连接错误终止，不分配超大缓冲。

### 3.5.2 `BlobRequest` 与 `BlobResponse`

`TransferRef` 是业务对象引用（哈希同时出现在引用与请求顶层，二者必须一致）：

```text
TransferRef = CBOR map {
  1: kind : u8             // 0 = ClipboardBlob，1 = TaskFile
  // kind = 0:
  2: item_id : tstr        // 必须存在
  // kind = 1:
  3: task_id : tstr        // 必须存在
  4: file_index : u32      // 必须存在
  // 两种 kind 都必须存在:
  5: blob_hash : bstr(32)  // 与顶层 blake3_hash 相等
}
```

**`BlobRequest`**（每个请求流一次）：

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `transfer_id` | tstr | 是 | 接收方生成的一次文件传输尝试 ID，UUIDv7 规范小写形式（36 字符）；同一次尝试的多条流相同，新重试必须新生成。 |
| 2 | `target` | `TransferRef` | 是 | 目标业务引用；按 kind 填写对应字段。 |
| 3 | `blake3_hash` | bstr(32) | 是 | 明文内容根哈希；必须等于 `target.blob_hash`。 |
| 4 | `block_size` | u8 | 是 | 只能为 **4**（`BlockSize(4)` = 16 KiB 验证组）。 |
| 5 | `chunk_ranges` | array<ChunkRange> | 是 | 1..=1024 项；按 `start_group` 升序、互不重叠；见下。 |
| 6 | `session_proof` | bstr(32) | 是 | 按 §3.5.1 以请求方角色计算。 |

```text
ChunkRange = map {
  1: start_group : u64
  2: group_count : u64   // >= 1；start_group + group_count 不得超过 total_groups
}
```

* 组序号从 0 开始，每组的逻辑大小固定 16 KiB；对象末组按剩余字节数变短。`total_groups(blob) = ceil(size_bytes / 16384)`（非空对象）；**长度为 0 的对象（0 字节文件/空文本）由元数据或任务文件长度直接完成提交，永不发起或接受 `cb/blob/1` 传输**。请求区间必须在该对象的合法组范围内，`start_group + group_count` 不得越界；空区间、`size_bytes == 0`、越界、重叠、乱序或超过 1024 项 → `BLOB_RANGE_INVALID`。
* 请求中的 `blake3_hash` / `target.blob_hash` 必须与源端持有的对象一致，且**必须同步满足当前对端方向策略门禁**（源端本地对该对端 `Trusted && share_to == true`，拉取端本地对源端 `Trusted && accept_from == true`）；若对象不存在、已删除、被 `share_to`/`accept_from` 策略拒绝或目标引用不能证明对该对象的持有，**一律**返回 `BLOB_NOT_FOUND`（不泄漏“存在但无权”与“不存在”的差异）。不得接受“仅凭任意哈希查是否存在”的请求：`ClipboardBlob` 必须引用本端仍存在的条目及其表示所引用的 Blob；`TaskFile` 必须引用本端已接受 / 已发送且未取消的 outgoing 任务的文件。哈希与 `target` 不一致 → `TRANSFER_REF_INVALID`。
* **能力降级**：未协商 BIT3 `BAO_MULTI_RANGE` 时，`chunk_ranges` 必须恰好为一条覆盖整个对象的区间（`start_group=0, group_count=total_groups`），且该传输尝试只能有 1 条流；协商后可请求多条不连续区间并在 1–6 条流间分发。
* 请求方必须为每次尝试生成新的 `transfer_id`；同一任务 / 剪贴板对象的并发流共享它。`transfer_id` 只是尝试与进度关联，不用于授权，也不保证重放语义；服务端以 `(target, hash)` 校验实际对象。
* 会话证明无效、`session_proof` 不匹配当前控制会话 → `BLOB_SESSION_INVALID` 并关闭数据连接；未信任对端 → `NOT_TRUSTED` 且不返回数据。

**`BlobResponse`**（每个请求流一次，紧接请求之后）：

| 键 | 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|---|
| 1 | `status` | u8 | 是 | 0 = 成功，1 = 失败。 |
| 2 | `code` | u32 | 条件 | `status=1` 时必填，取 §3.4.7 Error 码（如 `BLOB_NOT_FOUND`、`BLOB_RANGE_INVALID`、`BLOB_SOURCE_CHANGED`、`BLOB_LIMIT_EXCEEDED`）。 |
| 3 | `size_bytes` | u64 | 条件 | `status=0` 时必填：对象明文总字节数。 |
| 4 | `block_size` | u8 | 条件 | `status=0` 时必填：恒为 4，必须与请求一致。 |
| 5 | `total_groups` | u64 | 条件 | `status=0` 时必填：`ceil(size_bytes / 16384)`（非空对象至少为 1）；必须与请求区间校验一致。 |
| 6 | `session_proof` | bstr(32) | 是 | 按 §3.5.1 以响应方角色计算。 |

* `status=1` 时响应头后直接 FIN，不发送任何 bao 字节；响应头仍带 `session_proof`。错误头本身必须能通过请求方会话证明校验，否则请求方丢弃并按 `BLOB_SESSION_INVALID` 处理。
* `status=0` 响应头之后立即是 §3.5.3 的原始 bao-tree 切片流，直到 FIN；流上没有额外 CBOR 或长度前缀。请求方先校验响应头中的 `size_bytes` / `total_groups` 与自身期望一致，再开始接收切片；若不一致立即中止该尝试并通过流 reset 报告 `BLOB_SOURCE_CHANGED` / `BLOB_VERIFY_FAILED`。响应头本身超过 4 KiB 视为协议错误并终止连接。
* **中途失败**：响应头已发送后，若源端读取失败或发现源对象变化，源端 reset 流，应用错误码为对应 Error 码（如 `BLOB_SOURCE_CHANGED`）；请求方在该流上中止，并按 §3.5.4 处理整个尝试。接收端验证失败时同样由请求方 reset 该流并中止整个尝试，不得仅丢弃坏组继续伪造成功。
* 请求方验证响应方的 `session_proof` 是强制的：它证明当前 Blob 连接的对端仍是同一控制会话中的同一账号 / 设备对端；TLS 身份与 `session_proof` 任一不匹配都不得写入任何字节。

### 3.5.3 原始 bao-tree 切片流

发送端将请求中的有序互不重叠 `chunk_ranges` 集合并为一个 **`bao-tree 0.16` `ChunkRanges` 集合**，并在 `BlobResponse` 之后发送**单个连续的 `bao-tree 0.16` 标准切片编码流**，直抵流 FIN；**不存在任何自定义 `BaoChunk` 帧、每块包头、长度前缀、CBOR 包装或压缩**。接收方以相同的 `ChunkRanges`、`size_bytes`、`BlockSize(4)`（16 KiB）与 `blake3_hash` 使用 `bao-tree 0.16` 解码器逐组解码验证。

* 每个 16 KiB 验证组必须在该组数据被写入暂存前完成对根哈希的验证；末组按实际长度验证。验证失败的组不得落盘（或立即丢弃未提交数据），并立即中止整个文件传输尝试。
* 每个切片只覆盖请求的组范围；源端不得发送请求范围之外的数据（防止无界放大与越界写入）。根哈希只取自请求的 `blake3_hash`；不得用源端响应头或控件提供的其他值替换。
* 小对象（≤ 16 KiB）不生成、不持久化 outboard，源端按需即时计算其单组切片；大对象可使用 / 重建 outboard。outboard 只是加速与续传缓存，不是信任根，也不得被当作新的内容来源。
* 所有组验证并写完后，流以 FIN 正常结束；提前 EOF、reset、额外字节或未覆盖全部请求组的流都视为失败，传输尝试不得提交。
* 接收方按组位图记录已验组，并仅在满足核心文档的 fsync / 检查点策略后才在崩溃恢复时信任这些组；未确认持久化的组在重启后按缺失重拉。

### 3.5.4 并发、验证与全路径续传

* **1–6 条自适应流**：每次传输尝试从 1 条流开始，按 RTT、对象大小与实测吞吐自适应开启至多 6 条并行双向流（沿用 ADR-002 的探针 / 回退理念）；未协商 BIT3 时严格 1 条流。各流必须请求**互不重叠**的区间，可由接收方把缺失区间拆成集合分发。控制 / 任务 / 心跳不受数据流阻塞（独立 ALPN 与独立流控）。
* **单区间 / 单组失败即中止**：任何一条流的 bao 验证失败都中止**整个传输尝试**（其他流 reset、未完成尝试不提交），并记录对应的 `BLOB_VERIFY_FAILED` / `TRANSFER_ABORTED` 错误；不得继续凑条或以“部分成功”提交文件。已通过验证并持久化的组保留，供后续重试按位图续传。
* **剪贴板直通路径**：交互式 Lazy Fetch 不经过任务调度器，直接向传输引擎申请流配额与数据面连接，具有高于后台任务的优先级；它同样使用本节的 16 KiB 验证组、位图与续传，不另造校验或传输实现。剪贴板 CAS 半成品位于 `staging/blobs/<blake3_hex>.part`，已验组位图随暂存管理（DDL / 不变量见核心文档）。
* **定向任务路径**：由任务调度器逐文件请求，单队列、全局至多 2 文件并发、每对端至多 1 文件；任务文件暂存位于 `staging/tasks/<task_id>/<file_index>.part`，已验证组位图持久化于任务文件行（`verified_groups`）。全部组验证后由 `ByteSink::commit_verified` 进行 CAS 提交或目标目录原子提交；任务完成后接收方发送 `TaskFileDone`。`evict_item_local_cache` 与 `trigger_gc(GcScope::Cache)` 绝不触碰任务暂存与在途任务。
* **续传**：网络中断、进程重启或控制会话替换后，只根据已持久化的 16 KiB 验证组位图计算缺失区间并重新发起；每次新尝试使用新的 `transfer_id`。不得使用单一字节偏移续传，也不得把未验证的半成品视为已拥有组；不因为剪贴板路径而禁用续传（两条路径共享同一已验证组机制）。
* **终态无二次全盘校验**：全部组在写入时已逐组对照根哈希验证，`commit_verified` 只需校验“全部组已验证 + 元数据”，不重读整文件计算哈希。任何 1 字节篡改在 16 KiB 组粒度立即触发失败；尝试失败不会在目标位置留下半文件。
* **源变化检测**：任务发送方在读取时检查源文件的大小 / mtime 与登记值，变化则中止并以 `BLOB_SOURCE_CHANGED` / `TASK_SOURCE_CHANGED` 报告；剪贴板 CAS 中的不可变 Blob 以根哈希为准。未来多源下载可把不同缺失组派发到多个持有同一明文根哈希的对端；当前只使用任务 / 条目来源对端。

### 3.5.5 明文 LAN 与未来云端 per-blob DEK 的边界

当前的 `cb/blob/1` 是**应用层明文**传输：`blake3_hash` 是对象明文字节的 BLAKE3 根哈希，bao-tree 证明与验证也针对明文字节。QUIC / TLS 1.3 保护其在网络上的机密性与完整性；Relay 只转发密文，看不到明文。本地 Blob 在当前范围以明文保存在 Profile 目录（由 OS 权限保护），OpLog 载荷按 §3.4.4 以 SpaceKey 加密后再出站。不要因为“LAN 明文”而省略 TLS / 会话授权，也不要把 QUIC 的传输加密误当作缓存/云端静态加密。

未来云端同步（后续扩展，M4）不得把 LAN 规则原样延伸：

| 方面 | 当前 LAN | 后续云端 blob |
|---|---|---|
| 对象身份 | 明文 `blake3_hash`（32 B） | 明文 `blake3_hash` 仍作为客户端内容身份保存在加密 OpLog；**上传键 / 服务端可见哈希是密文流的 bao-tree 根**，二者不是同一个值。 |
| 加密 | 应用层明文，QUIC 传输加密 | 每个 Blob 独立随机 32 字节 `blob_dek`；`blob_dek` 只存于客户端加密 OpLog / 受保护存储，服务端不可见。 |
| 服务端可见性 | 无（LAN 直连 / Relay 密文） | 服务端只见密文对象、密文长度与操作密文；不得下发 / 收集明文根哈希作为去重键。 |
| 去重 | 本地 CAS 按明文 BLAKE3 | 禁止跨用户明文去重与收敛加密；相同明文使用不同 `blob_dek` 产生不同密文根，服务端不能判断两对象相等。 |
| 校验 | 对明文做 bao-tree 16 KiB 验证 | 密文块有独立的 bao-tree / 完整性根，客户端解密后再验证明文 `blake3_hash`；两层验证不可混用。 |

因此：本地 CAS 与 LAN 请求继续以明文 `blake3_hash` 为唯一内容身份；未来上传时，`blob_dek` 必须随经加密的 OpLog 一起被客户端持有，明文根不得作为云端对象名 / 去重键 / 服务端校验输入。该边界在当前范围固定，避免 M4 时才重构数据模型；当前不实现任何云端传输。

SpaceKey 只用于 OpLog 载荷封装（§3.4.4）与（未来的）元数据保护，**不直接作为 Blob 内容密钥**；云端每个 Blob 使用独立的随机 `blob_dek`，不复用 SpaceKey，也不做跨明文内容去重。

# 4) Rust 核心（权威指针页）

> 本页只做导航，不承载 Rust Core 正文；为避免双事实源，任何 Core 规格、DDL、接口或实现约束只能维护在核心文档。

**唯一权威**：[ClipBridge项目核心文档.md](ClipBridge项目核心文档.md) 是 **Rust Core 详细规格的唯一权威**，覆盖：

* crate / 模块与依赖方向、运行时与执行体、单写者与只读连接池、`TaskTracker`、背压与关闭；
* Profile 目录、`state.db` DDL、内容寻址 Blob / outboard / staging、FTS5 有界检索、GC 与原子不变量；
* `cb_core_ffi` 的 UniFFI 控制面全表、类型化事件与错误、`cb_data_*` 零拷贝原语、关闭静默闸门；
* OpLog Per-Origin Version Vector 同步引擎、`SyncTransport` 预留、`TransferRef / ByteSource / ByteSink`、传输引擎与 `domain::tasks`；
* 独立日志层 `cb_log_store`、与 `cb_core` 的边界与启动恢复。

**顶层与接口**：架构总览、crate 布局与能力边界见 [docs/architecture.md](docs/architecture.md)；身份、密码学握手与线协议只以本文件 §3 为准；跨端构建与绑定见本文件 §0.1 与 §6。与 Core 存储 / 运行时有关的冲突以核心文档为准；与 §3 线协议冲突时以本文件 §3 为准并同步修正核心文档。

# 5) Windows 外壳（权威指针页）

> 本页只做导航，不承载 Windows 外壳正文；任何 Windows 外壳规格只维护在唯一权威文档。

**唯一权威**：[ClipBridge项目Windows外壳文档.md](ClipBridge项目Windows外壳文档.md) 是 **Windows 外壳详细规格的唯一权威**，覆盖 WinUI 3 / C# 壳的页面与信息架构、Home / History / Devices / Settings / Logs、QuickPaste、托盘、全局热键、自启、生命周期、ClipboardAdapter、CoreHost、事件泵与 Stores、安装 / 升级 / 卸载体验、MSTest 与 Windows CI 验收。

**跨文档约束**：

* 控制面 / 数据面、`cb_data_*`、回调闸门与绑定生成见本文件 §0.1 与 §6，以及核心文档；Windows 壳消费 UniFFI 生成的 C# 绑定，不手写控制面镜像。
* 能力归属以本文件 §2.1 为准：日志落盘与检索归 `cb_log_store` / 宿主日志层；策略唯一权威在 Core；系统剪贴板读写与防回环只经由唯一 `ClipboardAdapter`；Shell 不维护业务影子开关。
* Windows 安装器与发布边界见本文件 §6.3；不把 MSIX / StoreUpload / winget 纳入日常 CI 或手动发布工作流。

# 6) 开发与工程规范

本节定义仓库治理、CI 契约、发布边界与工程门禁。CI 的逐条现状与验收证据由 [docs/ci-architecture.md](docs/ci-architecture.md) 维护；本节规定必须对齐的约束和增补，二者冲突时以更具体的 CI 架构文档解释现行任务，但不得削弱本节的安全与不打包边界。

## 6.1 主线协作纪律

* **直接提交 `main`**：日常开发不要求 PR 流程；维护者直接提交 / 推送到 `main`。CI 仍可响应 PR 事件做检查，但不得强制把 PR 作为开发或发布前置，也不得创建分支或 PR。
* **无版本机器人**：`release-please` 及其工作流、配置和元数据已按显式决策移除，**不得以任何形式重新引入**（即使作为手动辅助）。CI 不自动改版本、不自动生成 changelog、不自动创建组件 tag 或发布 PR。
* **人工版本与变更记录**：版本号与 changelog 由维护者人工编辑并提交；版本源与产物必须一致（§6.2）。提交信息遵循 Conventional Commits 作为可读约定，但**不驱动**自动版本或自动发布。
* **提交前本地验证**：运行与改动匹配的检查（§6.6），不把问题留给远端；发现依赖漏洞、格式或测试失败时修复，而不是关闭门禁、加 `continue-on-error` 或忽略。
* **文档与决策**：架构 / 协议决策需要 ADR 记录（[docs/adr/](docs/adr/012-architecture-reset.md)）；根目录 4 份主文档是唯一规格来源，禁止复制正文；修改线协议 / 密码学时同步更新本文件 §3、测试矢量与核心实现说明。
* **安全测试数据**：测试使用隔离的数据目录与合成数据，不得读写真实用户数据库、真实凭据、真实签名材料或真实发布环境。
* **脱敏诊断边界**：脱敏诊断包内容约束与发布前安全核对清单见 [工程计划](docs/engineering-plan.md)。

## 6.2 版本管理与发布边界

* 采用分组件 SemVer，组件版本只存在于其构建系统权威文件；不得新增散落的 `VERSION` 文件或第二套版本清单。

| 组件 | 路径 | 版本载体（权威） |
|---|---|---|
| Rust Core / FFI / 日志 crate | `crates/cb_core`、`crates/cb_core_ffi`、`crates/cb_log_store` | 各自 `Cargo.toml` 的 package version，由 `Cargo.lock` 锁定依赖。 |
| Windows 壳 | `platforms/windows/ClipBridgeShell_CS` | `Version.props`（及与之关联的工程属性）。 |
| Android 壳 | `platforms/android/ClipBridgeShellAndroid` | Gradle 工程 / 版本目录中的版本配置。 |
| macOS 壳 | `platforms/macos/ClipBridgeShell_macOS` | Xcode 工程 / 目标的版本设置。 |

* `cb_core_ffi` 与生成的绑定不作为独立 SDK 发放；它们随 Core 与三端壳在同一提交中演进。线协议当前版本为 1（`cb/ctrl/1` / `cb/blob/1`）：破坏性变更提升 ALPN / 协议版本，新增可选行为使用能力位，不依赖硬编码单版本号拒绝演进。
* 发布不由自动版本机器人触发。公开 Windows 发行只能由显式手动发布工作流按选定的提交、版本和产物触发；发布前核对版本源、提交与验收证据。详细规则见 [docs/windows-release.md](docs/windows-release.md)。
* 可发布 Windows 资产范围固定为：机器级 **MSI**、用户级 **EXE**、便携 **ZIP**（单一 Unpackaged WinUI 3 交付形态）。
* 不得为了“测试 CI”而 dispatch 发布工作流或修改签名 / 环境设置；不得从不可信 PR 自动取得可发布产物；已公开的已验资产不得静默覆盖。

## 6.3 日常 CI 契约（`schemaVersion=2`）

* 现行契约是 `schemaVersion=2` 的 **7 个 job / 5 个固定任务**：

```text
changes → ci-config / rust / windows / android / macos → ci-result

固定计划任务：ci-config、rust、windows、android、macos（共 5 个）
job 集合：changes、ci-config、rust、windows、android、macos、ci-result（共 7 个）
```

* 变更计划没有 `packages` 字段，也没有日常打包 / 签名 job。`changes` 负责计算必跑任务；`ci-config` 运行受限的语法、分类规则、脚本 AST 与已变更文档链接检查；`ci-result` 使用 `always()` 汇总；失败、取消或意外跳过不能被掩盖，必跑任务被跳过不等于成功。
* 平台入口保持为 [scripts/ci/rust.ps1](scripts/ci/rust.ps1)、[scripts/ci/windows.ps1](scripts/ci/windows.ps1)、[scripts/ci/android.sh](scripts/ci/android.sh)、[scripts/ci/macos.sh](scripts/ci/macos.sh)；共享 Rust / ABI 输入必须传播到 Windows、Android 与 macOS。这些入口统一构建 `crates/cb_core_ffi` 并编译生成绑定。
* 普通 push / PR 只构建并测试**受影响平台**的真实应用与原生库；纯文档改动走轻量检查，不占用重型平台资源。平台验收必须针对真实目标：Windows 真实 DLL + MSTest、Android debug APK + JNI / ABI 检查、macOS 真实 Xcode 应用目标；不得用占位工程、空测试或接受降级来冒充通过。
* 日常 CI **不构建任何 Windows 安装器**（MSI / EXE / ZIP）。安装器、签名与发布只在手动 Windows 发布工作流中处理；Android debug APK 与 macOS `.app` 是平台集成产物，不属于 Windows 安装器，不能借此删除平台构建检查。
* 依赖安全检查与工具版本固定按 [docs/ci-architecture.md](docs/ci-architecture.md) 的平台责任执行；新增的绑定门禁与架构门禁在现有 7 job / 5 task 契约内增补（§6.4），不得以新增日常打包 job 作为实现方式。若未来确实需要新增 job，必须先修改 CI 架构文档与计划契约测试。
* 普通 CI 不发布、不创建分支 / PR、不申请写权限；不依赖生产秘密。手动发布入口获得的最小写权限仅用于其发布任务。
* CI 架构文档描述的检查必须覆盖 `cb_core_ffi`、生成的 C# / Kotlin / Swift 绑定与架构门禁；不得把平台分发面检查当作绑定门禁的替代品。

## 6.4 工程门禁增补

### 6.4.1 `uniffi` / `uniffi-bindgen-cs` 版本锁与生成绑定 diff

* **版本锁**：`uniffi` 精确锁定 `=0.31.0`（由 `Cargo.toml` 精确约束与 `Cargo.lock` 固化）；`uniffi-bindgen-cs` 精确锁定标签 `v0.11.0+v0.31.0`（commit `e10ce410eb3a10cc19c7928b93ea8d84e038c034`，以 `--rev <SHA> --locked` 校验）。官方 `uniffi-bindgen` 与三端壳消费的生成绑定必须来自同一 `uniffi` 版本。违反任一项即 CI 失败，不得用 `latest`、分支 HEAD 或“本地可用”的生成器。
* **单一 pin 来源**：版本 pin 必须由仓库内单一来源校验（`Cargo.lock` 与 [工程计划](docs/engineering-plan.md) 规定的工具版本清单及 CI / 生成脚本相互校验）；任何在多个 workflow / 脚本中各自写死版本的行为都视为缺陷。升级时三件套、生成快照与平台编译在同一维护者提交中更新。
* **生成绑定 diff**：C# / Kotlin / Swift 的生成文件作为**只读快照**提交在仓库；CI 用锁定的生成器重新生成到临时目录、统一 LF 规范化后与提交快照逐字节比较，出现 diff 即失败。不得只检查“文件存在”，不得把手写控制面绑定放入白名单，也不得让生成器输出成为未跟踪文件。生成文件头必须标识生成器与版本，并禁止人工编辑。
* **三端消费**：每个平台任务必须用提交的生成绑定编译真实目标并做绑定冒烟（异步调用、类型化错误、回调静默关闭、`cb_data_*` 零拷贝路径）；C# 覆盖 JIT 与 R2R / Native AOT。仅生成不编译、仅单元测试不加载原生库、或仅构建原生库而不消费绑定，都不算通过。
* 本地与 CI 共用 `scripts/ci/generate-bindings.ps1` / `.sh`（M0 建立）；未安装 / 版本不符 / 无法验证生成器版本时明确失败，不静默使用系统上的任意版本。

### 6.4.2 依赖安全门禁（不得降级）

* Rust 继续以 `cargo deny` 检查 `advisories`、`bans`、`licenses`、`sources`；既有 [deny.toml](deny.toml) 的收窄豁免必须保留逐条理由、影响分析与重新评估条件。**不得把门禁改成 `continue-on-error`、删除 advisory / source 检查、把失败改为警告或扩大为无条件全局忽略来换取绿色。**
* 当前依赖的 `iroh 1.x`、`bao-tree`、`uniffi`、`cb_core_ffi`、`cb_log_store` 及其传递依赖全部纳入同一 Rust 检查；窗口内没有“核心新依赖暂不检查”的例外。
* 既有 NuGet 漏洞清单查询（Windows 任务）、Gradle / Maven 锁定图 OSV 扫描（Android 任务）、Actions 与下载工具的版本 / SHA pin 检查（`ci-config`）保持有效；扫描零个包、缺锁文件、服务不可用或无法取得漏洞数据不得视为安全通过。
* 禁止项：新增第二套跨端 FFI 导出面、引入 `iroh-docs` / `iroh-gossip`、恢复 TCP fallback / 自建 TLS 证书链 / 手写 FFI 桥。它们同时是架构约束与 cargo / 构建依赖约束，应在 `cargo deny` bans 或等价机械检查中阻断。
* 确需例外时，按 CI 架构的最小权限、限期、逐条记录方式审批，并在到期或条件变化时重新评估；不得以“已知漏洞但先通过”作为长期状态。

### 6.4.3 协议与密码学回归门禁

* 本文件 §3 的字节级规则必须有可审计的**黄金矢量**与负向测试：`account_id_hash`、SpaceKey 包裹 AAD、`KeyConfirm`（按角色）、SAS（含前导零）、`opaque_session_key` 派生、`key_check`、OpLog 出站 AEAD AAD、`session_proof`、CBOR 整数键 / 未知键忽略 / 重复键拒绝 / 帧上限。
* 握手负向测试必须覆盖：无共同版本、账号哈希不一致、OPAQUE 失败、EKM 不一致导致 KeyConfirmation 失败、非对称角色 MAC 错误、预认证超时、帧过大、票据过期与重放、重复 Hello / 乱序握手。任何安全性相关测试失败不得用“重生成矢量”掩盖。
* 数据面测试必须覆盖：范围越界 / 重叠、`block_size != 4`、哈希不一致、Path / target 未授权、任意哈希探测不返回存在性、16 KiB 组任意一字节篡改立即拒绝、跨会话授权证明失效、控制会话替换后旧 Blob 连接被拒绝。
* 与协议相关的黄金矢量文件、CBOR fuzz 或等价解析健壮性检查由 `rust` 任务运行；三端至少有一个生成绑定的端到端冒烟覆盖控制面 + 数据面。新增能力位或消息类型时必须同时新增前向兼容测试（旧端忽略未知键 / 类型 / 能力位）。
* 量子威胁不属于当前范围；不得擅自更改 Ed25519 / OPAQUE / Argon2id / BLAKE3 / bao-tree 算法或参数。算法 / 参数升级按协议版本变更处理。

### 6.4.4 架构即代码机械门禁索引

以下索引来自 [docs/architecture.md](docs/architecture.md) §9.1、[ADR-011](docs/adr/011-directed-transfer-task.md) §4.10 与核心文档的约束；本条只做索引，具体测试与模块路径以核心文档为准。实现入口沿用并扩展 `scripts/ci/arch-gates.ps1`。

| 门禁类别 | 强制约束（摘要） | 机械检查 / 证据 | 权威定义 |
|---|---|---|---|
| 依赖方向 DAG | `L0 ← L1 ← L2 ← L3` 单向；`cb_core::transfer` 零业务表 / 业务模块依赖；`domain::tasks` 不直接依赖 `iroh` API、ALPN 名或 bao 证明；`cb_core` 不依赖 `logs.db` / `cb_log_store`；只有 `crates/cb_core_ffi` 单原生库导出 `{cb_core, cb_log_store}` 双 UniFFI namespace + `cb_data.h` 5 函数。 | `arch` 测试 + workspace crate 物理隔离 + `cargo tree` + 导出符号审计。 | 架构总览 §1.3 / §9.1；核心文档。 |
| 能力唯一出处 | 哈希（`util::hash` / `blake3`）、时间（`util::time`）、路径安全（`util::path`）各有唯一出口；策略唯一权威在 Core；日志只走独立日志层；系统剪贴板只经由唯一 ClipboardAdapter。 | `clippy.toml` 的 `disallowed_methods` / `disallowed_types`、注入测试、壳侧架构测试与接口审查。 | 本文件 §2.1；核心文档；壳文档。 |
| 执行与背压 | 禁止裸 `tokio::spawn`（全部结构化 `TaskTracker`）；关键命令禁止 `let _ = try_send(...)` 静默丢弃；异步路径禁止阻塞写库；`health()` / `status()` 零 SQL / 零跨线程往返。 | `arch` 测试 + 行为集成测试 + clippy。 | 架构总览 §9.1；核心文档。 |
| 数据面零拷贝红线 | UniFFI 控制面 DTO 不得出现大载荷 `Vec<u8>` / Base64 正文（仅允许缩略图 / 摘要等小上限）；大文本、图片、文件只走 `cb_data_*` 零拷贝原语；正文严禁 JSON 过界。 | Schema / API 静态检查 + 性能基准 + 绑定产物审查。 | 本文件 §0.1 / §2.1；核心文档。 |
| 跨端绑定同步 | `uniffi` / `uniffi-bindgen-cs` 版本锁、生成绑定快照 diff、三端真实编译与冒烟；禁止手写控制面绑定。 | §6.4.1 的 CI 门禁。 | 本文件 §0.1 / §6.4.1。 |
| 协议底座唯一性 | 只使用 `iroh 1.x` 的传输 / 发现 / 中继；仅 `cb/ctrl/1`、`cb/blob/1` 两个业务 ALPN；无 TCP fallback、无自建 TLS、无 `iroh-docs` / `iroh-gossip`；只有唯一 MeshManager。 | 依赖 bans、架构测试、协议 golden vectors、审查禁止项。 | 本文件 §3.2 / §3.4 / §3.5。 |
| 任务层专属 | `TransferState` 只允许在 `cb_core::transfer` 内迁移；任务落点必须经 `util::path` 三闸门；任务只发类型化 `TaskUpdated` / `TransferProgress`；任务层不重写流控、bao 或校验。 | 架构测试、状态机单测、路径负例、事件 Schema 检查。 | [ADR-011](docs/adr/011-directed-transfer-task.md)；核心文档。 |
| 协议 / 密码学矢量 | 本文件 §3 的固定字节级矢量与负向测试全部通过；失败不得重生成掩盖。 | `rust` 任务的黄金矢量 / fuzz / 集成测试。 | 本文件 §3；§6.4.3。 |
| 禁止项边界 | 平台独立 FFI crate、手写头文件、手写控制面绑定与第二套导出面不得引入。 | 构建清单 / 依赖检查 / 代码搜索 + 审查。 | 本文件 §0.1 / §6.1 / §4 / §5 / §7。 |

## 6.5 格式与文档规范

* 全仓库使用 `.editorconfig`；Rust 使用 `rustfmt.toml` 的 `hard_tabs = true`，C# 由 `.editorconfig` + `dotnet format` 统一；不使用 clang-format / clang-tidy。生成绑定不手改、不纳入人工格式化；格式检查以生成结果为准。
* 根目录主文档使用 UTF-8、**LF 行尾**、闭合的代码围栏与可解析的相对 Markdown 链接。任何跨文档引用必须指向真实存在的文件或明确的章节；改变文档结构时同步修正引用。`ci-config` 对本次新增 / 修改文档做本地链接检查；不得以“历史文档未整治”为由跳过本次变更的链接。
* 文档单一事实源：只在本文件维护总纲 / 协议 / 工程，只在核心文档维护 Core，只在外壳文档维护对应平台；总览与 ADR 用于决策导航。不在多份文档复制整段规格。
* 架构决策使用 ADR：记录背景、决定、后果、替代方案与否决理由；推翻旧决策需新 ADR 明示。ADR 可以记录历史决策，但当前实现规格仍归唯一权威文档。

## 6.6 开发者执行清单

1. 先阅读 [AGENTS.md](AGENTS.md) 与改动相关的唯一权威文档；核对 §0 导航，避免在错误文档维护内容。
2. 保持改动聚焦在当前层；跨协议、存储、身份或 FFI 变更要同时检查 Core、绑定生成与三端壳影响。
3. 运行受影响组件的本地验证：

```powershell
# Rust 工作区（与 CI 同序）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check advisories bans licenses sources

# Windows 壳（真实 DLL + C# 格式 / 构建 / MSTest）
pwsh -NoProfile -File scripts/ci/windows.ps1 -OutDir dist/ci/windows
```

   Android / macOS 使用 `scripts/ci/android.sh`、`scripts/ci/macos.sh` 的入口；M0 起还应运行绑定生成 / diff 检查。测试使用隔离数据目录。
4. 直接提交 / 推送到 `main`（不要求 PR 流程）；观察 CI 结果并修复失败；不创建版本机器人分支、不自动改版本。
5. 需要发布 Windows 时，由维护者先人工更新版本源与 changelog 并提交 `main`，再通过手动发布工作流选择提交、版本、MSI / EXE / ZIP 与发布方式；稳定发布需环境审批。细节见 [docs/windows-release.md](docs/windows-release.md)。
6. 线协议 / 密码学变更必须同时更新 §3、黄金矢量与实现文档；任何偏离本规范的临时实现都不能以“先合并后补文档”结束。

# 7) macOS 外壳（权威指针页）

> 本页只做导航，不承载 macOS 外壳正文；任何 macOS 外壳规格只维护在唯一权威文档。

**唯一权威**：[ClipBridge项目MacOS外壳文档.md](ClipBridge项目MacOS外壳文档.md) 是 **macOS 外壳详细规格的唯一权威**，覆盖 SwiftUI / AppKit 分层、菜单栏与窗口行为、全局热键、QuickPaste、Keychain 凭据注入、事件泵、Xcode 工程、生成 Swift 绑定接入、真实应用目标构建、生命周期与 macOS 验收。

**跨文档约束**：

* FFI、数据面、回调闸门、日志归属与策略权威遵循本文件 §2.1、§0.1 与核心文档；macOS 壳使用 `uniffi` 生成的 Swift 绑定并静态链接单一原生库 `libcb_core_ffi.a`（同时导出 `cb_core` 与 `cb_log_store` 两个隔离的 UniFFI namespace），不使用 `dlopen` 手工桥，也不以 SwiftPM 桩作为验收对象。
* macOS 的生产构建必须走真实 Xcode 目标与共享 scheme；最低系统、Xcode 版本与工具链沿用 CI 架构固定值（当前基线见 [docs/ci-architecture.md](docs/ci-architecture.md)）。不把“占位工程可编译”当作 macOS 外壳完成。

# 8) Android 外壳最小宿主契约

> **定位与克制**：在 M0–M3 期间 Android 仅作为“通知栏手动发送 + 定向文件收发 + CI 原生集成”的最小薄壳推进，不单独开设第四份大文档；本节是 Android 最小宿主的唯一权威契约，交互与边界承接 [ADR-006](docs/adr/006-android-notification-clipboard-send.md) 与 [ADR-011](docs/adr/011-directed-transfer-task.md)。

## 8.1 原生库、Kotlin/JNA 绑定与 16 KB 页对齐

* **单原生库与 ABI**：沿用 `scripts/ci/android.sh` 与 Gradle（API 26+，NDK `26.3.11579264`，AGP `8.13.2`，Gradle `8.13`，JDK 21），交叉编译 `crates/cb_core_ffi` 为 `libcb_core_ffi.so`（`aarch64-linux-android` 与 `x86_64-linux-android`），输出到 `jniLibs/<abi>/libcb_core_ffi.so`。
* **16 KB ELF 页对齐**：所有编译进 APK 的 `.so`（包括 `libcb_core_ffi.so` 与 JNA `libjnidispatch.so`）必须在链接参数中配置 `-C link-arg=-Wl,-z,max-page-size=16384`，并在 `scripts/ci/android.sh` 中校验 ELF `PT_LOAD` 对齐满足 Android 15/16 的 16 KB 页面要求。
* **生成绑定布局**：与工作区 `uniffi = "=0.31.0"` 同版本的官方 `uniffi-bindgen` 生成 `cb_core` 与 `cb_log_store` 两套只读 Kotlin 绑定（依赖 `net.java.dev.jna:jna:5.18.1@aar`，保留既有 ProGuard/R8 keep 规则），提交至：
  * `platforms/android/ClipBridgeShellAndroid/app/src/main/java/uniffi/cb_core/`
  * `platforms/android/ClipBridgeShellAndroid/app/src/main/java/uniffi/cb_log_store/`
* **数据面接入（`ByteBuffer.allocateDirect`）**：`cb_data.h` 五个函数通过最小 JNA `@JvmStatic external` / `Native` 声明封装在唯一 `DataPlaneBridge.kt`；调用 `cb_data_ingest_bytes` 时优先传由 `ByteBuffer.allocateDirect` 分配的直接缓冲区指针且**仅在同步 JNI 调用期间有效**，`cb_data_read_slice` 返回 `CbSlice{ptr, len}` 在租约释放前只读拷贝，严禁在跨边界对象析构后访问指针。

## 8.2 Keystore `DeviceKey` 与备份排除

* **目录隔离**：`data_root` 置于 `context.noBackupFilesDir.resolve("clipbridge")`（防止系统自动备份把其他设备专属状态同步到新手机），`logs.db` 置于 `context.filesDir.resolve("logs/logs.db")`（与 `profiles/` 物理分离）。
* **`AndroidManifest.xml` 强制约束**：声明 `android:allowBackup="false"` 并配置 `android:dataExtractionRules` 显式排除 `clipbridge/` 与密钥加密文件，杜绝通过系统云备份复制 `DeviceKey` 导致跨机双端点身份克隆。
* **Android Keystore `KeyStoreProvider`**：
  * `clipbridge/profile/<profile_id>/device_key` 对应 Android Keystore 硬件支持/TEE 内的主对称密钥别名 `cb_master_<profile_id>`（`AES/GCM/NoPadding`, 256-bit）；
  * 每次 `store_device_key(profile_id, seed32)` 用该 Keystore AES-GCM 密钥加密 32 字节 Ed25519 seed，将 `IV(12) || ciphertext+tag(48)` 写入 `noBackupFilesDir/keystore/<profile_id>.key`；`load_device_key` 解密返回原始 32 字节；
  * **同步非交互约束**：`KeyStoreProvider` 回调仅做纯加密读写，绝不弹出生物识别提示框或切回主线程（不设 `setUserAuthenticationRequired(true)` 阻断后台/启动解锁），失败时直接返 `CoreError::KeyStoreFailure`。

## 8.3 宿主模式、通知栏发送与前台传输保活

* **通知栏手动发送（[ADR-006](docs/adr/006-android-notification-clipboard-send.md)）**：不后台轮询剪贴板，不把 Shizuku 作为普通用户前置。点击通知按钮直接触发 `PendingIntent.getActivity()` 启动非导出透明浮动 Activity → 在 `onWindowFocusChanged(true)` 获得真实焦点后读取一次当前纯文本 → 立即在后台协程依次调用 `cb_data_ingest_bytes` 与 `ingest_clipboard_meta` 并关闭 Activity。UI 必须精确区分“已读取 / 已交给发送 / 发送中 / 对方已收到”。
* **宿主信号**：通过 `ConnectivityManager.NetworkCallback` 与 `ProcessLifecycleOwner`（或 `Application` 前后台回调）上报 `HostSignal::NetworkChanged`、`AppForeground`、`AppBackground`。
* **前台传输服务与系统配额**：
  * 在后台进行定向文件收发或大 Lazy Fetch 时，由前台服务（`foregroundServiceType="dataSync"`；面向 Android 14+ 评估 `WorkManager` User-Initiated Data Transfer `UIDT` 用于用户显式发起的长传任务）维持进程活跃并向用户展示可取消通知；
  * 受 Android 15+ `dataSync` 前台服务 6 小时配额与厂商 Doze 约束：配额耗尽或被系统限制时，Core 不标任务为永久失败，保留已验 16 KiB 组位图并将任务维持在 `Queued`（`reason = "android_fgs_quota"` 或 `"app_restart"`），待下次回到前台或重新连网后断点续传。

## 8.4 SAF 两阶段导入导出边界

* **发送端文件导入**：用户通过 `ActivityResultContracts.OpenMultipleDocuments` 选中的 `content://` URI 不能直接作为裸路径交给 Core；Shell 先流式写入受控应用私有暂存或经 `/proc/self/fd/<fd>`（调用期安全打开）交由 `create_transfer_task` / `cb_data_ingest_file` 读取并尽快关闭。
* **接收端导出**：`profile_policy.transfer.download_dir` 固定指向应用私有目录（`noBackupFilesDir/clipbridge/downloads` 或 `filesDir/incoming`，严禁直接把公共下载 `content://` tree URI 写死进 Core）。当任务或子文件提交到私有目录达到 `Completed` 后，Android 壳在 UI 呈现为**“已接收待导出到公共存储（SAF）”**；用户触发保存或授予 SAF 目录树权限后，Shell 通过 `DocumentFile` / `ContentResolver` 流式复制到用户选定公开目录并提示完成（Core 仍只对应用私有目录原子 `rename` 负责）。
