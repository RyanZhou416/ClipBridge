# 4) Rust 核心（详细设计规范）

> **状态：唯一详细规格（2026-12-15 定稿，实施按此文档直接编码）。**
>
> 本文件是 **ClipBridge Rust Core**（含 `cb_core`、`cb_core_ffi`、`cb_log_store` 及 `tools/relay`）的唯一详细规格权威。
> 顶层架构总览见 [docs/architecture.md](docs/architecture.md)，架构决策见 [ADR-012](docs/adr/012-architecture-reset.md)，线协议与密码学握手见 [ClipBridge项目文档.md](ClipBridge项目文档.md) §2–§3。
>
> 本文件中的“必须 / 禁止 / 应 / 可”是规范性用语；代码、SQL、Rust 签名、路径、标识符保留英文。任何与本文件冲突的实现，要么改实现，要么在同一次变更中同时修正本文件与另外三份主文档，不得只在代码里“兼容处理”。

## 4.0 文档定位、权威层级与约定

### 4.0.1 唯一权威与契约锚点

| 主题 | 唯一权威 | 本文件的义务 |
|---|---|---|
| 顶层目标、边界、路线图 | [docs/architecture.md](docs/architecture.md) | 必须与其 §0–§9 一致，不得引入被其否决的架构 |
| 架构决策与取舍 | [ADR-012](docs/adr/012-architecture-reset.md) | 必须承接其五项决策与当前架构约束 |
| **Rust Core 的行为、类型、签名、存储、同步、传输与验收** | **本文件** | 可直接照着实现；其他文档不得另立第二套 Core 细节 |
| 线协议（帧、握手消息、ALPN、`cb-pair://` 编码）与密码学握手 | [ClipBridge项目文档.md](ClipBridge项目文档.md) §2–§3 | 只引用，不重定义；本文件给出 Core 的职责与实现约束 |
| 定向文件传输任务 | [ADR-011](docs/adr/011-directed-transfer-task.md) | 任务的 4 条控制消息、状态机、落点与调度必须按 ADR-011 落地 |
| 多流自适应理念的历史实证 | [ADR-002](docs/adr/002-adaptive-large-file-transfer.md) | 只承接理念；不得重新引入 `quinn`、SHA-256 整文件校验、`.cbpart` 位图 |
| 账号口令熵与 160-bit 恢复密钥 | [ADR-003](docs/adr/003-account-password-entropy.md) | `AccountRootKey` 与恢复密钥的密码学根必须按当前规范升级 |
| OPAQUE 的保留结论 | [ADR-001](docs/adr/001-auth-opaque-removal.md) | OPAQUE 仍为账号证明；改用当前 EKM 绑定与 `PendingTrust` |

**冲突裁决顺序**（只在此处写一次，后文不再重复）：

1. 产品取舍、边界与非目标：`docs/architecture.md` → `ADR-012`；
2. 线协议字段、握手消息编码、ALPN 与网络层行为：`ClipBridge项目文档.md` §2–§3；
3. Rust Core 的类型、内部结构、SQLite 模式、同步/传输算法、UniFFI 与 C 数据面签名：本文件；
4. 外壳 UI、系统集成与宿主日志页：外壳文档（Windows / macOS），本文件只给 Core 的输入输出契约。

发现同级文档互相矛盾的，按上述顺序裁决，但**必须把被裁决文档也改到一致**；禁止“文档写 A、代码做 B、另一份文档写 C”。

### 4.0.2 规范用语

- **必须 / 禁止**：违反即为门禁红或缺陷，不接受“以后补”。
- **应**：默认必须；偏离必须在代码注释中写明原因与负责人。
- **可**：实现可自由选择；选择后必须保持可测试。
- 本文的 `Rust` 签名是逻辑契约；UniFFI 生成器会按自身规则生成语言绑定，但**类型、字段、枚举分支、错误分类与语义**不得改变。
- 每个有界队列、超时、上限与并发预算，只有“唯一出处”常量（见 §4.11）；不得在调用点硬编码第二份。

### 4.0.3 标识符、字节序与规范化

| 标识 | 定义 / 规范文本 | 生成与校验 |
|---|---|---|
| `account_uid` | 账号的规范形式：Unicode NFKC、两端去空白、大小写折叠（`to_lowercase`）后的字符串；1–254 个 UTF-8 字节，禁止 NUL 与控制字符 | 由 Shell 输入、Core 规范化；派生 `AccountRootKey` 盐时必须使用规范形式（见 §4.3.2） |
| `profile_id` | 1–64 个 UTF-8 字节，只允许 `[a-z0-9-]`；每个 Profile 唯一 | Shell 生成；Core 在 `CoreConfig` 中校验，禁止路径穿越 |
| `endpoint_id` / `device_id` | 32 字节 Ed25519 公钥的**小写十六进制**（64 个字符）；两者为同一值 | 由 OS 密钥库中的 `DeviceKey` 公钥导出；禁止使用 iroh 的 Display 形式作为持久化主键 |
| `space_id` | 1–64 字节 `[a-z0-9_-]`；默认空间固定为 `default` | Core 生成 |
| `item_id` | UUIDv7 规范小写连字符形式（36 字符）；时间有序 | 捕获端生成；禁止用内容哈希或设备名拼 id |
| `blake3_hex` | 32 字节 BLAKE3 Root Hash 的小写十六进制（64 字符） | 只能由 `util::hash` 生成/校验 |
| `task_id` / `transfer_id` | UUIDv7 规范小写形式；`task_id` 由发起方生成，`transfer_id` 由接收方每次尝试生成 | 幂等键分别以 `task_id`、`(transfer_id, range)` 管理 |
| `op_id` | `<origin_device_id>:<hlc_ts_ms>:<hlc_counter>`（十进制，无补零），全局唯一 | 只能由 `sync::oplog` 生成；与 `oplog` 的 `(origin_device_id, hlc_ts_ms, hlc_counter)` 唯一约束同源 |
| `Hlc` | `(ts_ms: i64, counter: u32)` 的字典序；跨设备比较按 `(ts_ms, counter, origin_device_id)` | 只能由 `util::hlc` 生成 / 观察（见 §4.8.2） |
| `lease_id` | `u64`，每个 `instance_id` 进程内单调分配，永不复用；`0` 无效 | 只能由 C 数据面注册表分配；跨进程无意义 |
| `instance_id` | `u64`，宿主在同一进程内分配给一个 Core 实例；同一进程内唯一 | 由 Shell 生成并在 `CoreConfig` 传入；`cb_data_*` 用它寻址实例 |
| `account_uid` 盐输入 | `BLAKE3("cb-ark-salt" \|\| canonical_account_uid 的 UTF-8 字节)`，32 字节 | 用 `blake3::hash` 计算；不得加 pepper、不得换顺序 |

所有跨设备二进制整数使用大端序（网络序），除非协议/密码学库另有定义。所有签名、哈希、AEAD 标签使用常量时间比较。所有密文/哈希的文本表示均使用小写十六进制，Base64 只允许出现在 `PairTicket` URI 的 `base64url` 段与明确标注的导出格式中。

### 4.0.4 当前架构边界

- 当前使用线协议 ALPN `cb/ctrl/1`（控制面）与 `cb/blob/1`（数据面）、UniFFI 控制面、`<data_root>/profiles/<profile_id>/` 存储。
- 当前只保留这一套架构：不提供第二套协议、C ABI、手写头文件或表结构的兼容路径。
- 初始 schema 的 `PRAGMA user_version = 1`；后续 schema 演进必须提供显式迁移，禁止以“删表重建”作为正常升级路径。

### 4.0.5 工具链与跨端绑定版本锁

| 项 | 约束 | 强制手段 |
|---|---|---|
| Rust 工具链 | 由 `rust-toolchain.toml` 固定（当前文件值；任何人不得用 stable/latest 静默回退） | CI 读取 `rust-toolchain.toml`；修改触发全量 CI |
| Core 依赖 | `iroh 1.x`、`BLAKE3`、`bao-tree 0.16`、`rusqlite`、`opaque-ke`、Argon2id 等由 `Cargo.lock` 锁定 | CI `--locked`；依赖升级单独提交 |
| 控制面绑定 | `uniffi = "=0.31.0"`（`Cargo.toml` 精确约束 + `Cargo.lock` 固化）+ NordSecurity `uniffi-bindgen-cs` tag `v0.11.0+v0.31.0`（commit `e10ce410eb3a10cc19c7928b93ea8d84e038c034`），二者版本配对锁死 | `Cargo.lock`、单一工具清单（见 [engineering-plan.md](docs/engineering-plan.md)）与 CI 生成绑定 diff |
| C# 目标 | .NET 10 WinUI3，JIT、R2R 与 Native AOT 均需通过绑定编译/冒烟 | Windows CI；`uniffi-bindgen-cs` 生成结果编译验证 |
| Swift / Kotlin 绑定 | 由同一 `uniffi` 版本生成；SwiftPM/Xcode 与 Gradle 各自消费 | Windows/Android/macOS 流水线编译与最小冒烟 |
| C 数据面头文件 | **只有一份** `crates/cb_core_ffi/include/cb_data.h`；三平台共用，不得再生成三份 | 头文件符号/签名与 cdylib 导出集比对 |
| 绑定生成物 | 各外壳的生成目录纳入版本控制或 CI 临时生成后逐字 diff（由 CI 明确其一） | 任一生成物与生成器输出不一致即失败 |

> 版本升级规则：升级 `uniffi` 或 `uniffi-bindgen-cs` 必须同一提交更新版本锁、生成物、三端编译与冒烟证据；禁止只升一边。

---

## 4.1 范围、设计原则与不变式

### 4.1.1 范围

Rust Core 必须提供：

1. **身份与空间密钥**：每 Profile 独立 Ed25519 `DeviceKey`、`AccountRootKey`、160-bit 恢复密钥、随机 32-byte `SpaceKey` 双包裹、密码轮换、离线双初始化空间收敛、跨网配对票据。
2. **安全组网**：唯一 `iroh::Endpoint` + per-ALPN `Router`；`cb/ctrl/1` 控制面与 `cb/blob/1` 数据面；mDNS、QNT NAT 穿透、`iroh-relay`；RFC 7250 RPK 双向 TLS 1.3、TLS EKM、OPAQUE 账号证明、双向 KeyConfirmation、设备信任状态机。
3. **剪贴板域**：多表示模型（`text` / `rich_text` / `image` / `file_list`）、元数据同步、交互优先的 Lazy Fetch、FTS5 检索、本地历史与缓存治理。
4. **定向传输域**：ADR-011 的持久任务队列、6 状态 + `reason`、单队列调度、暂停/恢复/取消/重试、跨重启续传、目标目录落点安全。
5. **统一传输引擎**：`TransferRef` / `ByteSource` / `ByteSink` 三接缝；`BLAKE3 + bao-tree` 16 KiB 验证组；全路径多流安全续传；1–6 条自适应并发流。
6. **存储与同步**：Profile 物理隔离、`state.db` 完整模式（含 FTS5）、不可变 Blob CAS、OpLog、Per-Origin Version Vector（`sync_watermarks`）、Tombstone Wins 与 30 天保留窗口、留出云端 E2EE `SyncTransport` 与后续扩展的 `BIT4` 扩展槽（**当前范围不做 OpLog Compaction、不做 Snapshot Rebase**）。
7. **FFI 边界**：UniFFI 控制面、`cb_data_*` 零拷贝 C 数据面、回调静默闸门、结构化日志流；`logs.db` 完全移出 `cb_core`，由独立 `cb_log_store` 承接。
8. **可运维性**：Profile 排他锁、单写者三级背压、只读连接池、纯原子 `health_snapshot()`、结构化 `TaskTracker`、独立取消令牌、6 阶段有界 Shutdown、宿主信号。

**明确不做**（防止范围爆炸；如要重新打开必须先在 ADR 层记录）：

- 不引入 `iroh-docs` / `iroh-gossip` / 动态插件总线；
- 不做 Transactional Outbox、分布式共识、跨设备强一致事务；
- 不做多级抢占式任务优先级车道；不做任务部分接受、每块应用层校验消息；
- 不在 Core 内实现 `logs.db` 查询、分页、删除、统计 API；
- 不做云端收敛加密（convergent encryption）或跨设备基于哈希的内容探测；
- 不做协议双轨、手写 JSON C ABI 或兼容表补丁；
- 不做 `account_uid` 过滤列（Profile 目录即隔离边界）。

### 4.1.2 设计原则

1. **单写者、无可变共享**：一个 Profile 只有一个 SQLite 写拥有者；跨执行体只传消息，不共享锁。
2. **异步不阻塞、阻塞不异步**：网络/事件循环不做 SQLite、文件 IO、阻塞通道等待；CPU 重活与文件 IO 走带预算的阻塞池/专用线程。
3. **内容寻址、不可变 Blob**：所有物理字节归 Blob 账本管理；条目只是引用关系；删除用 Tombstone，不做就地改写内容。
4. **E2EE 边界**：SpaceKey 只以被包裹形式落库；`AccountRootKey`、恢复密钥与账号口令不落普通文件；同步的 OpLog 载荷以 SpaceKey 加密；LAN 明文 Blob 由 TLS 1.3 保护并在本地以明文 CAS 存储。
5. **命令 / 查询 / 事件**：宿主通过强类型 Command 修改；通过强类型 Query 读取；通过强类型 Event 获得增量；禁止隐式影子状态与轮询。
6. **有界与可观测**：每个队列、每层并发、每次关闭都有上限与 deadline；`health_snapshot()` 只读原子。
7. **唯一接缝**：剪贴板 Lazy Fetch 与定向文件任务共享同一个字节传输引擎；新增业务只能成为该引擎的消费者，不能复制发包/校验/续传逻辑。
8. **可删性**：日志落盘（`cb_log_store`）是独立 crate；未来可整包删除而不改 Core 主线。

### 4.1.3 核心不变式（实现与测试逐条对照）

| # | 不变式 |
|---|---|
| I1 | 每个 Profile 的 `state.db` 只有一个写拥有者；任何其他模块不得打开写连接。|
| I2 | L0←L1←L2←L3 依赖单向；`transfer` 不导入任务/剪贴板领域模块或业务表名；`cb_core` 不依赖 `logs.db`。|
| I3 | 所有 `tokio::spawn` / detached task 归结构化 `TaskTracker`；任何组件退出都取消并等待其子任务（有界）。|
| I4 | Shutdown 走独立 `CancellationToken`，禁止经业务命令队列投递 Shutdown。|
| I5 | `health_snapshot()` 零 SQL、零通道往返、零互斥锁；只读原子与不可变字段。|
| I6 | 回调只经 `CallbackGate` 分发；`shutdown()` 返回后不得再有任何宿主回调（KeyStore、CoreEvent、LogSink）。|
| I7 | 一个条目的创建/删除必须在**同一写事务**内完成：条目、表示、`ref_count`、`pending_gc`、OpLog 与 FTS 同步提交。|
| I8 | `local_source` Blob 不得被 `cache.max_bytes` 的 LRU 驱逐；只有历史保留策略或显式删除才能使其进入 `pending_gc`。|
| I9 | Blob 在 `ref_count == 0` 后只能先置 `pending_gc = 1`；物理 unlink 前必须在写事务内复核 `pending_gc == 1 && ref_count == 0`，并与同哈希的文件操作互斥。|
| I10 | Trusted 之前不交换剪贴板元数据、OpLog、Blob 字节或任务；Revoked 永不自动恢复为 Trusted。|
| I11 | 大载荷（图片、大文本、文件）永不经过 UniFFI 控制面 DTO、JSON 或 Base64；只走 `cb_data_*` 或路径句柄。|
| I12 | 一个 OpLog 条目一经写入即不可改且不清空（仅因离线 `SpaceKey` 收敛时在同一 `BEGIN IMMEDIATE` 事务内用新 `SpaceKey` 原地重加密 `payload_blob`）；当前不执行 OpLog Compaction 或 Snapshot Rebase。|
| I13 | 删除（Tombstone）优先于任何并发/迟到的新增；Tombstone 至少保留 30 天（`TOMBSTONE_RETENTION_MS`）以防止已删除条目被旧 upsert 复活。|
| I14 | `SpaceKey` 只以 XChaCha20-Poly1305 包裹形式落库；`AccountRootKey`、账号口令、恢复密钥不以明文落盘；需要丢弃的密钥必须 `zeroize`。|
| I15 | 领域策略（采集、共享、限额、目标目录、GC、信任）只持久化在 Core 的 `profile_policy` / `trusted_peers`；外壳不保存影子业务开关。|
| I16 | FTS 只在 `search_text` 真实变化（新建/编辑/删除）时更新；查询必须受 `rowid DESC` 有界候选窗口约束。|
| I17 | 任何来自对端或用户的相对路径都必须经 `util::path` 的三个闸门（`validate_rel_name`、`safe_join_rel`、`ensure_within_root`）；禁止直接 `Path::join`。|
| I18 | 物理对象生命周期三分治：`local_source` 受保护、`remote_cache` 可 LRU/按需重拉、`staging/tasks/` 独立且不受 `evict_item_local_cache` / `trigger_gc(GcScope::Cache)` 影响。|
| I19 | 一个传输只有一个收口（finish）；接收端在 `commit_verified` 前必须验证所有组；任何 16 KiB 组篡改即中止。|
| I20 | 事件与日志在过载时不得静默丢弃关键信息：关键事件满则产生 `StreamGap` 要求宿主对账；日志按有界 ring 丢弃并计数告警。|
| I21 | 所有跨设备身份以 Ed25519 公钥（`endpoint_id`）为准，不以 `device_name` 或自报设备标识作安全判定。|

---

## 4.2 Workspace Crate 布局与分层

### 4.2.1 Crate 清单（严格单向 DAG）

```text
repo-root/
├── Cargo.toml                         # workspace: crates/cb_core, crates/cb_core_ffi, crates/cb_log_store
├── crates/
│   ├── cb_core/                       # 纯 Rust Core rlib：L0–L2；零平台 UI 依赖、零 logs.db 依赖、无 cdylib
│   ├── cb_core_ffi/                   # L3：唯一跨端原生交付库（cb_core 与 cb_log_store 双 UniFFI namespace + cb_data_* C 数据面）；cdylib/staticlib
│   └── cb_log_store/                  # 独立日志存储与查询 rlib（导出独立 UniFFI namespace `cb_log_store`）；与 cb_core 零 Cargo 耦合
├── platforms/
│   ├── windows/                       # WinUI3 C# 外壳 + 生成的 UniFFI C# 绑定（不再有 core-ffi crate/headers）
│   ├── macos/                         # SwiftUI/AppKit 外壳 + 生成的 Swift 绑定
│   ├── android/                       # Kotlin/Compose 外壳 + 生成的 Kotlin 绑定
│   └── linux/                         # 预留；直接链接 cb_core rlib
├── tools/
│   └── relay/                         # 自托管 iroh-relay 部署模板、配置样例、运维说明（不参与 Core workspace 编译）
└── docs/                              # 架构与 ADR；不参与编译
```

**Crate 依赖 DAG**（箭头“→”表示“依赖于”）：

```text
cb_core  ──→  cb_core_ffi  ──→  platforms/* 外壳
cb_log_store ──→ cb_core_ffi  （单原生库双 UniFFI namespace 合并分发；cb_log_store 零依赖 cb_core）
```

`tools/relay` 不参与 Cargo workspace。平台目录下不保留 `core-ffi` crate 与 `platforms/*/include/clipbridge_core.h`；外壳只消费 `cb_core_ffi` 生成的绑定与唯一的数据面头文件。

### 4.2.2 各 crate 的职责与禁止项

| Crate | 类型 | 允许依赖 | 职责 | 禁止 |
|---|---|---|---|---|
| `cb_core` | `rlib` | iroh 1.x、noq（经 iroh）、`blake3`、`bao-tree`、`rusqlite`、`opaque-ke`、Argon2id、`serde`/CBOR、`tokio`、`parking_lot`、`zeroize` 等核心库 | 身份/空间密钥、存储、OpLog/同步、转移引擎、任务、剪贴板域、运行时、策略、GC | 任何平台 UI/GUI 依赖；`logs.db` 或日志查询；`uniffi` 导出胶水；`cb_log_store` 依赖；`forbid(unsafe_code)` 之外的数据面 unsafe（数据面只在 FFI 层） |
| `cb_core_ffi` | `cdylib` + `staticlib`（需要时 `rlib` 供测试） | `cb_core`、`cb_log_store`（仅用于合并进单原生库导出 `cb_log_store` namespace）、`uniffi`、`log` 相关轻量类型 | UniFFI 双 namespace 导出胶水（`cb_core` 与 `cb_log_store`）、`CoreClient` 门面、回调静默闸门、`cb_data_*` 注册表与 C 头文件 | 业务逻辑副本；直接打开 `state.db`；把 `cb_log_store` 查询 API 混入 `CoreClient`；重新实现哈希/传输/路径安全 |
| `cb_log_store` | `rlib`（提供独立 `cb_log_store` UniFFI namespace） | `uniffi`、`rusqlite`、`parking_lot`/`crossbeam-queue`、`serde` 等轻量库 | 有界 ring、批量 flush、独立 `logs.db`、合并 Core/宿主日志、独立 `LogStoreClient` 查询/tail/统计 | 依赖 `cb_core`；引用 `CoreEvent`/`CoreError`/`state.db`；在 Core 内落盘；阻塞生产者 |

> **单原生库双 UniFFI Namespace 契约**：`cb_log_store` 与 `cb_core` 保持严格零 Cargo 耦合（互不依赖），但统一编译链接进唯一原生交付库 `crates/cb_core_ffi`（`cb_core_ffi.dll` / `libcb_core_ffi.so` / `libcb_core_ffi.a`），通过**独立的 UniFFI namespace `cb_log_store`**（导出 `LogStoreClient` 与独立日志 DTO）提供跨语言绑定，而 `CoreClient` 位于 `cb_core` namespace。三端每端仅打包分发 1 个原生库并共享唯一 `logs.db` schema；**严禁**将日志查询/统计/删除方法加入 `CoreClient` 或让 `cb_core` 依赖 `cb_log_store`。

### 4.2.3 `cb_core` 内部模块与层级

```text
crates/cb_core/src/
├── lib.rs
├── util/            hash.rs（BLAKE3 唯一出口）、time.rs（时钟 + HLC）、path.rs（路径安全唯一出口）、
│                    rng.rs、id.rs（UUIDv7）、hex.rs、bytes.rs
├── identity/        device.rs、account.rs、space.rs、recovery.rs、wrap.rs、opaque.rs、sas.rs
├── store/           mod.rs、schema.rs、writer.rs、reader.rs、blobs.rs、items.rs、representations.rs、
│                    search.rs、peers.rs、policy.rs、tasks.rs、oplog.rs、watermarks.rs、gc.rs、backup.rs
├── mesh/            endpoint.rs、router.rs、handshake.rs、trust.rs、sync.rs、space.rs、signals.rs、relay.rs
├── transfer/        mod.rs、refs.rs、source.rs、sink.rs、plan.rs、bao.rs、stream.rs、controller.rs、metrics.rs
├── domain/          clipboard.rs、tasks.rs、peers.rs、policy.rs、fetch.rs、maintenance.rs
├── sync/            oplog.rs、watermark.rs、merge.rs、cloud.rs（预留）
├── runtime/         lifecycle.rs、shutdown.rs、budget.rs、write_queue.rs、cpu.rs、events.rs、logging.rs、health.rs、tasks.rs
└── api/             core.rs、commands.rs、queries.rs、events.rs、error.rs（纯 Rust 服务接口，不导出 UniFFI）
```

分层与依赖规则：

```text
L0  Foundation：util / identity / store / mesh（iroh 封装）/ cas 文件布局
        ↑
L1  Unified Transfer Engine：transfer（只依赖 L0；不依赖 domain）
        ↑
L2  Domain & Orchestration：domain::{clipboard,tasks,peers,policy,fetch,maintenance}
                           + sync（OpLog/Watermark/Merge）
                           + runtime（生命周期、写队列、事件、GC 调度、health）
        ↑
L3  FFI / Export：crates/cb_core_ffi（UniFFI 门面 + cb_data_* C 数据面 + 回调闸门）
        ↑
L4  Native Shells：WinUI3 / SwiftUI / Android Kotlin / Linux（不属于本 workspace 的 Core 层）
```

1. **L0 不得导入 L1+**；`L0` 的 `mesh` 可以调用 `identity`/`util`，但不得调用 `store` 的领域表写接口（`store` 是 L0 的兄弟，握手需要持久化时通过命令面交给 L2）。
2. **`transfer` 只暴露 `TransferRef / ByteSource / ByteSink` 与传输执行器**；不得出现 `clipboard_items`、`transfer_tasks`、`domain::*`、`item_id` 以外的业务判断。`transfer` 可读取 `util`、`cas` 布局与 `budget`。
3. **`sync` 只通过 `TransferRef` 之外的控制面流送元数据**；它不直接调用 `iroh` 的拨号/连接 API，而是向 `mesh` 发命令（见 §4.3.6 与 §4.8）。
4. **`domain::tasks` 不直接依赖 `iroh` 传输 API、ALPN 名称或 bao 证明符号**；只通过 `mesh`（控制消息）与 `transfer`（字节搬运）的窄接口工作。
5. **`runtime` 管理执行体与队列；`store` 不拥有线程/运行时。**
6. **`api` 是纯 Rust 服务接口**；UniFFI 类型、callback trait 与 C ABI 只在 `crates/cb_core_ffi` 定义（映射层薄、无业务判断）。

文件与目录硬预算：

- 单个 `.rs` 文件 **≤ 600 行**（无 file-line 豁免；超出必须拆模块）；
- 单目录 ≤ 8 个 `.rs` 条目；目录超限按到期日登记基线，只减不增；
- `store` / `transfer` / `sync` / `runtime` / `domain` 的 `mod.rs` 只做声明与 re-export，不放实现。

### 4.2.4 依赖方向与跨端符号的硬边界

- `cb_core` 依赖 `iroh` → 允许；`cb_core` 依赖 `uniffi` → **禁止**；`cb_core` 依赖 `cb_log_store` → **禁止**。
- `cb_core_ffi` 依赖 `cb_core` / `cb_log_store` / `uniffi` → 必须；依赖 `rusqlite` → **禁止**；依赖 `iroh` → **禁止**；重新实现 `sha256`/`blake3`/`bao` → **禁止**；向 `cb_core` namespace（`CoreClient`）导出日志查询符号 → **禁止**。
- `cb_log_store` 依赖 `cb_core` → **禁止**；使用 `logs.db` 之外的 Core 表 → **禁止**。
- `platforms/{windows,android,macos}/core-ffi` 与三份 `clipbridge_core.h` 不存在；若残留即门禁红。
- 所有 `extern "C"` 符号只能来自 `cb_core_ffi` 单原生库，即 **`{cb_core, cb_log_store}` 双 UniFFI namespace scaffolding 符号 + 唯一 `cb_data.h` 声明的 5 个数据面函数**；数据面符号集必须与头文件声明完全一致，不允许多余导出或缺失。

### 4.2.5 生成物布局

- 控制面绑定生成物（由 CI 生成或比对）放在各平台外壳各自的生成目录；`cb_core_ffi` 不手写任何 C#/Swift/Kotlin 绑定。
- 数据面唯一头文件：`crates/cb_core_ffi/include/cb_data.h`；其内容只能声明 §4.6 的 5 个函数与所需稳定 C 类型，不得包含 JSON 字段或控制面函数。
- CI 必须验证：头文件声明的函数集 == `cb_core_ffi` 导出的 `cb_data_*` 集；UniFFI 生成物与锁定版本生成结果逐字一致。

---

## 4.3 身份、三层密钥与安全握手

### 4.3.1 三层密钥总览

| 层 | 名称 | 算法 / 长度 | 生命周期 | 落盘位置 |
|---|---|---|---|---|
| L3 设备身份 | `DeviceKey`（Ed25519 seed） | 32-byte seed → Ed25519 密钥对；公钥 = `EndpointId` = `DeviceId` | 每**Profile**一份；首次创建后长期稳定；不随参数/密码变化 | OS 原生密钥库：`clipbridge/profile/<profile_id>/device_key`；Core 仅内存持有 |
| L2 账号根 | `AccountRootKey`（ARK） | Argon2id 输出 32 字节 | 每次解锁/创建时由账号口令派生；改密码即换 ARK | **不落盘**；仅内存（`zeroize`） |
| L2 恢复 | `RecoveryKey` | 160-bit 随机数；文本为 32 个 Crockford base32 字符 | 创建 Profile 时生成（生成静态 X25519 密钥对，仅公钥入 `profile_policy`）、用户离线保存 | 私钥/原文不落盘；`account.recovery_pub_key`（32B X25519 公钥）存于 `profile_policy` |
| L1 空间数据 | `SpaceKey` | 随机 32 字节；`space_epoch: u64`；`space_key_id: [u8;16]` | 每 `space_id` 一份；可因离线双初始化收敛而被替换；正常密码轮换**不变** | `spaces.wrapped_by_account`（73B）/ `spaces.wrapped_by_recovery`（105B X25519 Sealed-Box） |

三层关系：

```text
账号口令 ──Argon2id(salt(account_uid))──► AccountRootKey ────► XChaCha20-Poly1305 (73B) ─┐
                                                                                          ├─► SpaceKey（32B）
160-bit RecoveryKey ──X25519 StaticSecret ──(仅公钥落库; 临时 ECDH Sealed-Box 105B)─────┘

SpaceKey ──XChaCha20-Poly1305──► OpLog payload（同步前已是密文）
SpaceKey ──XChaCha20-Poly1305──► 未来云端 blob_dek / 同步传输加密（后续扩展）
```

**安全边界声明（必须写进实现注释）**：本地 `state.db` 中的 `clipboard_items`、`item_representations`、Blob CAS 与任务表是**明文**的，便利本机性能与崩溃恢复；本地静态机密性依赖操作系统磁盘加密与 Profile 目录权限。`SpaceKey`/`AccountRootKey` 保护的是 OpLog 载荷、密钥包裹与未来云端上传；不得宣称它们加密了所有本地数据。

### 4.3.2 每 Profile 的 `DeviceKey` 与 `EndpointId`

1. **命名空间**：OS 密钥库中必须使用 `clipbridge/profile/<profile_id>/device_key`。`KeyStoreProvider` 回调只拿到 `profile_id`，Shell 负责拼接该命名空间；Core 不直接把私钥写入任何普通文件。
2. **格式**：密钥库值为 32-byte Ed25519 seed（原始字节，不 base64、不 PEM）。Core 加载后校验长度；公钥由 Ed25519 从 seed 派生。
3. **创建**：`CoreConfig.auth` 为 `CoreAuthMode::CreateProfile { .. }` 且密钥库无该条目时，Core 用 OS CSPRNG 生成 32 字节 seed，构造 Ed25519 密钥对，调用 `store_device_key(profile_id, seed_bytes)`；存储失败则创建失败、不得继续。
4. **已存在 Profile**：`CoreConfig.auth` 为 `Unlock` 或 `RecoverWithKey` 时，若 `load_device_key(profile_id)` 返回 `None`，必须返回 `CoreError::DeviceKeyMissing`；**禁止静默生成新 DeviceKey**（那会把已有信任关系变成新 EndpointId）。若密钥长度为非法值，返回 `DeviceKeyInvalid`。
5. **身份迁移**：`export_identity_bundle` 导出 seed（在加密容器内）；`import_identity_bundle` 成功替换后必须调用 `store_device_key` 写入导入的 seed，使恢复后的 `EndpointId` 与原机一致。普通 `export_data_backup`/`restore_data_backup` **不**携带 DeviceKey，恢复后沿用目标 Profile 的 DeviceKey（在全新设备上就是新身份）。
6. **Engine 接入**：Core 用 seed 构造 `iroh::SecretKey` 并创建唯一 `Endpoint`；`EndpointId` 由 Ed25519 公钥得出。持久化与协议的 `endpoint_id` 一律用 32 字节公钥的小写 hex（见 §4.0.3），不得用显示串。
7. **生命周期**：`DeviceKey` 在 Core 全生命周期内存在；`shutdown()` 阶段清除内存副本。Profile 删除/重置时由 Shell 调用 `delete_device_key(profile_id)`；Core 不提供“悄悄换 key”的 API。
8. **多 Profile**：同一物理设备可同时存在多个 Profile，各自拥有不同 `DeviceKey`、不同 `EndpointId`、不同 Profile 目录与锁。它们被视为多个虚拟设备；同一 `account_uid` 的两个 Profile 互相连接时仍走完整握手与信任流程，不可按“本机”跳过安全。

### 4.3.3 `AccountRootKey`、口令门槛与恢复密钥

**输入规范化**：

- 账号标识按 §4.0.3 规范化；盐**必须**是 `BLAKE3("cb-ark-salt" || canonical_account_uid_utf8)` 的 32 字节结果。
- 口令只做 Unicode NFKC 规范化后取 UTF-8 字节；不得大小写折叠、不得 trim 掉用户有意输入的空格（首尾空白在创建时由 Shell 明确提示；Core 不静默改写）。最大长度 1024 UTF-8 字节。
- 不得加固定 pepper，不得把 `profile_id`/`device_name` 混入盐，否则同一账号在不同设备上会派生出不同 ARK。

**Argon2id 参数（唯一出处：`identity::account` 常量）**：

```rust
pub const ARK_ARGON2_MEM_KIB: u32 = 64 * 1024; // 64 MiB
pub const ARK_ARGON2_TIME: u32 = 3;
pub const ARK_ARGON2_PARALLELISM: u32 = 1;
pub const ARK_LEN: usize = 32;
```

- 必须使用 Argon2id（不是 Argon2i/2d），版本 `0x13`，输出 32 字节。
- 该 KDF 是一次真正的重 CPU/内存操作；必须在 CPU 槽位（§4.4.6）与阻塞池中执行，禁止在异步 worker 上直接跑。
- `AccountRootKey` 本身**不持久化**；每次 `CoreClient::new` 从口令重新派生。RAM 中保存于 `zeroize` 保护的类型，Drop/shutdown 时清零。

**口令门槛（创建 Profile 与 `rotate_account_password` 强制）**：

- 规范文本的 Unicode 标量值数量 **≥ 12**，且 UTF-8 字节数 ≤ 256。
- 拒绝：NUL/控制字符；与 `canonical_account_uid` 相同或互相包含（长度 ≥ 4 时）；连续 6 个以上相同字符；连续 6 个以上 ASCII 字母/数字的升序或降序序列。
- 粗估熵：按出现的字符类估算字符池（小写 26、大写 26、数字 10、ASCII 符号 32、其他 Unicode 100，字符类取并集求和），`bits = char_count * log2(pool)`；**必须 ≥ 60 bit**。
- Shell 的创建/修改 UI 可叠加更强的字典/弱密码检查（ADR-003）；Core 的检查是下限，不得被绕过。解锁已有 Profile 时**不**套用门槛，避免旧数据/恢复密钥场景被锁死；但 `rotate_account_password` 的**新**口令必须过门槛。
- 失败返回 `CoreError::WeakPassword { reason }`；不得在校验失败前把口令写日志或事件。

**恢复密钥**：

- 生成：由 Shell 或受信启动器用 OS CSPRNG 生成 **20 字节（160 bit）**；文本使用 Crockford base32（字母表 `0123456789ABCDEFGHJKMNPQRSTVWXYZ`，无 I/L/O/U），32 个字符，按 4 个一组显示为 `XXXX-XXXX-...`。Core 同时接受小写、去分隔符、I/L→1、O→0 的规范化输入；不符合长度/字母表则 `RecoveryKeyInvalid`。
- 派生（非对称 X25519 公私钥）：创建 Profile 时，Core 由 20 字节 `RecoveryKey` 派生静态 X25519 密钥对：
  ```text
  recovery_sk      = x25519_dalek::StaticSecret::from(
      blake3::derive_key("cb-recovery-x25519-sk", &recovery_key_bytes)
  )
  recovery_pub_key = x25519_dalek::PublicKey::from(&recovery_sk)   // 32 字节公钥
  ```
  `recovery_pub_key` 写入 `profile_policy` 的内部保留键 `account.recovery_pub_key`（32B 小写 hex），`RecoveryKey` 与 `recovery_sk` 均**绝不落盘**。由此设备在后续收敛新 `SpaceKey` 时无需再次向用户索要 `RecoveryKey` 即可重新生成本机 `wrapped_by_recovery`。
- 创建 Profile：`CoreAuthMode::CreateProfile { .. }` **必须**提供 `recovery_key`；不得创建一个没有恢复路径的 Profile。缺失/空串返回 `RecoveryKeyRequired`，格式错误返回 `RecoveryKeyInvalid`。
- 显式恢复（废除错密静默回退）：忘记旧口令时，宿主必须显式传入 `CoreAuthMode::RecoverWithKey { recovery_key, new_account_password }`；正常 `CoreAuthMode::Unlock` 输入错口令时直接返回 `InvalidCredentials`，**绝不静默尝试恢复或重置**。在 `RecoverWithKey` 路径中，Core 派生 `recovery_sk` 解开所有 `spaces.wrapped_by_recovery` 得到 `SpaceKey`，校验 `new_account_password` 满足创建期门槛后重派生 ARK，重包 73B `wrapped_by_account` 并递增 `account.key_epoch`（`wrapped_by_recovery` 保持不变）。
- `rotate_account_password` 的新口令过门槛；**旧口令必须重新输入并由 Core 校验**（不得仅凭“当前会话已解锁”跳过）；改密码只重包 32 字节 `SpaceKey` 的 `wrapped_by_account` 并递增 `account.key_epoch`，**绝不重加密** OpLog、Blob 或历史条目。旧口令遗忘的恢复式改密走 `CoreAuthMode::RecoverWithKey`（新口令同样过门槛）。

### 4.3.4 `SpaceKey` 的随机生成、双包裹与空间收敛

**生成与标识（默认空间）**：

- 每个 `space_id` 一把由 OS CSPRNG 生成的 32 字节随机 `SpaceKey`；**不得**由 ARK 直接派生默认空间密钥（离线双初始化必须真正随机，才能按统一规则收敛）。
- `space_key_id = BLAKE3("cb-space-key-id" || space_key)[0..16]`，16 字节；`space_epoch` 新建时为 `0`；`created_ms = now_ms()`。
- 每个 Profile 至少创建 `space_id = "default"`、`name = "Default"`；未来多 Space 的额外行结构相同。

**包裹格式**（`wrapped_by_account` / `wrapped_by_recovery`，两者都必须非空）：

```text
// 1) 账号侧对称包裹（73 字节；随 SpaceKeyOffer 传输）
wrapped_by_account  = 0x01 || nonce[24] || ciphertext[32] || tag[16]
account_wrap_key    = blake3::derive_key("cb-wrap-account", &account_root_key)

// 2) 恢复侧 X25519 Sealed-Box 包裹（105 字节；仅本机存储，绝不上网）
ephem_sk            = x25519_dalek::EphemeralSecret::random_from_rng(csprng)
ephem_pk            = x25519_dalek::PublicKey::from(&ephem_sk)
shared              = ephem_sk.diffie_hellman(&recovery_pub_key)
require!(shared.was_contributory())      // 严禁接受小阶点/全零共享秘密
recovery_wrap_key   = blake3::derive_key("cb-wrap-recovery",
                        &[shared.as_bytes(), ephem_pk.as_bytes(), recovery_pub_key.as_bytes()].concat())
wrapped_by_recovery = 0x01 || ephem_pk[32] || nonce[24] || ciphertext[32] || tag[16]
```

AAD 采用长度前缀的规范字节串（禁止 JSON；所有整数大端；**严禁将 `account_key_epoch` 放入 AAD**）：

```text
wrap_aad(kind) = "cb-space-wrap"
              || u8(kind)                        // 1 = account, 2 = recovery
              || u16be(len(space_id)) || space_id_utf8
              || u64be(space_epoch) || u64be(created_ms) || space_key_id[16]
```

- `account_key_epoch` 存在 `profile_policy` 的内部保留键 `account.key_epoch`（u64，默认 `0`；不对宿主暴露为普通策略），**不参与任何 SpaceKey 包裹的 AAD**（防止新旧设备改密时阻塞跨设备 `SpaceKeyOffer` 解包）。
- 解包前必须验证版本字节 `0x01` 与定长（account 73B / recovery 105B；恢复侧解包亦必须检查 `shared.was_contributory()`），核对 AAD 与 `spaces` 行一致；解开后重新计算 `space_key_id`，与行中值不等即 `CorruptData`，不得接受。

**密码轮换（`rotate_account_password`）的精确事务**：

1. 校验 `old_password`：用存储的 `account.uid` 盐重新派生 `ARK_old`，解开所有 `spaces.wrapped_by_account`；任一失败返回 `InvalidCredentials` 且不得进入重包。随后验证 `new_password` 门槛，读取 `account.key_epoch = e`；用 `ARK_old` 得到每把 `SpaceKey` 的明文。本方法不使用恢复密钥路径（恢复式改密走 `CoreAuthMode::RecoverWithKey`）。
2. 令 `e' = e + 1`；对 `spaces` 中每一行，用 `AccountRootKey(new_password)` 与 `wrap_aad(1)` 重包 `SpaceKey`（73 字节），更新 `wrapped_by_account`、`updated_ms`。`wrapped_by_recovery` **不动**。
3. 在**同一事务**内更新 `profile_policy` 的 `account.key_epoch = e'`（以及 `account.ark_version` 若版本常量变化）。
4. 提交后切换内存中的 `AccountSecret`/`AccountRootKey`，`zeroize` 旧值，并通知运行时更新 OPAQUE 凭据；发射 `CoreEvent::AccountKeyRotated { account_key_epoch: e' }`。
5. 不触碰：OpLog 密文、`blobs`、`clipboard_items`、任务表、`trusted_peers`、`wrapped_by_recovery`。失败的任一步使整个事务回滚，旧 ARK/旧 epoch 仍可用。
6. 副作用告知（必须写入事件/日志，不能假装已同步）：本操作只改变本设备解锁凭据与 OPAQUE 输入；其他设备仍使用其本地口令。OPAQUE 握手要求双方用同一账号口径，故用户需在各设备更新账号口令；在更新前，新旧口令设备之间可能认证失败（对已知 `Trusted` 对端将在 `Hello`/`HelloAck` 对比 `account_key_epoch` 并返回 `Close(ACCOUNT_PASSWORD_ROTATED)` 触发 `CoreEvent::AccountPasswordRotated` 引导本机更新口令），但已建立且仍在线的会话不被本操作强制断开。恢复密钥不随密码轮换而变化。

**解锁/恢复优先级**（`CoreClient::new`）：

1. 校验 `CoreConfig.account_uid` 规范形式与已存储的 `account.uid` 相等，否则 `InvalidCredentials`。
2. 当 `CoreConfig.auth = CoreAuthMode::Unlock { account_password }` 时：只用 `account_password` 派生 ARK 并解开所有 `wrapped_by_account`；失败直接返回 `InvalidCredentials`（绝不自动尝试恢复）。
3. 当 `CoreConfig.auth = CoreAuthMode::RecoverWithKey { recovery_key, new_account_password }` 时：先验证 `new_account_password` 满足 §4.3.3 的创建期门槛（否则 `WeakPassword` 且不改盘），再用 `recovery_key` 派生 `recovery_sk` 解开所有 `spaces.wrapped_by_recovery`（失败返回 `RecoveryKeyInvalid`）；全部成功后，派生新 ARK、重包 73B `wrapped_by_account` 并递增 `account.key_epoch`（`wrapped_by_recovery` 保持不变）。
4. 任何路径失败均不得回退到明文或旧格式。

**离线双初始化收敛（双方从未共享过 SpaceKey）**：

比较规则（按顺序，唯一）：

1. `spaces.space_epoch` **大者胜**；
2. 相等则 `spaces.created_ms` **早者胜**；
3. 仍相等则 `space_key_id` 字典序**小者胜**；
4. 三者全等视为同一把钥匙，无冲突。

- 该比较只在双方 Trusted 且交换空间摘要之后进行；摘要含 `(space_id, space_epoch, space_key_id, created_ms)`，不含密钥本身。
- 在本地 `Trusted` 且协商出 `BIT1` 后，双方各自发送 `SpaceKeyOffer`（[ClipBridge项目文档.md](ClipBridge项目文档.md) §3.4.4；**只携带 73 字节 `wrapped_by_account`，绝不传输 `wrapped_by_recovery`**）。禁止在 `PendingTrust` 阶段发送。
- 败方收到严格更优的 `SpaceKeyOffer` 后，用本机 `ARK` 解开 `wrapped_by_account` 并校验 `space_key_id`，然后在**单个 `BEGIN IMMEDIATE` 事务内**完成：
  1. 用本机旧 `SpaceKey` 逐行解密本机尚未以胜方密钥封装的所有 `oplog.payload_blob`，并用胜方 `SpaceKey`（新 CSPRNG nonce、`space_key_id` 与原有 `(origin_device_id, origin_seq, hlc)`）原地重加密写回 `oplog.payload_blob`；**不清空 `oplog`、不清空 `sync_watermarks`、不修改 `origin_seq`/HLC/条目投影，完整保留本机全部历史条目、已同步第三方 origin 操作、pin 与 tombstone，零数据丢失**；
  2. 用本机 `ARK` 与本机 `profile_policy` 中的 `account.recovery_pub_key` 重新封装 73 字节 `wrapped_by_account` 与 105 字节 X25519 Sealed-Box `wrapped_by_recovery`，连同胜方 `(space_epoch, created_ms, space_key_id)` 原子写入 `spaces`；
  3. 事务提交后 `zeroize` 旧 `SpaceKey`、更新内存活跃密钥，并回发带 `key_check` 的 `SpaceKeyAck(accepted=true)`。
- 若胜方与败方之前各自存在未同步的本地条目，收敛完成后双方直接按统一的权威 `space_key_id` 与 Per-Origin `OpLogVector`/`OpLogBatch` 自动补齐；由于原地重加密保留了全部原始 `(origin_device_id, origin_seq)` 与 HLC，第三方 origin 历史亦不会因收敛被丢弃或乱序。
- 收敛是单调的：`space_epoch` 只能按规则增大；不得在正常同步中任意“回滚”到更小 epoch。若未来显式做 Space 重置，必须作为新的协议能力，并保留旧空间备份。

### 4.3.5 握手、信道绑定与信任状态机

**网络底座与角色**：

- 每个 Core 一个 `iroh::Endpoint`，由 `DeviceKey` 驱动；使用 RFC 7250 Raw Public Key 的双向 TLS 1.3。握手完成即得到不可伪造的 `(local_endpoint_id, remote_endpoint_id)`。
- 控制面 ALPN `cb/ctrl/1`，数据面 ALPN `cb/blob/1`；二者由 per-ALPN `Router` 分发。未握手完成前，数据面 ALPN 拒绝业务读取。所有协议字段、帧编码、ALPN 细节以 [ClipBridge项目文档.md](ClipBridge项目文档.md) §2–§3 为准。
- **真随机角色**：比较双方 raw EndpointId 的 32 字节字典序；**字典序大者**充当 OPAQUE Server，小者充当 Client。拨号方向与角色无关；双方独立计算，不得由 Hello 的“我是服务端”字段决定。
- TLS 导出：在 TLS 1.3 握手完成后调用
  ```rust
  let mut tls_ekm_32 = [0u8; 32];
  connection.export_keying_material(&mut tls_ekm_32, b"cb-ekm", &[])?;
  ```
  标签固定 `b"cb-ekm"`，上下文为空；若 API 返回不同长度/错误，必须断开，不得退化为无绑定。
- 预认证硬上限：`Hello` 单帧 ≤ 64 KiB；整个预认证握手（Hello + OPAQUE + KeyConfirmation）硬超时 **10 s**；对端字符串按 UTF-8 字节白名单截断/限长且不落持久化日志。超时或解析失败立即断连。
- 版本区间与能力位：`Hello` 携带 `min_protocol_version`、`max_protocol_version`、`Capabilities`、`device_name`、`nonce`（文档 §2–§3）；**仅当对端在本机 `trusted_peers` 表中已为 `Trusted` 时**，`Hello`/`HelloAck` 可选携带本机 `account_key_epoch: u64`（对 `Unknown`/`PendingTrust`/`Revoked` 严禁携带）。取区间交集；无交集返回 `VersionIncompatible` 并断连。`Capabilities` 见项目文档 §3.3.4（当前置位 `BIT0..=BIT3`，**不置位 `BIT4`**）；任务消息只在共同协商出 `BIT2` 后发送/处理；缺少 `BIT3` 时退化为单流/完整请求，不拒绝任务。未知的非关键扩展字段按项目文档忽略。
- OPAQUE（精确锁定 `opaque-ke = "=4.0.1"`、`rand_chacha = "=0.3.1"`、`postcard`）：使用 `Ristretto255 + TripleDh<Ristretto255, Sha512>` 与自定义 `Argon2idKsf`（固定 16 字节盐 `b"cb-opaque-argon2"`，`m=19456 KiB, t=2, p=1`）。**严禁**直接用 raw `ARK` 或使用 `opaque-ke` 默认全零盐：从 `ARK` 域分离派生 `opaque_password = BLAKE3::derive_key("cb-opaque-password", &ARK)` 与 `opaque_drbg_seed = BLAKE3::derive_key("cb-opaque-reg-drbg", &ARK)`，以 `ChaCha20Rng::from_seed(opaque_drbg_seed)` 在内存中完成 5 步 RFC 9807 确定性注册（`cred = b"cb-opaque-cred"`、`Identifiers::default()`、`context = Some(b"cb-opaque-ctx")`）。**禁用 `export_key`**（`ServerLoginFinishResult` 只有 64 字节 `session_key`），统一从 `session_key` 派生：
  ```text
  opaque_session_key = blake3::derive_key("cb-session", session_key.as_bytes())
  bind_key           = blake3::derive_key("cb-bind-key", &opaque_session_key)
  blob_auth_key      = blake3::derive_key("cb-blob-auth", &opaque_session_key)
  ```
  若对端在本机已为 `Trusted`、交换了 `account_key_epoch` 且不相等并导致 OPAQUE 失败，返回 `Close(ACCOUNT_PASSWORD_ROTATED)` 并触发 `CoreEvent::AccountPasswordRotated`；其余 OPAQUE 失败以 `Close(OPAQUE_FAILED)` 断开并计数，不改变信任状态。

**双向 KeyConfirmation（必须按此计算，不得省略）**：

```rust
let role_tag: u8 = if is_opaque_client { 0x01 } else { 0x02 };
let (low_id, high_id, low_nonce, high_nonce) = {
    // 按 raw endpoint_id 的 32 字节字典序，较小者为 low
    // nonce 为各自 Hello 中携带的 nonce；必须与对应 EndpointId 绑定，防止交换
    (low_id, high_id, low_nonce, high_nonce)
};
let base_transcript = [
    low_id.as_bytes(),
    high_id.as_bytes(),
    &tls_ekm_32,
    &low_nonce,
    &high_nonce,
].concat();
let transcript = [b"cb-bind".as_slice(), &[role_tag], &base_transcript].concat();
let confirmation = blake3::keyed_hash(&bind_key, &transcript); // 32 bytes
```

- 双方**各自发送** 32 字节 `confirmation` 并验证对端值（常量时间）。验证失败立即断连，**不得**创建/提升信任状态。
- 该 MAC 同时绑定：OPAQUE 会话密钥、双方不可伪造的 EndpointId、TLS 导出材料与双方 nonce。任何重放、换绑、反射或跨连接复用都会导致验证失败。
- `role_tag`（`0x01` Client / `0x02` Server）与 `blob_auth_key` 的最终 wire 编码以 [ClipBridge项目文档.md](ClipBridge项目文档.md) §3.3.5–§3.3.6 与 §3.5.1 为准；若两处出现不一致，必须先修文档再实现。

**6 位短码 SAS**：

- 双方从同一握手材料派生短码：
  ```text
  sas_bytes = blake3::keyed_hash(&bind_key, ["cb-sas".as_bytes(), &base_transcript].concat())[0..8]
  sas = (u64::from_be_bytes(sas_bytes) % 1_000_000) 格式化为 6 位十进制（前导零保留）
  ```
- SAS 只在 `PendingTrust` 会话上前台展示，不落盘、不写日志、不进事件持久字段；同一连接只计算一次，重连必须得到新 SAS。
- 用户对比两端 6 位数字，通过 `approve_peer(endpoint_id, sas)` 提交；`approve_peer` 必须校验该 SAS 与当前内存中的 pending 会话匹配。SAS 不匹配返回 `SasMismatch`；不得把 SAS 当作可重放的独立凭证。
- 自动信任策略（`trust.policy = AutoTrustSameAccount`）下无需人工确认，但仅对 OPAQUE 认证出的账号标识与本 Profile `account_uid` 相等的对端生效；是否同账号由项目文档 §2–§3 的账号绑定字段决定，Core 只接受经认证的比较结果。

**信任状态机（权威状态，持久化在 `trusted_peers`）**：

```text
Unknown（无行）
   │ KeyConfirmation 通过且现有行不是 Revoked
   ├── manual ─────────────► PendingTrust ── approve_peer(SAS) ──► Trusted
   │                              │                                  │
   │                              └──── revoke_peer / 拒绝 ──► Revoked ◄── revoke_peer
   │ auto（同账号、非 Revoked）────────────────────────────────► Trusted
   │
   └── 现有行为 Revoked + 未处于用户显式重新配对：拒绝，保持 Revoked
```

- `Unknown` 只表示“本地没有该 EndpointId 的行”；不得用设备名匹配。
- `PendingTrust`：允许发/收握手、空间摘要与（仅在 Trusted 后）空间授权；**禁止**剪贴板元数据、OpLog、Blob 请求或任务。`PendingTrust` 的会话保留到审批或超时，超时断开；重新连接会生成新 SAS。
- `Trusted`：允许按 `share_to`/`accept_from` 进行对应方向的剪贴板 OpLog、Blob 与任务；信任由公钥而非设备名确定。
- `Revoked`：不是“删除记录”。本地保留该 EndpointId 的拒绝事实；不自动拨号、不自动信任、不转发任何数据；若已连接立即关闭。撤销必须使该对端的在线状态变为离线并丢弃其未完成的传输（任务回 `Queued`）。
- **重新配对（对 Revoked 的唯一恢复路径）**：只有用户显式导入新的 `cb-pair://` 票据（或由外壳显式发起重新配对，若外壳文档提供）后，Core 才为该 EndpointId 开启一次受限的 OPAQUE + KeyConfirmation 握手；成功后进入内存中的待审批态并发出 `PendingPeerApproval`，但持久化状态仍为 `Revoked`，直到带正确 SAS 的 `approve_peer` 才写入 `Trusted`。Revoked 永不自动恢复为 Trusted。
- 拒绝 `PendingTrust` 与 `revoke_peer` 都写入 `Revoked`；`revoked_ms` 更新。状态迁移必须走 `domain::peers` 唯一实现，不得在 UI 或 FFI 层直接写表。
- 审批超时/连接断开后，pending 会话与 SAS 从内存清除；已持久化的 `PendingTrust` 行可保留，但无会话时 `approve_peer` 返回 `PeerNotPending`，必须重连。`approve_peer` 只改变信任状态，不信任端未重连时不得排队数据。
- 每次状态迁移必须发射 `CoreEvent::PeerUpdated`（Trusted/Pending 含当前 SAS；Revoked 不含 SAS），并对普通日志输出 `endpoint_id` 与原因，不输出密钥/口令/完整 SAS 之外的敏感材料。

**持久化与恢复**：

- `trusted_peers` 每行包含 `endpoint_id`（PK）、`device_name`（对端自报、仅展示，不可作信任键）、`trust_state`、`share_to`、`accept_from`、`last_addrs_json`、`created_ms`、`updated_ms`、`last_seen_ms`、`revoked_ms`。
- 重启后只读回 Trusted/Revoked/Pending；Trusted 的地址簿用于重连；不因“曾连接过”自动加入新 EndpointId。
- `accept_from` 是接收方向的硬闸门（任务同样受它约束）；`share_to` 是发送方向硬闸门。两者默认按当前 `profile_policy` 的 `peers.default_share_to`/`peers.default_accept_from`（默认均为 `true`）在首次进入 Trusted 时写入，之后只由 `set_peer_policy` 修改。

### 4.3.6 设备地址、配对票据与网络配置

**PairTicket（跨网首次配对）**：

```text
cb-pair://<base64url-no-padding(canonical-cbor(PairTicket))>
```

CBOR 结构（RFC 8949 确定性编码；CLI/跨语言由 Core 独占解析，Shell 不解析）：

```cddl
PairTicket = {
  1: uint .eq 1,                    ; v = 1
  2: bstr .size 32,                 ; endpoint_id (出票方 Ed25519 公钥)
  3: [* tstr],                      ; direct_addrs (0..=8 条规范 ip:port / [ipv6]:port)
  4: [* tstr],                      ; relay_urls (0..=4 条 RelayUrl)
  5: uint,                          ; issued_at_ms
  6: uint,                          ; expires_at_ms
  7: bstr .size 32,                 ; nonce (CSPRNG 防重放标识)
  8: bstr .size 64,                 ; sig: Ed25519 签名 over "cb-pair-ticket" || cbor(1..=7)
}
```

- 字段编码、离线验签与两阶段防重放严格以 [ClipBridge项目文档.md](ClipBridge项目文档.md) §3.2.4 为准（`direct_addrs` 0..=8、`relay_urls` 0..=4、CBOR ≤1024 B、URI ≤2048 字符、`nonce` 32B、Ed25519 `sig` 64B、TTL 默认 600 s 范围 `[60, 3600]` s、时钟偏差 ±120 s；防重放状态 `Unused → Reserved → Consumed`，纯网络瞬断回滚 `Unused`）。
- **票据不授予信任**：导入先做离线验签，成功后仅建立“待连接线索”；仍必须完成 RFC 7250 TLS、OPAQUE、KeyConfirmation、待审批/自动信任策略。`PendingTrust` 状态仍不得交换数据。
- `export_pair_ticket`：只在本机 Endpoint 已启动且至少存在可用直连地址或可用 Relay 时成功；否则 `NetworkUnavailable`。票据中不含账号口令、SpaceKey、DeviceKey 或 `account_uid`。
- `import_pair_ticket`：在内存中保存票据（按 `endpoint_id + nonce` 去重，到期清除），启动带退避的拨号；若该 EndpointId 已是 Trusted，返回 `AlreadyTrusted`；若已有 PendingTrust，返回 `AlreadyPending`。对 Revoked 端点，导入票据开启一次受限重新配对（见 §4.3.5）。
- **首次建连后写地址簿**：第一次对某 EndpointId 通过 KeyConfirmation、进入待审批/信任时，把本次实际使用的可用直连地址、Relay 与观测时间写入 `trusted_peers.last_addrs_json`；以后仅在地址集合变化或上次写入超过 30 s 时刷新。只写经过 TLS 端点认证后确认的地址，不写票据里的未经证实地址；不把票据地址当永久真相。格式（UTF-8 JSON）：
  ```json
  {"relay_url":"https://relay.example","direct_addrs":["192.168.1.20:4433","[fe80::1]:4433"],"observed_ms":1760000000000}
  ```
- 字段由 `PeerAddrs` 类型解析，最多 16 个地址；解析失败按无地址处理，不可导致启动失败。

**网络策略（归属 `ProfilePolicy`，见 §4.10.1）**：

```rust
#[derive(uniffi::Enum, Clone, Debug, PartialEq, Eq)]
pub enum RelayConfig {
    Disabled,                    // 仅局域网/直连，不配置 Relay
    Custom { urls: Vec<String> },// 自托管 iroh-relay 列表，按顺序尝试
    Default,                     // 使用 iroh 默认发现/Relay 配置（仅开发/可选发行）
}
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct NetworkPolicy {
    pub mdns_enabled: bool,      // 局域网发现；默认 true
    pub relay: RelayConfig,
}
```

- `NetworkPolicy` 持久化于 `profile_policy`（`network.mdns_enabled`、`network.relay_mode`、`network.relay_custom_urls`），通过 `get_policy` / `update_policy` 热读取与修改并触发 `PolicyUpdated`（无需销毁重建 `CoreClient`；需要更新底层 Endpoint / Relay 挂载时由 Core 平滑重配置）。Relay 只转发端到端加密的 QUIC 包，不持密钥、不落业务数据；Relay URL 失效不等于身份/信任失效。
- `RelayConfig::Custom { urls }`：1–8 个 URL，逐个校验 scheme/host/长度；不得含 userinfo；启动失败时进入 `Degraded(network)`，不阻止本地剪贴板/历史功能。
- mDNS 是可选加速项；关闭后仍可通过地址簿与 Relay 重连 Trusted 对端。默认开启。
- 所有对端地址只作为连接提示；握手通过 RFC 7250 证明 EndpointId。`trusted_peers.last_addrs_json` 与 PairTicket 都不得作为信任根。

### 4.3.7 安全不变量与威胁模型速查

| 威胁 | 防线 |
|---|---|
| 无口令外部 MITM / 换 Endpoint | RFC 7250 Ed25519 mTLS + TLS EKM 绑定 + OPAQUE + KeyConfirmation；任一步失败即断 |
| 口令离线猜测 | **诚实声明**：无中心服务器架构下监听合法握手后仍受离线字典威胁；防护依赖 ≥60-bit / 160-bit 强口令（ADR-003）+ 64 MiB + 19 MiB Argon2id 拉伸 + 预认证入站限流 |
| 未授权设备接入 | `Unknown → PendingTrust → Trusted`；Trusted 前不传数据；`Revoked` 不自动恢复 |
| 口令泄露后陌生设备静默接入 | 默认 `ManualApprove` + 6 位 SAS；自动信任仅限同账号且可撤销 |
| 私钥/口令落盘 | DeviceKey 仅 OS 密钥库；ARK/口令/恢复密钥不落盘；日志/事件不输出秘密 |
| 空间密钥泄露/换机 | SpaceKey 只以两种包裹存储；授权只在 Trusted 后经受保护会话发送 |
| 同步中间人 / 云侧明文 | LAN Blob 明文由 TLS 1.3 保护；OpLog 出站即密文；云端未来使用每 Blob 随机 `blob_dek` 加密（§4.8） |
| 注入/路径穿越 | 对端输入只作数据；所有落点经 `util::path` 三闸门；offer 只有 `rel_name/size/blake3_hex` |
| 恶意大文件/哈希预言机 | 尺寸/帧上限、CPU 槽位、信任门；不做跨设备按哈希探测 |
| 回调 UAF | `CallbackGate` 读写闸门；shutdown 返回前物理静默 |
| 配对票据被篡改 | 票据只是连接提示；端点真实身份仍由 TLS/OPAQUE 证明；限长/到期/非重放 |

---

## 4.4 运行时与执行模型

### 4.4.1 生命周期与拥有关系

```text
                   ┌── 本地启动失败 ──► Failed（返回 Err，对象不交付）
New ── new() ──► Starting ──► Running ⇄ Degraded
                                │
                                ├── shutdown() / restore / identity import ──► ShuttingDown ──► Stopped
                                └── 无法恢复的致命错误 ──► Failed（尽力封闭回调与锁）
```

- `CorePhase`（用于 `health_snapshot` 与 `CoreEvent::PhaseChanged`）：`Starting`、`Running`、`Degraded`、`ShuttingDown`、`Stopped`。`New` 不是可观察阶段：`CoreClient::new` 从 `Starting` 开始，成功返回前至少达到 `Running` 或 `Degraded`。
- `Degraded` 不是“部分工作”：本地剪贴板/历史/策略仍可用；网络、Relay、磁盘一致性检查等失败的子系统由 `degraded_reasons` 聚合。网络不可用不得让 Core 拒绝本地读取。
- `new()` 是同步构造（在 UI 线程外调用）；内部以 CPU/数据库预算受控完成本地启动，并在有界预算内启动网络。网络启动慢时返回 `Running/Degraded`，由事件与 `health_snapshot` 报告，不无限等待。
- 对象所有权：

| 拥有者 | 拥有 | 说明 |
|---|---|---|
| `CoreClient`（FFI 门面） | 对 `cb_core::Core` 的引用、回调对象、数据面注册句柄 | 线程安全；允许多线程并发调用；禁止宿主加全局粗锁 |
| `store` 写执行体 | 唯一 `state.db` 写连接（专用命名线程） | 全部持久写经命令队列；该线程可阻塞 |
| `store` 只读池 | `READ_POOL_SIZE` 个只读连接（`query_only=ON`） | 查询经池；不得写入；连接不跨请求长期持有 |
| tokio 网络运行时 | iroh `Endpoint`、Router、mDNS、会话、同步、任务调度、维护定时器 | async worker 禁止阻塞；`NET_WORKERS` 见预算 |
| 阻塞 IO 池 | 文件读/写/rename/fsync、大块 Outboard、数据库备份复制 | 受 blocking permit 与 deadline 约束 |
| CPU 槽位 | Argon2id（ARK/OPAQUE KSF）与大块 BLAKE3 + Outboard | 受权值信号量约束；禁止在 async worker 直接运行 |
| 事件泵线程 | 关键事件队列、合并进度、`CoreEventSink` 调用 | 唯一宿主事件回调线程；受 `CallbackGate` 读锁保护 |
| 日志泵线程 | Core 结构化日志有界 ring、`LogSinkCallback` 批量调用 | 与事件泵分离；不阻塞业务线程 |
| 维护调度器 | 定时 GC/压缩/对账、`trigger_gc` 的执行编排 | 自己是受 `TaskTracker` 监管的任务；文件/DB 操作仍走上述执行体 |
| `CallbackGate` | active、回调对象引用与 in-flight 计数（§4.6） | shutdown 的最后一次性关闭点 |

- 禁止：`Arc<Mutex<Store>>`、跨执行体共享 SQLite 连接、在事件泵里做 SQL、在回调实现里调用 Core。所有跨执行体通信只传消息（`oneshot` 回复）或使用不可变领域值。

### 4.4.2 Profile 排他锁与本地启动

**`.profile.lock`（每个 Profile 唯一）**：

- 路径：`<data_root>/profiles/<profile_id>/.profile.lock`。Core 必须在**打开任何 `state.db` 或创建 blob 目录**之前获得它。
- 锁必须是 OS 级排他锁：Windows 使用 `LockFileEx`（`LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY`，共享读允许）；Unix 使用 `flock(LOCK_EX | LOCK_NB)`。锁句柄在整个 Core 生命周期内保持打开，直至 Shutdown 阶段 6 完成。
- 锁内容仅为诊断信息（`{"pid":1234,"instance_id":7,"started_ms":...,"core_version":"1.0.0"}`）；被占用不是靠读文件判断，而是靠 OS 加锁失败。锁文件内容不参与身份/策略。
- 获取失败 → `CoreError::ProfileLocked { profile_id }`；不得等待、不得复用其他实例的 DB。进程崩溃时 OS 自动释放锁；启动时无需手工清锁文件。
- `restore_data_backup` 与 `import_identity_bundle` 同样受该锁保护。
- `cb_log_store` 的 `logs.db` 与 Profile 锁无关，不共享锁，不得被当成 Profile 数据。

**本地启动步骤（按序；失败必须逆序回滚）**：

1. 校验 `CoreConfig`：`instance_id` 在进程内未被注册、`profile_id` 合法、`data_root` 可解析且指向实际目录、`account_uid` 已规范化；`auth`（`CoreAuthMode::CreateProfile` / `Unlock` / `RecoverWithKey`）与目录状态按本节第 2 步的规则一致。
2. 若 `auth` 为 `CoreAuthMode::CreateProfile`：在 `<data_root>/profiles/<profile_id>/` 创建目录（父目录必须存在且可写）。若目录已有 `state.db` **且**已有 `.profile-ready`，返回 `ProfileAlreadyExists`；若只有未完成初始化留下的目录（无 `.profile-ready`），则视为未完成的新建，在持锁且确认没有可用的完整数据/外部索引引用后清理并重建；失败/回滚时删除本次新建的目录。新 Profile 只有在全部初始化、fsync 与 `.profile-ready` 写入后才算完整；`profiles.json` 只在 ready 之后登记。`.profile-ready` 内容为 `{"format":1,"profile_id":"…","created_ms":…}`（不含密钥）；它和 `profiles.json` 共同表达“已激活”，但 `profiles.json` 缺失时可由 ready 目录修复。
3. 获取正式目录的 `.profile.lock`；失败则退出。新建流程在持锁期间初始化并写 ready；失败时释放锁并删除本次目录。
4. 打开/创建 `state.db`（`PRAGMA user_version = 1`）；校验 `PRAGMA user_version` 与 schema 指纹；设置 §4.7.2 的 pragmas。若为未知/旧版本，按显式 schema 迁移策略处理，未知更高版本拒绝启动。
5. 加载/生成 `DeviceKey`（§4.3.2）；从 KeyStore 加载失败且现有 Profile → `DeviceKeyMissing`；新建 Profile 的 seed 在后续回滚时由 Core 调 `delete_device_key` 清理。
6. 读取 `profile_policy` 的 `account.uid`、`account.key_epoch`、`account.ark_version`、`account.recovery_pub_key`；校验账号一致；派生 ARK；解开空间密钥（`Unlock` 仅走口令解包，`RecoverWithKey` 走 `RecoveryKey` 解包并重包）；把 `SpaceKey` 装入受 `zeroize` 保护的运行时密钥袋。若 `spaces` 无 `default` 行且非 `CreateProfile` → `CorruptData`；新建 Profile 在此创建初始 `default` 空间与初始策略。
7. 新建 Profile 在此步末尾写入 `.profile-ready` 并 fsync，再更新 Core 拥有的 `profiles.json`；已有 Profile 在此步只更新 `active_profile_id`。若激活失败：删除本次新建目录、不登记索引，并清理本次新建的 DeviceKey。
8. 创建 `CoreRuntime`（预算、事件泵、日志泵、写队列、只读池、CPU 槽位、取消令牌）；**在启动网络前**执行 §4.4.9 的本地对账。
9. 启动网络：创建 iroh `Endpoint`、Router（`cb/ctrl/1`、`cb/blob/1`）、mDNS、Relay 连接、重连/会话治理与同步执行体。网络启动有 `STARTUP_NETWORK_BUDGET_MS`；超时或失败进入 `Degraded`，本地功能继续。
10. 启动任务调度器并执行启动恢复（非终态任务对账；`Running` → `Queued{reason:"app_restart"}`）；启动维护调度器；首次 GC/对账（可异步、可被取消）。
11. 把 Phase 设为 `Running`（或 `Degraded`）；发出初始 `CoreEvent::PhaseChanged`；`new()` 返回（若事件在返回前产生，宿主 sink 必须已就绪；Core 不要求 `CoreClient` 对象已存在）。
12. 任何一步失败：逆序执行已登记的回滚动作（关闭连接、释放锁、撤销网络、清零密钥、删除本次新建但未 ready 的 Profile 目录）；返回 `CoreError`；失败后不得再调宿主回调。启动失败**不得 panic**，也不得把失败当成空 Profile 继续。

**`profiles.json` 的归属**：`<data_root>/profiles.json` 与 `<data_root>/profiles/` 是 **Core 拥有的数据根**；Shell 只读索引，不直接写 Profile 目录（Windows/macOS 外壳文档同此口径）。Core 在 `CoreClient::new` 成功打开/创建 Profile 后，以 `<data_root>/.profiles.lock` 保护读取-修改-写入，并用“写临时文件 → fsync → 原子 rename”更新索引；失败/回滚不得修改索引。索引格式：

```json
{
  "version": 1,
  "active_profile_id": "…",
  "profiles": [
    {"profile_id": "…", "account_uid": "…", "device_name": "…", "created_ms": 1760000000000}
  ]
}
```

- 索引不含口令、ARK、SpaceKey、DeviceKey 或恢复密钥；`account_uid` 可以是规范形式但按本地数据对待。`new` 成功（含已存在 Profile）把 `active_profile_id` 设为当前 id；`CreateProfile` 新激活时追加条目。`.profile-ready` 写入并 fsync 之后才更新索引；索引更新失败时 Profile 仍是完整的 ready 目录，下次启动可由扫描修复索引，且不得把该 Profile 当空库覆盖。
- 激活、`restore` 与 `import_identity_bundle` 同样通过 Core 更新索引。若索引文件缺失/损坏，Core 以扫描 `profiles/` 的合法 Profile 目录重建索引（只读取目录存在性与 `.profile-ready` 标记，不读取/移动 `state.db`/CAS/密钥），无法判断的目录/半成品跳过并记录；Shell 不得写索引来“修复”。
- 列出与删除 Profile 由顶层 UniFFI 函数 `list_profiles` / `delete_profile`（§4.5.3）在持 `.profiles.lock` 时维护；Shell 严禁绕过 Core 直接编辑 `profiles.json` 或删除 `profiles/<profile_id>/`。Core 不因索引缺失而把已有 Profile 数据当空库覆盖。

**本地启动对账（§4.4.9）必须在网络可用前完成的最小集合**：Schema/密钥/空间解锁、`state.db` 与 CAS 目录一致性、`pending_gc` 标记恢复、任务终态对账、OpLog 索引与 HLC 恢复、Profile 锁。重哈希未 fsync 大对象等重活可作为后台对账任务；在网络接受 Blob 请求前，对未完成持久化的对象必须暂停对外提供（见 §4.7.7）。

### 4.4.3 单写者：三级背压写队列

**唯一入口**：所有 `state.db` 写操作（包括 ingest、pin、delete、OPLog 应用、任务状态、策略、peer 信任、watermarks、GC 标记、备份 intent）必须经 `store::writer` 的命令队列。任何其他模块不得 `Connection::execute` 写语句。`rusqlite` 连接只能存在于 `store` 模块内。

**命令分类（编译期枚举，不得新增第四类）**：

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteClass {
    Reliable,              // 用户可见/正确性关键；等待必达，超时报 Busy/Timeout
    Retryable,             // 幂等、可由下一次请求或定时器重试的状态刷新
    DroppableMaintenance,  // 纯提示/统计；丢只影响观测，必须计数
}
```

| 类 | 投递方式 | 队列满 / 超时 | 调用方义务 | 典型命令 |
|---|---|---|---|---|
| `Reliable` | 有界 `send().await` + `STORE_CALL_DEADLINE_MS` | `CoreError::StoreBusy` 或 `QueryTimeout`（可重试） | 必须把失败作为用户可感知/可重试错误处理，不得忽略 | ingest 元数据、pin/delete、Policy、Peer 状态、任务状态迁移、OpLog 应用、watermark 提交、GC 标删 |
| `Retryable` | `try_send`；满立即 `StoreBusy` | 不等待；返回 `StoreBusy` | 调用方必须保留“下次再写最新快照”的机制（定时器/下一事务）；不得把 `Busy` 当成功 | 进度/字节数检查点、last_seen、last_addrs、访问时间批量刷新、可重算的索引维护 |
| `DroppableMaintenance` | `try_send`；满丢弃并 `dropped_maintenance += 1` | 丢弃 + 限频 WARN 日志；不计入可靠写入错误 | 无需重试；不得承载任何正确性状态 | 预热提示、非关键统计、缓存计数采样、维护 ticker 的可选触发 |

实现约束：

- 三条**独立有界队列**（`STORE_QUEUE_RELIABLE` / `STORE_QUEUE_RETRYABLE` / `STORE_QUEUE_MAINTENANCE`）汇入**一个**写线程；写线程优先排空 `Reliable`，其次 `Retryable`，最后维护类。不得让维护类饿死关键写；不得让 `Reliable` 因维护类满而失败。
- 每条命令带 `reply: oneshot<Result<T, CoreError>>`、`deadline` 与 `class`；写线程在 SQLite `busy_timeout` 与命令 deadline 内执行。单条命令不得无限阻塞；事务失败必须 `ROLLBACK`，不得留下半事务。
- 写线程拥有唯一 `Connection`，不共享、不跨线程移动；它可以在 `transaction` 内执行多表语句（§4.7 的事务不变量）。SQLite 之外的、需要在事务前后协调的文件操作（如 rename/fsync）由 L1/sink 与写线程的“intent + 完成”两步命令协调；禁止在持有 SQLite 写事务时做长文件 IO/fsync。
- 写线程不得调用宿主回调、不得等待网络、不得运行 Argon2/BLAKE3（大块）。若有异常（panic），命令边界以 `catch_unwind` 捕获、返回 `Internal` 并置健康位；事务在 RAII 下回滚；线程若无法继续则整个 Core 进入 `Failed/Degraded` 并拒绝后续写（取决于严重度），不得静默继续丢事务。
- `write` 的 async 包装必须把 `send().await` 放在 async 上下文，禁止在 async fn 中直接调用阻塞 `run_write`。所有阻塞 API 只能由写线程、专用维护线程或 `spawn_blocking` 调用。
- `health_snapshot` 的队列深度使用原子计数，由入队方 `fetch_add`、写线程完成时 `fetch_sub`；不得为健康检查抢写锁。

**只读连接池**：

- `READ_POOL_SIZE = min(4, max(2, available_parallelism / 2))` 个只读连接，以 `SQLITE_OPEN_READ_ONLY`（或 `query_only=ON`）打开；WAL 允许读写并发。
- `list_history`、`search_history`、`list_peers`、`list_transfer_tasks`、`get_policy` 的内存快照以外的读查询，以及校验/统计，走只读池；严禁在只读连接上写。
- 每个查询有 `READ_QUERY_DEADLINE_MS`；长页查询使用单条 `BEGIN DEFERRED` 只读事务形成一致快照（尤其 `list_history` 的列表与下一页游标），不得跨请求持有事务。
- 读取池耗尽时排队等待，等待超过 deadline 返回 `QueryTimeout`；不得把写线程借给读请求，也不得为读请求开新连接。

### 4.4.4 结构化任务、取消与 CPU / IO 预算

**TaskTracker（禁止裸 spawn）**：

```rust
pub struct CoreTasks { tracker: Arc<TaskTracker>, name: &'static str }
impl CoreTasks {
    pub fn spawn<F>(&self, name: &'static str, token: CancellationToken, fut: F) -> JoinHandle<()>;
    pub async fn close_and_wait(self, deadline: Duration) -> DrainReport;
}
```

- 任务按层归属：`core` → `net` / `sync` / `task-scheduler` / `maintenance` / `per-session`；每个子任务从父 token 派生，父关闭或退出时子任务必须被取消并等待。
- **禁止** `tokio::spawn`、`tokio::task::spawn`、`std::thread::spawn`、`spawn_blocking` 的裸调用（`spawn_blocking` 必须包在 `CoreTasks`/预算入口；统一由 `runtime::cpu`/`runtime::io` 提供）；架构测试扫描源码，除 runtime 的具名驱动入口外一律红。
- 任何可能 panic 的任务在最外层用 `catch_unwind` 隔离；panic 记 `Internal`，让所属执行体进入 `Degraded`，不得让整个进程 abort（FFI 边界同样不得跨 `extern "C"` unwind）。
- 任务退出时只有一种收口：关闭子 tracker、释放 permit、撤销 token；禁止 detached fire-and-forget。

**独立取消令牌（Shutdown 不走业务队列）**：

```text
shutdown_token（根）
├── net_token            // 停止 accept/mDNS/Relay/会话与同步读取
├── transfer_token       // 停止传输引擎与数据流
├── task_token           // 停止任务调度与文件任务
├── maintenance_token    // 停止 GC/压缩/对账
└── log_token            // 停止日志泵（事件泵另受 gate 关闭）
```

- `shutdown()` 只触发 `shutdown_token` 的取消并等待各执行体；它**不得**把 Shutdown 包成业务命令塞进写队列或会话队列（队列可能已满或卡住，不能作为关闭路径）。
- 取消是协作式的：传输/长读在安全的 `select` 点取消；任何取消点不得丢半条已提交写（数据库事务原子）。任务/IO 的最终收口以 `CancellationToken` + `TaskTracker` 为准，不以 `Drop` 的副作用为准。
- 宿主信号（§4.4.8）使用独立原子标志 + `Notify` 交给信号监督任务；不得用取消令牌（退出应用 ≠ 系统休眠），也不得走业务写队列。

**CPU 槽位（唯一重 CPU 配额）**：

- `CpuSlots` 是带权信号量，容量 `CPU_SLOT_UNITS = min(4, max(2, available_parallelism))`。
- 作业成本：`ArkDerivation`（Argon2id m=64 MiB）成本 **2**；`OpaqueKsf` 成本 **1**；大块 BLAKE3/Outboard（>16 KiB）成本 **1**；小对象（≤16 KiB）可不占槽位，但必须在阻塞/CPU 预算内执行并计入公平队列。
- 任何 Argon2id 作业必须持有 CPU 槽位并在阻塞池执行；因此并发 ARK 派生最多 `floor(CPU_SLOT_UNITS/2)`（通常为 2），防止 N 个 64 MiB KSF 把设备拖死。
- 大块 BLAKE3 + outboard 生成、完整 Bao 验证、文件哈希流水线必须使用 CPU 槽位；禁止在 async worker、事件泵或写线程上运行。CPU 槽位等待超过 `CPU_WAIT_DEADLINE_MS` 返回可重试的 `CoreBusy`/`StoreBusy` 类别错误，不得无限占用任务许可。
- 不引入第二个通用线程池（不引入 rayon）；升级触发条件（真实吞吐瓶颈/阻塞池排队可见）必须先在 ADR 记录。阻塞池许可数 `BLOCKING_IO_PERMITS` 限制同时进行的长文件 IO/fsync。
- CPU/IO 作业的取消：等待队列中的作业可取消；已在执行的大块哈希/Argon2 不可抢占，完成后检查取消并丢弃结果。传输/写入的取消不得留下发布可见的半成品。

### 4.4.5 `health_snapshot()`：纯原子、无锁、零 SQL

- `health_snapshot` 是 Core 的**纯本地常数时间观测**：不得执行 SQL、不得发通道消息、不得获取互斥锁/读写锁、不得等待任务调度或文件 IO。允许读取不可变字段与小规模 DTO 分配，但不得阻塞。
- 数据来源：子系统用 `AtomicU8/U32/U64` 与有界原子计数更新；阶段/会话/任务/队列数值在状态改变时更新。快照结构（`HealthSnapshot`，UniFFI DTO）字段的完整清单见 §4.5.7；内部实现必须保证字段映射来自下列源：
  - `phase` / `shutdown_phase`：生命周期原子状态；
  - `degraded_reasons`：原子位掩码（枚举位）转成列表；
  - `store.*`：三类队列的深度、最大等待毫秒、丢弃计数、读池使用数（原子）；
  - `network.*`：Endpoint 就绪、mDNS/Relay 状态、在线 Trusted/Pending 数、控制会话数、活跃数据流数与收发累计字节（由 mesh 原子维护）；
  - `cache.*`：完整 `remote_cache` / `local_source` 物理字节与当前 `cache.max_bytes` 镜像（由 store/GC 原子维护）；
  - `transfer.*` / `tasks.*`：活跃传输/流/交互传输数与任务状态计数（由调度器原子维护）；
  - `core_version` / `protocol_*` / `schema_version`：编译期常量与当前 schema，非 SQL 读取；
  - `events.*` / `callbacks.*`：事件队列深度、最后序号、丢关键事件计数、gate active/in-flight；
  - `logs.*`：日志队列深度与丢弃计数（由日志泵维护）；
  - `cpu.*`：槽位总量、占用、等待数。
- **写线程、网络线程、事件泵、日志泵、数据传输执行体共同负责更新原子计数**；任何不在这些拥有者里的读取不得修改它们。快照各字段可能来自不同瞬间（非跨字段事务一致性），这是为性能接受的观测语义；需要一致性的调用方使用查询 API。
- 不在 `health_snapshot` 中读取磁盘总量、数据库行数、任务列表或 SQLite 页计数；这些需要昂贵 IO/查询，放在查询 API/维护报告/事件中。
- 必须可随时调用（`Starting` 之后、`ShuttingDown`、`Stopped`）；`Stopped` 后返回终态快照。不得触发任何回调。

### 4.4.6 预算常量表（唯一出处：`runtime/budget.rs` 与 `proto/limits.rs`）

| 常量 | 值 | 说明 / 来源 |
|---|---:|---|
| `NET_WORKERS` | `min(available_parallelism, 8)`，下限 2 | iroh/QUIC 网络运行时 worker 数 |
| `STORE_QUEUE_RELIABLE` / `RETRYABLE` / `MAINTENANCE` | 256 / 256 / 64 | 单写者三条有界 lane（§4.4.3） |
| `STORE_CALL_DEADLINE_MS` | 5000 | 写命令等待/执行上限；可重试错误 |
| `STORE_SQLITE_BUSY_TIMEOUT_MS` | 5000 | SQLite busy 上限；不得无限等待 |
| `READ_POOL_SIZE` | `min(4, max(2, work_threads/2))` | 只读连接池 |
| `READ_QUERY_DEADLINE_MS` | 5000 | 查询 deadline |
| `CPU_SLOT_UNITS` | `min(4, max(2, available_parallelism))` | 带宽信号量单位 |
| `CPU_COST_ARK` / `OPAQUE_KSF` / `LARGE_HASH` | 2 / 1 / 1 | ARK 64 MiB 并发最多约 2 |
| `CPU_WAIT_DEADLINE_MS` | 5000 | 等 CPU 槽位上限；超时可重试 |
| `BLOCKING_IO_PERMITS` | 16 | 长文件读/写/fsync 并发上限 |
| `LARGE_HASH_THRESHOLD_BYTES` | 16 KiB | 超过该值使用 CPU 槽位与 Outboard |
| `EVENT_CRITICAL_CAPACITY` | 4096 | 关键事件有界队列；溢出触发 `StreamGap` |
| `EVENT_PROGRESS_INTERVAL_MS` | 200 | `TransferProgress` 合并刷新节拍 |
| `EVENT_CALLBACK_BUDGET_MS` | 100 | 宿主回调应返回的上限（契约，非抢占） |
| `LOG_RING_CAPACITY` | 4096 | Core 结构化日志有界 ring |
| `LOG_BATCH_MAX_RECORDS` / `LOG_BATCH_MAX_BYTES` | 64 / 256 KiB | 一次 `LogSinkCallback` 最大批量 |
| `LOG_FLUSH_INTERVAL_MS` | 100 | 日志泵/`cb_log_store` 刷新节拍 |
| `SHUTDOWN_TOTAL_BUDGET_MS` | 7000 | 六阶段总预算（≤ 7 s；各阶段见 §4.4.7） |
| `STARTUP_NETWORK_BUDGET_MS` | 3000 | 网络启动不阻塞本地可用 |
| `NET_HANDSHAKE_TIMEOUT_MS` | 10000 | 预认证握手硬超时（含 Hello/OPAQUE/KeyConfirmation） |
| `NETWORK_CHANGE_DEBOUNCE_MS` | 250 | 宿主网络变化信号合并 |
| `INGEST_LEASE_TTL_MS` | 300000 | 数据面摄入预约（未 commit 的 Blob）存活上限 |
| `READY_PIN_TTL_MS` | 30000 | Lazy Fetch 终态（`RepresentationReady`）到打开数据面租约的宽限 |
| `FSYNC_THRESHOLD_BYTES` | 8 MiB | 小对象同步 fsync；大对象后台 fsync |
| `DURABLE_CHECKPOINT_BYTES` / `INTERVAL_MS` | 8 MiB / 1000 | 已验证组位图持久化节拍 |
| `MAX_CONTROL_DTO_BYTES` | 256 KiB | UniFFI 单次 DTO 序列化软上限（§4.5） |
| `MAX_HISTORY_PAGE_ITEMS` / 默认页 | 200 / 50 | 历史页上限与默认值 |
| `MAX_PEER_PAGE_ITEMS` / `MAX_TASK_PAGE_ITEMS` | 200 / 200 | 设备/任务分页上限 |
| `SEARCH_CANDIDATE_WINDOW`（默认/最小/最大） | 2000 / 500 / 5000 | FTS `rowid DESC` 有界候选窗口 |
| `TOMBSTONE_RETENTION_MS` | 30 天（固定） | 删除窗口；不得改成可绕过值（策略只影响历史配额，不改本窗口） |
| `PAIR_TICKET_TTL`（默认/最小/最大） | 600 s / 60 s / 3600 s | 配对票据（§4.3.6 / 主文档 §3.2.4） |
| `APP_KEEPALIVE_FOREGROUND_MS` / `BACKGROUND_MS` | 5000 / 30000 | iroh/QUIC keepalive 档位（新连接/空闲定时） |
| `TASK_OFFER_TIMEOUT_MS` / `TRANSFER_IDLE_TIMEOUT_MS` / `TASK_FINALIZE_TIMEOUT_MS` / `TASK_NO_PROGRESS_MS` | 60 s / 30 s / 30 s / 30 min | ADR-011 语义；属传输/任务预算区 |
| `MAX_STREAMS_PER_TRANSFER` / `MAX_STREAMS_PER_SESSION` | 6 / 24 | 统一传输引擎配额（§4.9） |
| `MAX_RANGE_BYTES` / `RANGE_RETRY_LIMIT` | 16 MiB / 3 | 单个 `ChunkRange` 上限与每区间重试上限（§4.9） |
| `MAX_PROOF_BYTES` | 8 KiB | 单个 16 KiB 组的 Bao 证明上界（实现可拒绝更大证明；§4.9.3） |
| `MAX_CONTROL_FRAME_BYTES` | 256 KiB（数据面组帧由项目文档定义） | 控制面单帧/单 DTO 软上限 |
| `MAX_READ_LEASES` / `MAX_INGEST_RESERVATIONS` | 1024 / 256 | `cb_data_*` 内存租约表容量（§4.6） |
| `MAX_DATA_SLICE_MAP_BYTES` / `MAX_INGEST_BYTES` / `MAX_PATH_BYTES` | 2 GiB / 64 GiB / 32768 | 数据面 C ABI 头文件常量（`cb_data.h`；§4.6.2） |
| `PENDING_PEER_TRUST_TTL_MS` | 120000 | PendingTrust 的实时审批窗口；过期清 SAS |
| `LAZY_FETCH_TIMEOUT_MS` | 120000 | 剪贴板 Lazy Fetch 的单次获取终态超时（终态以 `FetchFailed{Timeout}` 事件交付；Shell 可提前 `cancel_fetch`） |
| `MAX_SYNC_BATCH_OPS` / `MAX_SYNC_BATCH_BYTES` | 128 / 256 KiB | 单个 `OpLogBatch` 上限（§4.8.4） |
| `MAX_OP_PAYLOAD_BYTES` | 240 KiB | 单个 OpLog 明文 CBOR 载荷上限（§4.8.3） |
| `LOG_STORE_RING_CAPACITY` / `LOG_STORE_FLUSH_BATCH_MAX` | 8192 / 1024 | `cb_log_store` 无锁 ring 与单次事务批上限（§4.6.4） |
| `LOG_STORE_DROP_WARN_INTERVAL_MS` | 1000 | 日志丢弃告警限频 |

> 表中数值是初始实现预算；改动必须同时更新本表、`budget.rs`/`limits.rs`、相关测试基准。禁止在调用点写字面量第二份。传输/任务专属常量见 §4.9 与 §4.10。

### 4.4.7 Shutdown 六阶段（每阶段有 deadline，幂等）

`shutdown()`（以及维护型 `restore_data_backup` / `import_identity_bundle` 的“停机半段”）必须按下列顺序执行。总预算 `SHUTDOWN_TOTAL_BUDGET_MS = 7000`；各阶段即使超界也必须继续推进到下一阶段，并在 `ShutdownReport.stragglers` 记录未按时退出者，**不得无限等待**。第二次 `shutdown()` 立即返回同一/成功报告。

| # | 阶段 | 必须执行的动作 | deadline |
|---|---|---|---:|
| 1 | **Seal** | 原子切换到 `ShuttingDown`；拒绝所有新的变更与查询入口（允许 `shutdown`、`health_snapshot`；`on_host_signal` 忽略）；`cb_data_*` 注册表置封锁态（新调用一律返 `CB_DATA_E_SHUTDOWN`）；停止接受新写命令与新传输任务；取消交互 fetch 的新请求。 | 10 ms |
| 2 | **Quiet** | 等待在 Seal 前已进入的 FFI 入口、`data_plane_in_flight` 原子计数归零（有界等待屏障，确保 `cb_data_*` 指针/流读写全部收尾）或命令到达取消点（quiet window 100 ms）；不等待已取消的长操作；事件泵仍可投递既有事件。 | 250 ms |
| 3 | **Quiesce network / transfers / tasks** | 触发 `net_token`/`transfer_token`/`task_token` 取消；停止 mDNS 广播/浏览、accept loop、Relay 保持、会话拨号与重连；尽力向已连接对端发送关闭帧/关闭 QUIC；停止任务调度器派发；取消在途 `cb/blob/1` 流；对非终态任务**写入 `Queued{reason:"app_restart"}`**（不是 `Paused`），保留 `staging/tasks/` 与已验组位图；停止维护调度。 | 2000 ms |
| 4 | **Drain writes** | 关闭非关键写入口；把阶段 3 的任务状态、OpLog/watermark/durability 检查点及所有已接收的 `Reliable` 写排空到写线程；`Retryable`/维护类不再接收；对未完成的 durable fsync 记录状态并在重启对账。 | 2000 ms |
| 5 | **Close storage** | 停止维护/GC；有界 `wal_checkpoint(PASSIVE)`（失败/超时继续）；关闭只读池与写线程；关闭 SQLite；释放/撤销所有数据面租约（`outstanding_leases` 记入报告）；保留 Profile 锁直到阶段 6 完成。 | 1500 ms |
| 6 | **Final silence & join** | 让事件泵/日志泵完成最后 flush 后停止；join Core 任务与命名线程；关闭 `CallbackGate`（取得写锁、`active=false`、清空回调对象引用）并验证无 in-flight 回调；释放 `.profile.lock`；置 `Stopped`；按 §4.6 返回 `ShutdownReport`。 | 1000 ms |

规则与边界：

- 阶段 6 之后返回；**任何调用都不再产生宿主回调**。若宿主回调违反“不阻塞、不可重入”的契约导致阶段 6 拿不到 gate 写锁，Core 必须继续等待，并在阶段 6 的 `ShutdownPhaseReport { phase: FinalSilence, timed_out: true, stragglers: ["callback_gate"] }` 中记录，且**不得提前 drop 回调对象引用**（那会造成 UAF）；这是宿主契约违约，报告必须显式暴露。正常实现下阶段 6 在预算内完成。
- 任何阶段超时都不是成功：`ShutdownReport` 记录超时阶段、耗时、straggler 名与 `callbacks_closed`/`profile_lock_released`；不得谎报。
- `shutdown()` 不向业务队列投递 Shutdown、不等待网络对端确认、不做“优雅任务暂停”；应用退出不是用户暂停。
- Shutdown 期间，数据面不再返回新租约；已有租约在阶段 5 撤销。Shell 必须在退出前释放其复制/粘贴路径；Core 不保证关闭后旧路径继续可用。
- `CoreClient` 不因 shutdown 被 drop；对象保留为 Stopped 状态，允许再次调用 `shutdown`/`health_snapshot`。资源释放不依赖对象析构（析构仅在忘记 shutdown 时做尽力清理并记录告警）。

### 4.4.8 宿主信号 `on_host_signal(HostSignal)`

```rust
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostSignal {
    NetworkChanged,
    SystemSleep,
    SystemWake,
    WindowVisibility,
    AppForeground,
    AppBackground,
}
```

- 实现：`on_host_signal` 是非阻塞入口（Seal 后返回 `ShuttingDown`/忽略）；它更新原子宿主状态并 `Notify` 信号监督任务。信号**不**走业务写队列，**不**等同 shutdown token；重复/乱序信号按状态机合并；监督任务负责网络/keepalive/任务暂停恢复等副作用。
- 信号行为表：

| 信号 | 必须行为 |
|---|---|
| `NetworkChanged` | 去抖 250 ms 后通知 iroh Endpoint 重新枚举本地地址/重建底层 UDP 绑定（按 iroh 1.x 提供的 network-change 接口），重新注册 mDNS 与 Relay；清除对 Trusted 对端的瞬时拨号退避（保留熔断状态）；已认证会话若传输层仍存活则不主动断开，路径切换由 QNT/QUIC Multipath 负责。 |
| `SystemSleep` | 标记 `sleeping=true`；停止任务派发；把 `Running` 任务文件转为 `Paused{reason:"system_suspend"}` 并保留暂存/位图；停止维护 ticker 与 keepalive 发送；不把任务写成 `app_restart`，不删除数据。 |
| `SystemWake` | 标记 `sleeping=false`；触发网络变化处理、恢复 mDNS/Relay；若宿主当前不在后台（或收到 `AppForeground`），把 `Paused{reason:"system_suspend"}` 的任务重新放回 `Queued` 并唤醒调度；执行一次网络对账。 |
| `WindowVisibility` | 宿主的窗口可见性变化提示；Core 不推断显示/隐藏方向、不改变网络/会话/任务/keepalive；仅唤醒并重新评估可延迟的非关键维护/预览节奏。具体可见性门控（暂停 UI 轮询、日志读取等）由外壳负责；Core 不得据此轮询 UI。 |
| `AppForeground` | 标记 `foreground=true`；使用 `APP_KEEPALIVE_FOREGROUND_MS` 的 keepalive 档位；恢复 mDNS 广播/浏览与信任对端重连；若不在 `sleeping` 且存在 `Paused{reason:"system_suspend"}` 任务，则转 `Queued`；触发一次同步摘要交换。 |
| `AppBackground` | 标记 `foreground=false`；使用 `APP_KEEPALIVE_BACKGROUND_MS` 档位（降低空闲保活）；停止非必要的 mDNS 广播/维护；保持已建立会话与正在运行的任务（是否继续由宿主前台服务/系统策略决定）。不得自动把所有任务改成 `Paused`/`Failed`；若宿主随后上报 `SystemSleep`，按该信号处理。 |

- keepalive 仅影响**新连接**与空闲保持定时；不因信号强行断开已认证会话。若 iroh 1.x 只允许在创建传输时设置 keepalive，Core 可保持当前连接不变、把新值应用于后续连接/会话，不要求重建 `Endpoint` 或更换 `DeviceKey`。
- 宿主信号不改变信任/策略/密钥；不触发 Host 回调。若宿主忘记上报，Core 仍应通过传输超时与 mDNS 正常收敛，但移动端可能多耗电。
- 信号处理失败只能使对应子系统 `Degraded`（例如网络重建失败），不得清除历史/密钥/信任；`NetworkChanged` 不把已认证且仍有响应的对端标离线，除非传输层确实断开。

### 4.4.9 启动恢复、崩溃一致性与故障隔离

**启动对账（顺序固定）**：

1. 校验 `state.db` 与密钥/空间；确定 `SpaceKey` 与 `account_key_epoch`。
2. 恢复 HLC：取本机与已存储 OpLog/watermark 的最大 `(ts_ms, counter)` 和当前 `now_ms()` 的较大者；重启不得复用 HLC/`op_id`。
3. 不对 `oplog` 做格式猜测或改写；只校验当前 schema。恢复 `sync_watermarks`；若 `space` 有未完成压缩，按 §4.8 处理。
4. 校验 `blobs` 与 CAS 目录：
   - `state='complete'` 且文件不存在/大小不符 → 按引用决定 `state='missing'` 或 `pending_gc=1`；通知下游该表示暂不可用。
   - `state='complete' AND durable=0` → 进入内存 `verify_pending`，必须流式重算 BLAKE3；通过后置 `durable=1`，失败/大小不符则标记 `missing` 并删除不可信文件。在验证完成前不得通过 `cb_data_open_blob_path` 暴露该 Blob。小对象可直接阻塞完成，大对象在后台 CPU 槽位验证，启动尽快返回。
   - `state='partial'`：只信任已经持久化到 `blobs.verified_groups` 的组（这些组在写入时与 fsync 后提交，见 §4.7.7）；`staging/blobs/<hash>.part` 的大小必须覆盖位图；把其他组视为缺失。刷新 `outboard` 时按需重建。
   - `pending_gc=1` 且 `ref_count=0`：按 §4.7.5 在新事务中复核后清理；有租约/备份/验证中的条目跳过。
   - 孤儿文件（`blobs/`、`outboard/` 中没有 DB 行或不属于任何任务）：删除或移入运维隔离；必须能区分“刚写入尚未提交”的 Blob（按年龄/写标记与启动前锁保护）并保留。
   - 孤儿 `staging/blobs/*.part` 没有对应 partial 行：在启动宽限后删除；不得删除仍被任务/续传引用的部分对象。
5. `transfer_tasks` / `transfer_task_files`：
   - 非终态任务（`Running`）→ `Queued{reason:"app_restart"}`；保留暂存与 `verified_groups`，不假装仍有在途连接。
   - 按 ADR-011 §5.7/§10.6 检查提交 intent：目标文件存在且大小/根哈希符合 → 标完成；暂存存在而目标不在 → 补 `rename`；都不在 → 回 `Queued` 重拉。`Paused{reason:"user"}` 跨重启保持；`Paused{reason:"system_suspend"}` 按宿主当前状态决定。
   - 孤儿 `staging/tasks/`（无对应非终态任务/文件）清掉；进行中的任务不得误删。
   - 目标目录只允许出现完整文件（先 `rename` 后上报），半成品永不进目标目录。
6. 刷新 `previews`/`exports` 等派生缓存；它们不是权威数据，缺失可重建；不得因派生缓存失败阻止启动。
7. 重建内存索引与健康原子；登记待执行 GC/压缩；最后才启动网络、接受 Blob 请求与用户写入入口。

**崩溃一致性硬不变量（测试必须断言）**：

1. `blobs.state='complete' ⇒` 该文件存在（除非被标记 `missing`/`pending_gc`）；所有 `complete` 文件要么 `durable=1`，要么在启动验证队列中。
2. `blobs.pending_gc=1 ⇒ ref_count=0` 在其置位事务内成立；物理 unlink 永远在复核后发生。
3. `oplog` 无重复 `op_id` 与 `(space_id, origin_device_id, origin_seq)`；`sync_watermarks.max_origin_seq` 与 `oplog` 中该 origin 的连续最大序号严格一致、无缺口。
4. `transfer_tasks` 中无 `Running` 跨重启；目标目录里没有未完成文件名的“半成品”被当作完成。
5. 任意一次正常 `shutdown()` 后，`state.db` 可被下一次 `new()` 打开且不触发“重建/丢表”；WAL/索引可由 SQLite 恢复。
6. 所有数据面租约在 `Stopped` 后无效；没有回调越过 `Stopped` 返回。

**故障隔离**：

| 故障 | 处理 |
|---|---|
| 单条命令/任务 panic | `catch_unwind` + RAII 回滚，返回 `Internal`；所属执行体健康位降级；写线程/事件泵不得静默死亡 |
| 网络 Endpoint/Relay 不可用或 driver 死亡 | 进入 `Degraded(network)`；由受 `TaskTracker` 监管的网络监督任务按抖动退避重建（1 s → 60 s，上限后保持 Degraded）；不重启 Core、不丢数据库/信任；任务回 `Queued` 而不是 `Failed` |
| mDNS 不工作/无 Relay | 仅影响发现/跨网；已知地址簿/Trusted 仍可直连；不得阻塞本地功能 |
| 磁盘满/fsync 失败 | 接收/任务提交失败并具体化错误（`TASK_NO_SPACE`/`Io`）；保留已验组，不得把半文件发布到目标/CAS complete；健康显示存储降级 |
| 写队列满/超时 | `StoreBusy`/`QueryTimeout` 可重试；关键写不得静默丢；维护类丢弃计数 |
| 回调超时/阻塞 | 阶段 6 的 `ShutdownPhaseReport` 标记 `timed_out=true` 且 `stragglers` 含 `callback_gate`；不 drop 引用、不发起新回调；这属于宿主违约 |
| 单 Profil e 密钥缺失/损坏 | 返回 `DeviceKeyMissing`/`CorruptData`；不生成新身份、不尝试猜测；由用户选择导入身份包或新建 Profile |
| 未知未来 OpLog 实体/能力 | 当前版本按能力协商处理；不得把无法解释的 OpLog 当成可覆盖数据删除；需要时请求快照（§4.8） |

---

## 4.5 UniFFI 控制面契约

### 4.5.1 绑定与契约原则

- 所有宿主可调用的控制面接口定义在唯一原生交付库 `crates/cb_core_ffi`：其中 `cb_core` namespace 暴露 `CoreClient` 与顶层 Profile 工具，`cb_log_store` namespace 独立暴露 `LogStoreClient` 与日志 DTO，二者零业务耦合；`cb_core` 只提供纯 Rust 服务接口与领域类型。UniFFI 类型、callback trait、错误枚举与门面胶水是 `cb_core_ffi` 的唯一职责；门面不得写业务逻辑。
- 版本锁：`uniffi = "=0.31.0"`（`Cargo.toml` 精确约束 + `Cargo.lock` 固化）+ NordSecurity `uniffi-bindgen-cs` tag `v0.11.0+v0.31.0`（commit `e10ce410eb3a10cc19c7928b93ea8d84e038c034`）；Windows/Android/macOS 必须用同一 `uniffi` 版本生成，官方 `uniffi-bindgen` 亦与该版本一致。CI 生成绑定到临时目录并与仓库生成物逐字 diff；任一差异、任一平台编译失败、任一版本不一致都失败（§4.11.5）。
- 生成绑定：C#（`Task<T>`，.NET 10 WinUI3 JIT/R2R/Native AOT）、Swift（`async`）、Kotlin（`suspend`）。不手写 P/Invoke、JNI、`dlopen` 绑定；不提供 JSON C ABI。
- **只读/命令边界**：控制面只承载轻量命令、查询、事件与回调；大载荷走 §4.6 的 `cb_data_*`。控制面 DTO 不得出现 `Vec<u8>`、Base64 正文、`serde_json::Value` 大字段。唯一例外是回调 `KeyStoreProvider` 的 32-byte DeviceKey seed（见 §4.5.8）。
- **单次 DTO 预算**：任何一次方法参数、返回值或事件序列化后的估算大小不超过 `MAX_CONTROL_DTO_BYTES = 256 KiB`（软约束；Core 分页/分批量并拒绝超限输入）。日志回调与 `cb_data_*` 不属于控制面 DTO，按各自预算。
- 所有方法/回调必须是线程安全的：`CoreClient` 可被宿主多线程并发调用；Core 不得要求宿主用一把全局锁串行化。回调运行在 Core 拥有的线程上，宿主必须把 UI 工作 marshal 回主线程。
- 异步方法返回 UniFFI 生成的 `Task`/`async`/`suspend`；Core 的 async 方法内部不得阻塞写库。`new` 与 `shutdown` 是**同步有界**方法：必须由外壳在非 UI 线程调用。
- 明确禁止：在回调中调用任何 `CoreClient` 方法；在控制面传文件内容；在 `LogSinkCallback` 中阻塞；把 `CoreEvent` 当轮询使用（外壳只在启动/重连时拉一次列表，此后靠事件增量）。
- UniFFI 方法被宿主取消/丢弃 future 时，Core **不**把“丢弃等待”视为事务回滚：已提交的写仍生效；需要取消的传输用 `cancel_fetch` / `control_transfer_task(Cancel)`；需要停止 Core 用 `shutdown`。异步入口不得依赖调用方取消来做状态恢复。

### 4.5.2 构造配置、回调接口与日志记录

```rust
#[derive(uniffi::Enum, Clone, Debug)]
pub enum CoreAuthMode {
    CreateProfile {
        account_password: String,
        recovery_key: String,               // 32 字符 Crockford Base32，必填；丢失即 RecoveryKeyRequired
    },
    Unlock {
        account_password: String,           // 错密直返 InvalidCredentials；绝不静默尝试恢复
    },
    RecoverWithKey {
        recovery_key: String,               // 32 字符 Crockford Base32
        new_account_password: String,       // 必须满足创建期口令门槛
    },
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct CoreConfig {
    pub instance_id: u64,
    pub data_root: String,
    pub profile_id: String,
    pub device_name: String,
    pub account_uid: String,
    pub auth: CoreAuthMode,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct ProfileSummary {
    pub profile_id: String,
    pub account_uid: String,
    pub device_name: String,
    pub created_ms: i64,
    pub last_opened_ms: Option<i64>,
    pub is_active: bool,
}

#[uniffi::export(callback_interface)]
pub trait KeyStoreProvider: Send + Sync {
    /// 返回 32-byte Ed25519 seed；无条目返回 None。OS 命名空间见 §4.3.2。
    fn load_device_key(&self, profile_id: String) -> Result<Option<Vec<u8>>, CoreError>;
    fn store_device_key(&self, profile_id: String, key: Vec<u8>) -> Result<(), CoreError>;
    fn delete_device_key(&self, profile_id: String) -> Result<(), CoreError>;
}

#[uniffi::export(callback_interface)]
pub trait CoreEventSink: Send + Sync {
    fn on_event(&self, envelope: CoreEventEnvelope);
}

#[uniffi::export(callback_interface)]
pub trait LogSinkCallback: Send + Sync {
    /// 每次 ≤64 条、≤256 KiB，或 100 ms 到期的结构化日志批量。
    fn on_log_batch(&self, records: Vec<LogRecord>);
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct LogRecord {
    pub ts_ms: i64,
    pub level: LogLevel,
    pub source: LogSource,
    pub module: String,                 // ≤128 UTF-8 bytes
    pub trace_id: Option<String>,       // ≤64 UTF-8 bytes
    pub profile_id: Option<String>,
    pub message: String,                // ≤8 KiB，Core 按 UTF-8 边界截断
    pub fields_json: Option<String>,    // ≤8 KiB 的 JSON object 字符串；非控制面 schema 权威
}

#[derive(uniffi::Enum, Clone, Copy, Debug)]
pub enum LogLevel { Trace, Debug, Info, Warn, Error }

#[derive(uniffi::Enum, Clone, Copy, Debug)]
pub enum LogSource { Core, HostILogger, OsLog, Bootstrap, LogStore }
```

- `CoreConfig` 字段是**输入**，不是可突变状态；`CoreAuthMode` 内的口令与 `recovery_key` 在 Core 内进入 `zeroize` 保护的 `AccountSecret`，不落盘、不进事件。Shell 应尽量使用非驻留字符串并在调用后清零自己的副本。
- `instance_id` 必须在进程内唯一；`CoreClient::new` 将其注册到 C 数据面句柄表（§4.6）。重复 id → `InvalidArgument`。`shutdown()` 阶段 6 注销；`cb_data_*` 随后返回 `CB_DATA_SHUTDOWN`。
- `CoreAuthMode::CreateProfile`：目标目录必须是可新建的（或仅含未 ready 的半成品）；`recovery_key` 必填；已有 `.profile-ready` 的目标返回 `ProfileAlreadyExists`。`Unlock` / `RecoverWithKey`：目录与 `state.db` 必须存在，否则 `ProfileNotFound`；`Unlock` 错口令直返 `InvalidCredentials`，恢复式改密必须显式使用 `RecoverWithKey`。
- `KeyStoreProvider` 的 namespace 由 Shell 拼为 `clipbridge/profile/<profile_id>/device_key`；Core 只传 `profile_id`。`load_device_key` 返回 `Some` 时长度必须为 32，否则 `DeviceKeyInvalid`；`store_device_key` 失败使 `new`/身份导入失败。
- 回调对象由宿主实现；Core 必须把它们放在 `CallbackGate` 后，`shutdown` 返回后不得再调用。`CoreEventSink::on_event` 与 `LogSinkCallback::on_log_batch` 应快速返回（≤100 ms）且不得重入 Core；`KeyStoreProvider` 的调用必须为**同步非交互实现**（禁止在回调内弹系统认证窗口或阻塞切回 UI 线程），且只发生在启动/导入/身份替换/删除 Profile 等受控边界。
- **Core 日志流中立性与非阻塞背压**：`LogRecord` 是 Core 日志流与 `cb_log_store` 的权威中立记录；Core 只写 `LogSource::Core`，**且 `LogRecord.message` 恒为稳定中性技术英文**（严禁在 Core 内拼装面向终端用户的多语言文案）。日志环满时的背压策略固定为**非阻塞丢弃**：优先丢弃尚未入批的 `Trace`/`Debug` 记录，若仍满则丢弃最旧记录并原子累加 `HealthSnapshot.logs.dropped_logs`，绝不阻塞 Core 业务线程或 `CallbackGate`。字段长度上限在本表中固定，超出按 UTF-8 边界截断并附加 `"truncated":true` 字段（不得改变日志语义）。
- `fields_json` 不受 DTO schema 约束，但必须是合法 JSON object 且 ≤8 KiB；Core 不因日志字段解析失败而拒绝业务。

### 4.5.3 `CoreClient` 方法全表（逻辑 Rust 签名）

```rust
// —— 顶层无状态 Profile 管理入口（UniFFI 导出函数，可在 CoreClient::new 前调用）——
#[uniffi::export]
pub fn list_profiles(data_root: String) -> Result<Vec<ProfileSummary>, CoreError>;
#[uniffi::export]
pub fn delete_profile(
    data_root: String,
    profile_id: String,
    key_store: Box<dyn KeyStoreProvider>,
) -> Result<(), CoreError>;

impl CoreClient {
    // —— 生命周期与快照（同步；new/shutdown 可在非 UI 线程阻塞）——
    #[uniffi::constructor]
    pub fn new(
        config: CoreConfig,
        key_store: Box<dyn KeyStoreProvider>,
        events: Box<dyn CoreEventSink>,
        logs: Box<dyn LogSinkCallback>,
    ) -> Result<Arc<CoreClient>, CoreError>;
    pub fn shutdown(&self) -> ShutdownReport;
    pub fn health_snapshot(&self) -> HealthSnapshot;

    // —— 剪贴板域 ——
    pub async fn ingest_clipboard_meta(&self, meta: ClipboardMeta)
        -> Result<IngestOutcome, CoreError>;
    pub async fn list_history(&self, query: HistoryQuery)
        -> Result<HistoryPage, CoreError>;
    pub async fn search_history(&self, query: SearchQuery)
        -> Result<SearchPage, CoreError>;
    pub async fn ensure_representation_ready(&self, req: FetchRequest)
        -> Result<FetchHandle, CoreError>;              // 立即返回 fetch_id；终态走 RepresentationReady/FetchFailed 事件
    pub fn cancel_fetch(&self, fetch_id: String)
        -> Result<bool, CoreError>;                     // 幂等；只取消该 fetch_id 的等待/共享引用
    pub async fn set_item_pinned(&self, item_id: String, pinned: bool)
        -> Result<ItemPinOutcome, CoreError>;
    pub async fn delete_item(&self, item_id: String)
        -> Result<DeleteOutcome, CoreError>;
    pub async fn evict_item_local_cache(&self, item_id: String)
        -> Result<EvictOutcome, CoreError>;
    pub async fn materialize_item_export(&self, item_id: String)
        -> Result<ExportLease, CoreError>;
    pub fn release_export(&self, export_id: String)
        -> Result<(), CoreError>;

    // —— 定向文件传输域（ADR-011）——
    pub async fn create_transfer_task(&self, req: CreateTransferTaskRequest)
        -> Result<String, CoreError>;                 // 返回 task_id；详情/进度走 TaskUpdated/list
    pub async fn list_transfer_tasks(&self, query: TransferTaskQuery)
        -> Result<TransferTaskPage, CoreError>;
    pub async fn control_transfer_task(&self, task_id: String, action: TransferControlAction)
        -> Result<TransferTask, CoreError>;

    // —— 设备与信任 ——
    pub async fn list_peers(&self, query: PeerQuery)
        -> Result<PeerPage, CoreError>;
    pub async fn approve_peer(&self, endpoint_id: String, sas: String)
        -> Result<PeerInfo, CoreError>;
    pub async fn revoke_peer(&self, endpoint_id: String)
        -> Result<PeerInfo, CoreError>;
    pub async fn set_peer_policy(&self, endpoint_id: String, patch: PeerPolicyPatch)
        -> Result<PeerInfo, CoreError>;
    pub async fn export_pair_ticket(&self, ttl_seconds: Option<u32>)
        -> Result<PairTicket, CoreError>;
    pub async fn import_pair_ticket(&self, uri: String)
        -> Result<PairImportOutcome, CoreError>;

    // —— 策略与维护 ——
    pub fn get_policy(&self) -> Result<ProfilePolicy, CoreError>;
    pub async fn update_policy(&self, patch: PolicyPatch)
        -> Result<ProfilePolicy, CoreError>;
    pub async fn trigger_gc(&self, scope: GcScope)
        -> Result<GcReport, CoreError>;
    pub async fn export_data_backup(&self, req: ExportBackupRequest)
        -> Result<BackupReceipt, CoreError>;
    pub async fn restore_data_backup(&self, req: RestoreBackupRequest)
        -> Result<MaintenanceReceipt, CoreError>;
    pub async fn export_identity_bundle(&self, req: ExportIdentityRequest)
        -> Result<IdentityBundleReceipt, CoreError>;
    pub async fn import_identity_bundle(&self, req: ImportIdentityRequest)
        -> Result<MaintenanceReceipt, CoreError>;
    pub async fn rotate_account_password(&self, req: RotatePasswordRequest)
        -> Result<RotatePasswordOutcome, CoreError>;

    // —— 宿主信号 ——
    pub fn on_host_signal(&self, signal: HostSignal) -> Result<(), CoreError>;
}
```

**方法语义、同步性与失败面（逐方法）**：

| 方法 | 模式 | 关键语义 / 失败面 |
|---|---|---|
| `list_profiles`（顶层函数） | 同步 | 读取 `<data_root>/profiles.json`（短持 `.profiles.lock` 读锁），返回已有 Profile 元数据列表；可在 `CoreClient::new` 前调用，供首次启动/解锁/切换页选择。 |
| `delete_profile`（顶层函数） | 同步 | 仅当目标 Profile 未被 `.profile.lock` 占用且非当前运行实例时：调用 `key_store.delete_device_key(&profile_id)`、原子摘除 `profiles.json` 索引并安全删除 `profiles/<profile_id>/` 目录。持锁返回 `ProfileLocked`；密钥库失败则不摘除索引。 |
| `new` | 同步构造（非 UI 线程） | 必须完成本地启动（锁、DB、密钥、对账），并在有界预算内启动网络；成功返回 `Arc<CoreClient>`；失败不交付对象、不回调。 |
| `shutdown` | 同步有界（≤7 s） | 六阶段关闭（§4.4.7）；幂等；返回 `ShutdownReport`；不得从回调线程调用。 |
| `health_snapshot` | 同步、无锁 | 纯原子/不可变字段；零 SQL、零通道、零互斥；可在任何阶段（含 Stopped）调用。 |
| `ingest_clipboard_meta` | async | 把已由数据面摄入并持租约的表示组装成一个本地剪贴板条目；校验 kind/representations/限额/路径；单事务写条目+表示+Blob 引用+OpLog+FTS；成功即发出 `ItemAdded`。失败必须不消耗/不泄漏租约（可由 Shell 释放）。 |
| `list_history` | async | 只读池 keyset 分页；不含 tombstone；按 `(sort_ts_ms DESC, item_id DESC)`；按字节预算截断该页并由 `next_cursor` 续页。不使用 FTS。 |
| `search_history` | async | FTS5 `rowid DESC` 有界候选窗口 + 回表过滤/时间排序；查询为字面子串（非 FTS 语法）；返回窗口耗尽提示；不使用无界排序。 |
| `ensure_representation_ready` | async | **立即**返回 `FetchHandle { fetch_id, item_id, rep_index, already_ready, blake3_hex, size_bytes }`；若已就绪则 `already_ready=true`（不等待、不发终态事件）；否则走交互优先直通拉取，并在该 fetch_id 的 `ensure` 调用返回之后通过 `RepresentationReady`/`FetchFailed` 恰好一个终态事件通知。可被 `cancel_fetch`、条目删除、shutdown 取消。 |
| `cancel_fetch` | 同步 | 按 `fetch_id` 取消该等待者；幂等；返回是否确有该 fetch_id 的在途请求；若它是唯一等待者则取消底层传输，否则仅移除该请求的订阅；已落盘已验组保留；终态由 `FetchFailed{Canceled}` 或原结果通知。 |
| `set_item_pinned` | async | live 条目 LWW pin/unpin；状态真正改变时生成 `item_pin` op；否则 no-op；不能对 tombstone 操作。 |
| `delete_item` | async | **全设备同步 Tombstone**：清表示与元数据（保留最小 tombstone 行）、释放引用、写 `item_delete` op、删除 FTS 项；幂等；不回退为“仅本机隐藏”。 |
| `evict_item_local_cache` | async | **仅清本机缓存**：只清该条目引用且不与其他 live 条目共享的 `remote_cache` Blob 的物理字节/派生缓存；不动条目、不写 OpLog、不删除 `local_source`、不触碰任务暂存；有租约/备份 pin 时跳过并报告。 |
| `materialize_item_export` | async | 为 FileList 条目在 `profiles/<profile_id>/exports/<export_id>/` 下物化保留经 `util::path` 校验的 `rel_name` 视图（优先硬链接或受控只读副本）并 pin 住对应 Blob；所有文件必须处于 `Ready`，否则 `BlobIncomplete`。 |
| `release_export` | 同步 | 释放由 `materialize_item_export` 创建的导出视图与内部 Blob 保护 pin，并清理对应 `exports/<export_id>/` 目录；幂等。 |
| `create_transfer_task` | async | 仅发送方：校验 Trusted/共享方向、文件存在/常规文件/上限/路径；立即入持久队列（哈希后台），**返回 task_id**；详情/进度走 `TaskUpdated`/`list_transfer_tasks`；不传文件字节。 |
| `list_transfer_tasks` | async | 任务 keyset 分页（ADR-011 6 状态 + reason）；只读池；不轮询。 |
| `control_transfer_task` | async | Accept/Reject/Pause/Resume/Cancel/Retry；幂等；按 ADR-011 状态机；结果通过 `TaskUpdated` 推进。 |
| `list_peers` | async | Pending/Trusted（可选 Revoked）分页；`PeerInfo` 含信任状态、共享标志、地址簿与当前 pending SAS（仅内存）。 |
| `approve_peer` | async | 仅当该 endpoint 存在带匹配 SAS 的实时 pending 握手；或将 Revoked 在本次显式重新配对中提升；写入 Trusted；不排队未收到数据。 |
| `revoke_peer` | async | Trusted/Pending → Revoked；关闭会话；撤销/拒绝后续数据；保留拒绝事实；不删除条目历史。 |
| `set_peer_policy` | async | 修改 `share_to`/`accept_from`；作用于新同步/新任务；不破坏已建立会话；Revoked 不允许。 |
| `export_pair_ticket` | async | 生成短时 `cb-pair://` 票据；不含密钥/口令/账号；Endpoint 未就绪/无地址无 Relay 时 `NetworkUnavailable`。 |
| `import_pair_ticket` | async | 解析/校验/去重票据，内存保存并开始拨号；对 Trusted 返回 AlreadyTrusted；对 Revoked 只开启受限重新配对。 |
| `get_policy` | 同步、无 SQL | 读取内存中的不可变 `ProfilePolicy` 快照；不受写队列阻塞；Stopped 后仍返回最后内存快照（`Ok`），不抛异常、不读表。 |
| `update_policy` | async | 全量校验 patch（原子，任一键非法则全部拒绝）→ 写 `profile_policy` → 替换内存快照 → 应用热副作用 → 发 `PolicyUpdated`。 |
| `trigger_gc` | async | 按 `GcScope` 执行缓存/历史/tombstone/staging 治理并返回报告；不阻塞读；受 shutdown 取消；不丢失数据面租约。 |
| `export_data_backup` | async | 在线一致快照导出一个备份目录（不含 DeviceKey、日志、staging、派生预览）；支持可选用户独立备份口令加密；可用中 Shell 继续用 Core；不阻塞写线程长 IO。 |
| `restore_data_backup` | async（维护型） | 在**运行中的 `CoreClient`** 上调用：先校验备份（含可选 `passphrase` 与当前 ARK 验证）；成功后执行六阶段停机的 1–5 阶段、替换当前 Profile 数据、完成阶段 6；返回 `MaintenanceReceipt{restart_required:true}`；CoreClient 进入 `Stopped`，只能由 Shell 销毁并新建 Core 继续。失败在停前报错且不破坏旧数据；停机后失败必须保留可恢复旧/新目录并报告。 |
| `export_identity_bundle` | async | 导出加密身份迁移包（DeviceKey + 当前 Profile 数据）；必须在内存中有 DeviceKey；写文件临时文件 + fsync + rename；不影响运行。 |
| `import_identity_bundle` | async（维护型） | 在**运行中的 `CoreClient`** 上调用：校验/解密/验证身份包（账号必须与当前 Profile 一致）；成功后执行停机替换、调用 `store_device_key` 写入导入的 seed、解除旧身份；返回 `restart_required:true` 且对象进入 `Stopped`。失败不得覆盖当前 DeviceKey。 |
| `rotate_account_password` | async | 校验旧口令并重派生 ARK；只重包 `SpaceKey`（account wrap）并递增 `account_key_epoch`；不动 OpLog/Blob；新口令过门槛；更新内存 OPAQUE/ARK 凭据；发 `AccountKeyRotated`；不向其他设备同步口令。 |
| `on_host_signal` | 同步、非阻塞 | 更新原子宿主状态并通知信号监督任务；Seal 后返回 `ShuttingDown`；不产生回调、不走业务队列。 |

**异步/同步与阻塞的硬规则**：

- 所有 async 方法必须由 UniFFI 在 Core 运行时上驱动；方法内部不得直接执行阻塞写库、文件 IO、Argon2、大块哈希或长 `recv`；只能等待命令回复、读池任务与 CPU/IO 许可。
- `new`/`shutdown` 是 Core 仅有的两个可长时间占用调用线程的公开入口；外壳必须从 UI 线程移出。`health_snapshot` 必须 O(1) 且不 yield。
- `cancel_fetch`/`get_policy`/`on_host_signal` 不得等待写线程或网络；它们仅更新原子/取消令牌/查内存。若其内部需要与写线程同步，必须通过非阻塞路径（原子/短暂写命令）实现。
- 返回 `Result<_, CoreError>` 的方法只表达**入口与请求错误**；任务/传输的执行失败主要通过 `TaskUpdated`/`FetchFailed`/`PolicyUpdated` 或日志反映。`ensure_representation_ready` 只对请求本身非法/无可行源等可立即判定的入口错误返回 `CoreError`；一旦接受并返回 `fetch_id`，所有后续网络/超时/校验/取消结果都通过带同一 `fetch_id` 的 `RepresentationReady` 或 `FetchFailed` 事件交付，调用线程不等待传输完成。
- 所有写 API 的并发调用由 Core 线性化（单写者）；`Reliable` 写失败返回可重试错误，不得“先返回成功后台悄悄丢”。`Retryable` 状态刷新失败由实现按 §4.4.3 重试或合并。
- 任何方法在 `ShuttingDown` 后必须返回 `ShuttingDown`（`shutdown`/`health_snapshot` 除外；`get_policy` 返回最后一个内存快照）。在 `Stopped` 后必须返回 `Stopped`（`health_snapshot` 仍返回、`get_policy` 返回最后快照；`shutdown` 幂等返回报告）。维护型 `restore`/`import` 成功返回后对象为 `Stopped`。

---

### 4.5.4 请求 / 响应 DTO（不含事件、错误与健康，三者见后）

```rust
// ───────────── 剪贴板域 ─────────────
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind { Text, RichText, Image, FileList }

#[derive(uniffi::Record, Clone, Debug)]
pub struct LocalRepresentation {
    pub rep_index: u32,                 // 连续 0..n-1，文件顺序即此顺序
    pub mime: String,                   // 1..128 UTF-8 bytes
    pub rel_name: Option<String>,       // 仅 FileList 必填；≤255 bytes；过 util::path
    pub blake3_hex: String,             // 64 小写 hex；必须来自 cb_data_ingest_* 回执
    pub size_bytes: u64,
    pub ingest_lease_id: u64,           // 数据面摄入租约；提交时被消费
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct ClipboardMeta {
    pub kind: ItemKind,
    pub representations: Vec<LocalRepresentation>,
    pub preview_text: Option<String>,   // ≤256 UTF-8 bytes；Core 按 UTF-8 截断
    pub search_text: Option<String>,    // ≤4096 UTF-8 bytes；省略时由 Core 从 preview_text/文件名派生
    pub acknowledge_over_soft: bool,    // 用户已确认超过软限额；否则返回 SoftLimitExceeded
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct IngestOutcome {
    pub item_id: String,
    pub total_bytes: u64,
    pub representation_count: u32,
    pub over_soft_limit: bool,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HistoryCursor { pub sort_ts_ms: i64, pub item_id: String }

#[derive(uniffi::Record, Clone, Debug)]
pub struct HistoryQuery {
    pub space_id: Option<String>,       // None = "default"
    pub limit: Option<u32>,             // default 50，max 200
    pub cursor: Option<HistoryCursor>,  // None = 第一页
    pub kind: Option<ItemKind>,
    pub origin_device_id: Option<String>,
    pub pinned_only: bool,
    pub from_ms: Option<i64>,           // 含
    pub to_ms: Option<i64>,             // 不含
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepresentationState { Ready, Partial, Missing }

#[derive(uniffi::Record, Clone, Debug)]
pub struct RepresentationInfo {
    pub rep_index: u32,
    pub mime: String,
    pub rel_name: Option<String>,
    pub blake3_hex: String,
    pub size_bytes: u64,
    pub state: RepresentationState,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct HistoryItem {
    pub item_id: String,
    pub space_id: String,
    pub kind: ItemKind,
    pub origin_device_id: String,
    pub sort_ts_ms: i64,
    pub total_bytes: u64,
    pub preview_text: Option<String>,
    pub preview_thumb_hash: Option<String>,
    pub pinned: bool,
    pub representations: Vec<RepresentationInfo>, // 全量表示；受每条目上限约束
    pub created_ms: i64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub next_cursor: Option<HistoryCursor>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct SearchQuery {
    pub query: String,                  // 1..256 UTF-8 bytes；字面子串语义
    pub space_id: Option<String>,
    pub kind: Option<ItemKind>,
    pub origin_device_id: Option<String>,
    pub pinned_only: bool,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub candidate_window: Option<u32>,  // 默认取 search.candidate_window；有效 500..5000
    pub limit: Option<u32>,             // default 50，max 200
    pub cursor: Option<HistoryCursor>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct SearchPage {
    pub items: Vec<HistoryItem>,
    pub next_cursor: Option<HistoryCursor>,
    pub candidate_window: u32,
    pub window_exhausted: bool,         // 候选窗口恰好取满：结果可能不完整，UI 应提示细化查询
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FetchRequest {
    pub item_id: String,
    pub rep_index: u32,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct FetchHandle {
    pub fetch_id: String,               // UUIDv7；本请求的关联 id；终态事件携带同一 id
    pub item_id: String,
    pub rep_index: u32,
    pub blake3_hex: String,
    pub size_bytes: u64,
    pub already_ready: bool,            // true：数据已就绪，不保证再发终态事件；false：等待恰好一个终态事件
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct ItemPinOutcome {
    pub item_id: String,
    pub pinned: bool,
    pub changed: bool,
    pub pin_hlc_ts_ms: i64,
    pub pin_hlc_counter: u32,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct DeleteOutcome {
    pub item_id: String,
    pub already_deleted: bool,
    pub tombstone_hlc_ts_ms: i64,
    pub tombstone_hlc_counter: u32,
    pub released_blob_count: u32,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct EvictOutcome {
    pub item_id: String,
    pub evicted_blobs: u32,
    pub skipped_shared_blobs: u32,
    pub skipped_leased_blobs: u32,
    pub skipped_local_source: u32,
    pub freed_bytes: u64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct ExportedFile {
    pub rep_index: u32,
    pub rel_name: String,
    pub exported_path: String,          // 位于 exports/<export_id>/ 内的绝对路径（供系统剪贴板写入）
    pub size_bytes: u64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct ExportLease {
    pub export_id: String,
    pub item_id: String,
    pub files: Vec<ExportedFile>,
}

// ───────────── 定向任务域（对齐 ADR-011） ─────────────
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferDirection { Outgoing, Incoming }

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferTaskState { Queued, Running, Paused, Completed, Failed, Cancelled }

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferControlAction { Accept, Reject, Pause, Resume, Cancel, Retry }

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskErrorCode {
    TaskDenied, TaskConflict, TaskNoSpace, TaskTooLarge,
    TaskOffline, TaskSourceChanged, TaskVerifyFailed, TaskUnsupported,
}
// 线协议对应：TASK_DENIED / TASK_CONFLICT / TASK_NO_SPACE / TASK_TOO_LARGE /
// TASK_OFFLINE / TASK_SOURCE_CHANGED / TASK_VERIFY_FAILED / TASK_UNSUPPORTED

#[derive(uniffi::Record, Clone, Debug)]
pub struct TransferSource {
    pub path: String,                   // 绝对本地文件路径；发送端只读该路径；不得是对端提供
    pub rel_name: Option<String>,       // 省略 = 文件名；过 util::path；冲突按 transfer.name_conflict_policy
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct CreateTransferTaskRequest {
    pub endpoint_id: String,
    pub sources: Vec<TransferSource>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct TransferTask {
    pub task_id: String,
    pub endpoint_id: String,
    pub direction: TransferDirection,
    pub state: TransferTaskState,
    pub reason: Option<String>,
    pub files_total: u32,
    pub files_done: u32,
    pub files_failed: u32,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub retry_count: u32,
    pub current_transfer_id: Option<String>,
    pub destination_root: Option<String>, // incoming 的接收时策略快照；outgoing 为 None
    pub created_ts_ms: i64,
    pub updated_ts_ms: i64,
    pub last_error_code: Option<TaskErrorCode>,
    pub last_error: Option<String>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct TransferTaskQuery {
    pub state: Option<TransferTaskState>,
    pub direction: Option<TransferDirection>,
    pub endpoint_id: Option<String>,
    pub after_cursor: Option<String>,   // 不透明 keyset 游标
    pub limit: Option<u32>,             // default 50，max 200
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct TransferTaskPage {
    pub tasks: Vec<TransferTask>,
    pub next_cursor: Option<String>,
}

// ───────────── 设备、信任与配对票据 ─────────────
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustState { PendingTrust, Trusted, Revoked }

#[derive(uniffi::Record, Clone, Debug)]
pub struct PeerAddrs {
    pub relay_url: Option<String>,
    pub direct_addrs: Vec<String>,      // ≤16，原样展示；仅连接提示
    pub observed_ms: i64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct PeerInfo {
    pub endpoint_id: String,
    pub device_name: String,
    pub trust_state: TrustState,
    pub share_to: bool,
    pub accept_from: bool,
    pub online: bool,
    pub session_epoch: u64,
    pub last_seen_ms: Option<i64>,
    pub last_addrs: Option<PeerAddrs>,
    pub pending_sas: Option<String>,    // 仅 PendingTrust 且当前有实时握手时；永不落盘
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct PeerQuery {
    pub include_revoked: bool,          // default false
    pub after_cursor: Option<String>,   // 不透明 keyset 游标
    pub limit: Option<u32>,             // default 50，max 200
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct PeerPage {
    pub peers: Vec<PeerInfo>,
    pub next_cursor: Option<String>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct PeerPolicyPatch {
    pub share_to: Option<bool>,
    pub accept_from: Option<bool>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct PairTicket {
    pub uri: String,
    pub endpoint_id: String,
    pub expires_ms: i64,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairImportState { Dialing, AlreadyTrusted, AlreadyPending, RePairingRevoked }

#[derive(uniffi::Record, Clone, Debug)]
pub struct PairImportOutcome {
    pub endpoint_id: String,
    pub expires_ms: i64,
    pub state: PairImportState,
}

// ───────────── 维护、GC、备份与身份 ─────────────
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcScope { Cache, History, Tombstones, Staging, All }

#[derive(uniffi::Record, Clone, Debug)]
pub struct GcScopeReport {
    pub scope: GcScope,
    pub elapsed_ms: u64,
    pub bytes_freed: u64,
    pub blobs_evicted: u32,
    pub blobs_deleted: u32,
    pub items_tombstoned: u32,
    pub tombstones_purged: u32,
    pub staging_files_removed: u32,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct GcReport {
    pub scopes: Vec<GcScopeReport>,
    pub elapsed_ms: u64,
    pub total_bytes_freed: u64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct ExportBackupRequest {
    pub destination_dir: String,        // 必须不存在或为空目录；成功后写入 manifest.json + state.db(+blobs/outboard)
    pub include_blobs: bool,
    pub passphrase: Option<String>,     // 推荐传入：以 Argon2id + XChaCha20-Poly1305 加密 state.db 与导出对象；None 为明文导出
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct BackupReceipt {
    pub destination_dir: String,
    pub files_written: u32,
    pub bytes_written: u64,
    pub blobs_included: u32,
    pub created_ms: i64,
    pub manifest_blake3_hex: String,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct RestoreBackupRequest {
    pub source_dir: String,
    pub passphrase: Option<String>,     // 目标备份加密时必填；不匹配返回 BackupInvalid
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct MaintenanceReceipt {
    pub profile_id: String,
    pub restart_required: bool,         // restore/import 成功时恒为 true
    pub message: Option<String>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct ExportIdentityRequest {
    pub destination_file: String,
    pub passphrase: String,             // 必须通过口令门槛；只用于本容器
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct IdentityBundleReceipt {
    pub destination_file: String,
    pub bytes_written: u64,
    pub blobs_included: u32,
    pub created_ms: i64,
    pub manifest_blake3_hex: String,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct ImportIdentityRequest {
    pub source_file: String,
    pub passphrase: String,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct RotatePasswordRequest {
    pub old_password: String,   // 必须校验；不得只用“当前已解锁会话”跳过
    pub new_password: String,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct RotatePasswordOutcome {
    pub account_key_epoch: u64,
    pub rewrapped_spaces: u32,
}
```

有限状态补充：

- `HistoryQuery`/`SearchQuery` 的 `from_ms`/`to_ms` 过滤 `sort_ts_ms`；`pinned_only` 只返回 live 且 pinned。查询永不返回 `is_deleted=1` 的条目。
- `HistoryPage.next_cursor` 的 keyset 是 `(sort_ts_ms, item_id)` 降序；后续请求必须携带上一次返回的 cursor，Core 不解释 cursor 为“offset”。
- `HistoryItem.representations` 必须完整返回该条目所有表示；每个条目受表示数（`capture.max_files_per_list ≤ 256`）、`rel_name` 长度与每表示字段预算约束，保证单条目 DTO 在 256 KiB 内。页字节预算由 Core 控制，若放入下一个条目会超限则提前结束并返回 `next_cursor`；不截断已返回条目的表示。
- `SearchPage.window_exhausted=true` 只表示“最近的候选窗口已取满”；不保证还有更多匹配，但 UI 不得声称已覆盖全部历史。
- `ensure_representation_ready` 的终态语义：`already_ready=true` 时调用方可直接转入 Ready/打开数据面租约；`false` 时 Core 必须为该 `fetch_id` 交付恰好一个 `RepresentationReady` 或 `FetchFailed`。为确保调用方先拿到 `fetch_id`，**该 fetch_id 的终态事件不得在对应 `ensure` 调用返回之前被派发**；Core 用内部时序屏障或"先回包、后启动/挂接投影"保证这一点。多个调用方请求同一表示时可共享底层传输，但各 `fetch_id` 的终态事件仍逐个独立交付并在其 ensure 返回之后派发。
- `TaskErrorCode` 的 DTO 名与 ADR-011 线协议错误码一一对应（见上方注释）；任务失败时 `TaskUpdated.state=Failed` 且 `error_code` 给出原因；入口校验错误走 `CoreError`。
- `PeerInfo.pending_sas` 只在当前内存 pending 握手存在时非空；`list_peers` 不得返回已过期 SAS；`PairImportOutcome.state` 用于 Shell 区分拨号、已信任、已 pending、Revoked 重新配对。
- `GcScope::History` 中的历史配额清理会生成全设备同步 tombstone；`GcScope::All` 包含 `History`。`GcScope::Cache` 只清 `remote_cache`，不得触碰 `local_source` 或 `staging/tasks/`。
- `BackupReceipt.manifest_blake3_hex` 是 `manifest.json` 字节的 BLAKE3；恢复时必须重新校验。
- `RotatePasswordRequest` 要求显式提供旧口令（Core 校验后重新派生 ARK）；不得因为 Core 已解锁就跳过旧口令验证。恢复式改密（旧口令遗忘）必须显式走 `CoreAuthMode::RecoverWithKey`，本次提供的新口令按创建期门槛校验。新口令门槛失败返回 `WeakPassword`；旧口令错误返回 `InvalidCredentials`。

### 4.5.5 强类型 `CoreEvent` 与交付语义

```rust
#[derive(uniffi::Record, Clone, Debug)]
pub struct CoreEventEnvelope {
    pub instance_id: u64,
    pub seq: u64,                       // 单实例单调递增；从 1 开始；跨重启不保证连续
    pub emitted_ms: i64,
    pub event: CoreEvent,
}

#[derive(uniffi::Enum, Clone, Debug)]
pub enum CoreEvent {
    PhaseChanged { phase: CorePhase, degraded_reasons: Vec<DegradedReason> },

    ItemAdded { item: HistoryItem },
    ItemUpdated { item: HistoryItem },
    ItemDeleted {
        item_id: String,
        tombstone_hlc_ts_ms: i64,
        tombstone_hlc_counter: u32,
    },

    RepresentationReady {
        fetch_id: String,
        item_id: String,
        rep_index: u32,
        blake3_hex: String,
        size_bytes: u64,
        durable: bool,
    },
    FetchProgress {
        fetch_id: String,
        item_id: String,
        rep_index: u32,
        blake3_hex: String,
        bytes_done: u64,
        total_bytes: u64,
    },
    FetchFailed {
        fetch_id: String,
        item_id: String,
        rep_index: u32,
        reason: FetchFailureReason,
        message: Option<String>,
    },

    PeerUpdated { peer: PeerInfo },
    PeerPresenceChanged {
        endpoint_id: String,
        online: bool,
        session_epoch: u64,
    },
    PendingPeerApproval {
        endpoint_id: String,
        device_name: String,
        sas: String,                    // 6 位数字；仅内存/实时展示
        expires_ms: i64,                // 当前 pending 握手的最晚审批时间
    },

    PolicyUpdated { policy: ProfilePolicy },
    SpacesUpdated { spaces: Vec<SpaceInfo> },
    SyncUpdated {
        space_id: String,
        peer_endpoint_id: String,
        state: SyncPeerState,
        last_sync_ms: i64,
    },

    TaskUpdated {
        task_id: String,
        endpoint_id: String,
        direction: TransferDirection,
        state: TransferTaskState,
        reason: Option<String>,
        files_total: u32,
        files_done: u32,
        files_failed: u32,
        bytes_total: u64,
        bytes_done: u64,
        retry_count: u32,
        error_code: Option<TaskErrorCode>,
        current_transfer_id: Option<String>,
    },
    TransferProgress {
        transfer_id: String,
        task_id: Option<String>,
        direction: Option<TransferDirection>,
        item_id: Option<String>,        // 剪贴板 Lazy Fetch 时非空
        rep_index: Option<u32>,
        bytes_done: u64,
        total_bytes: u64,
    },

    AccountKeyRotated { account_key_epoch: u64 },
    AccountPasswordRotated { endpoint_id: String }, // 已知 Trusted 对端因 account_key_epoch 不同且 OPAQUE 失败关闭连接时触发
    StreamGap { dropped_critical: u64 }, // 关键事件溢出；宿主必须对账/重新拉取
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchFailureReason { Offline, Timeout, Canceled, Denied, Storage, Protocol, Internal }

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPeerState { Idle, Exchanging, Error }

#[derive(uniffi::Record, Clone, Debug)]
pub struct SpaceInfo {
    pub space_id: String,
    pub name: String,
    pub space_epoch: u64,
    pub space_key_id_hex: String,       // 16-byte id 的 32 位小写 hex；非密钥材料
    pub created_ms: i64,
}
```

**交付通道与顺序**：

| 类别 | 事件 | 交付策略 |
|---|---|---|
| 关键 | `PhaseChanged`、`ItemAdded`、`ItemUpdated`、`ItemDeleted`、`RepresentationReady`、`FetchFailed`、`PeerUpdated`、`PeerPresenceChanged`、`PendingPeerApproval`、`PolicyUpdated`、`SpacesUpdated`、`TaskUpdated`、`AccountKeyRotated`、`AccountPasswordRotated`、`StreamGap` | 有界队列（`EVENT_CRITICAL_CAPACITY=4096`）；不得静默丢弃。事件泵按队列顺序交付；`seq` 在出泵时分配。若队列满导致未能入队，丢弃计数并置 gap 标志，事件泵在可发送时**立即插入** `StreamGap{dropped_critical}`；宿主收到 gap 必须重新拉取 `list_history`（或其增量）/`list_peers`/`list_transfer_tasks`/`get_policy` 以对账，不能仅等待后续事件。 |
| 可合并 | `FetchProgress`、`TransferProgress`、`SyncUpdated` | 按 `transfer_id`/`fetch_id`/`(space_id,peer_endpoint_id)` 只保留最新值；每 200 ms 最多交付一次；丢失仅影响 UI 平滑度。`TransferProgress` 仍可选带 task_id/direction（ADR-011）。 |
| 禁止 | 事件内携带大 `Vec<u8>`/Base64/文件内容 | 违反即 FFI 门禁红。 |

- 事件只在对应状态**已提交**后产生（DB 提交成功再发事件）；不得先发事件后回滚。`ItemAdded`/`ItemUpdated` 携带提交后的完整 `HistoryItem`；本地 or 远端来源一致（远端条目可能 `RepresentationState::Missing`）。三端外壳**必须直接使用**本表定义的权威事件名（如 `RepresentationReady`、`PhaseChanged`、`AccountPasswordRotated`），禁止另造别名；`AccountPasswordRotated { endpoint_id }` 表示某个已知 `Trusted` 对端在 `Hello`/`HelloAck` 交换了不同的 `account_key_epoch` 且 OPAQUE 失败，Shell 应向用户提示在对应设备更新账号口令（或用新口令在本机执行 `rotate_account_password`）。
- `PendingPeerApproval` 与 `PeerUpdated.pending_sas` 的 SAS 都只在实时 pending 握手存在时有效。`PendingPeerApproval` 自带过期时间（`PENDING_PEER_TRUST_TTL_MS = 120000`）；过期、拒绝、断开或撤销时必须清除 SAS 并停止审批窗口；`approve_peer` 过期后返回 `PeerNotPending`。
- 事件泵是**唯一**调用 `CoreEventSink` 的线程；它在 `CallbackGate` 读锁内调用宿主回调。宿主回调不得调用 Core；慢回调会阻塞后续事件（这是宿主责任），服务端不得在事件泵里做 SQL/网络等待。
- `StreamGap` 由事件泵直接合成，不经过会被丢弃的入队路径；它保证溢出不静默。`seq` 的跳跃也可作为辅证。宿主不能依赖 `seq` 连续作为唯一正确性手段。
- `TaskUpdated` 与 `TransferProgress` 的字段必须与 ADR-011 §5.5 一致：`TaskUpdated` 走关键通道；`TransferProgress` 带可选 `task_id`、`direction`，200 ms 节流。`FetchProgress` 用于剪贴板 Lazy Fetch，不携带 task_id。
- 事件载荷大小受 §4.5.8 约束；`get_policy` 与 `PolicyUpdated` 是同一 `ProfilePolicy` 快照；事件不得泄露 `AccountRootKey`、`SpaceKey`、恢复密钥或口令。

---

### 4.5.6 强类型 `CoreError` 全表

```rust
/// 稳定跨语言错误码：与 `CoreError` 变体 1:1 映射，供外壳执行确定性本地化文案查表（严禁解析英文错误文本）。
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoreErrorCode {
    InvalidArgument, CoreBusy, StoreBusy, QueryTimeout, ShuttingDown, Stopped,
    ProfileLocked, ProfileNotFound, ProfileAlreadyExists, DeviceKeyMissing, DeviceKeyInvalid,
    KeyStoreFailure, InvalidCredentials, WeakPassword, RecoveryKeyRequired, RecoveryKeyInvalid,
    CorruptData, Io, Internal, Unsupported, InvalidPairTicket, VersionIncompatible,
    Unauthenticated, PeerNotTrusted, PeerNotPending, PeerRevoked, PeerOffline,
    SasMismatch, PolicyDenied, NetworkUnavailable, ItemNotFound, RepresentationNotFound,
    BlobNotFound, BlobIncomplete, SoftLimitExceeded, TooLarge, IngestLeaseInvalid,
    FetchTimeout, FetchFailed, Canceled, DtoTooLarge, TaskNotFound,
    TaskStateConflict, TaskConflict, BackupInvalid, IdentityBundleInvalid, RestoreFailed,
    RestartRequired,
}

#[uniffi::export]
pub fn core_error_code(err: &CoreError) -> CoreErrorCode { /* 与 CoreError 变体 1:1 映射 */ }

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum CoreError {
    #[error("invalid argument {field}: {message}")]
    InvalidArgument { field: String, message: String },
    #[error("core busy: {subsystem}")]
    CoreBusy { subsystem: String, retry_after_ms: Option<u32> },
    #[error("store busy: {subsystem}")]
    StoreBusy { subsystem: String },
    #[error("query timeout: {operation}")]
    QueryTimeout { operation: String },
    #[error("core is shutting down")]
    ShuttingDown,
    #[error("core is stopped")]
    Stopped,
    #[error("profile locked: {profile_id}")]
    ProfileLocked { profile_id: String },
    #[error("profile not found: {profile_id}")]
    ProfileNotFound { profile_id: String },
    #[error("profile already exists: {profile_id}")]
    ProfileAlreadyExists { profile_id: String },
    #[error("device key missing for profile {profile_id}")]
    DeviceKeyMissing { profile_id: String },
    #[error("device key invalid: {reason}")]
    DeviceKeyInvalid { reason: String },
    #[error("key store failure while {operation}: {message}")]
    KeyStoreFailure { operation: String, message: String },
    #[error("invalid credentials: {reason}")]
    InvalidCredentials { reason: String },
    #[error("weak password: {reason}")]
    WeakPassword { reason: String },
    #[error("recovery key required")]
    RecoveryKeyRequired,
    #[error("recovery key invalid")]
    RecoveryKeyInvalid,
    #[error("corrupt data: {message}")]
    CorruptData { message: String },
    #[error("io error during {operation}: {message}")]
    Io { operation: String, path: Option<String>, message: String },
    #[error("internal error: {message}")]
    Internal { message: String },
    #[error("unsupported feature: {feature}")]
    Unsupported { feature: String },
    #[error("invalid pair ticket: {reason}")]
    InvalidPairTicket { reason: String },
    #[error("incompatible protocol version: supported {min_supported}..={max_supported}")]
    VersionIncompatible { min_supported: u32, max_supported: u32 },
    #[error("unauthenticated: {reason}")]
    Unauthenticated { reason: String },
    #[error("peer not trusted: {endpoint_id}")]
    PeerNotTrusted { endpoint_id: String },
    #[error("peer not pending: {endpoint_id}")]
    PeerNotPending { endpoint_id: String },
    #[error("peer revoked: {endpoint_id}")]
    PeerRevoked { endpoint_id: String },
    #[error("peer offline: {endpoint_id}")]
    PeerOffline { endpoint_id: String },
    #[error("SAS mismatch")]
    SasMismatch,
    #[error("policy denied for {key}: {reason}")]
    PolicyDenied { key: String, reason: String },
    #[error("network unavailable")]
    NetworkUnavailable,
    #[error("item not found: {item_id}")]
    ItemNotFound { item_id: String },
    #[error("representation not found: {item_id}#{rep_index}")]
    RepresentationNotFound { item_id: String, rep_index: u32 },
    #[error("blob not found: {blake3_hex}")]
    BlobNotFound { blake3_hex: String },
    #[error("blob incomplete: {blake3_hex}")]
    BlobIncomplete { blake3_hex: String },
    #[error("soft limit exceeded: {actual_bytes} > {limit_bytes}")]
    SoftLimitExceeded { limit_bytes: u64, actual_bytes: u64 },
    #[error("{limit_name} limit exceeded: {actual_bytes} > {limit_bytes}")]
    TooLarge { limit_name: String, limit_bytes: u64, actual_bytes: u64 },
    #[error("ingest lease invalid: {lease_id} ({reason})")]
    IngestLeaseInvalid { lease_id: u64, reason: String },
    #[error("fetch timeout for {item_id}#{rep_index}")]
    FetchTimeout { item_id: String, rep_index: u32 },
    #[error("fetch failed for {item_id}#{rep_index}: {message}")]
    FetchFailed { item_id: String, rep_index: u32, message: String },
    #[error("canceled")]
    Canceled,
    #[error("control DTO too large: {actual_bytes} > {limit_bytes}")]
    DtoTooLarge { limit_bytes: u64, actual_bytes: u64 },
    #[error("task not found: {task_id}")]
    TaskNotFound { task_id: String },
    #[error("task state conflict: {task_id} in {state} cannot {action}")]
    TaskStateConflict { task_id: String, state: String, action: String },
    #[error("task conflict: {task_id}")]
    TaskConflict { task_id: String },
    #[error("backup invalid: {reason}")]
    BackupInvalid { reason: String },
    #[error("identity bundle invalid: {reason}")]
    IdentityBundleInvalid { reason: String },
    #[error("restore failed: {reason}")]
    RestoreFailed { reason: String },
    #[error("operation requires restart: {operation}")]
    RestartRequired { operation: String },
}
```

| 变体 | 可重试 | 触发与行为 |
|---|---|---|
| `InvalidArgument` | 否 | 字段非法/缺省约束不满足（ID 格式、kind/表示约束、limit 越界、非法路径）。调用方修参数。 |
| `CoreBusy` | 是 | CPU 槽位/有限入口暂时占满；`retry_after_ms` 可给建议；不得忙等。 |
| `StoreBusy` | 是 | 写队列满或单条命令等待超限；调用方保留可重试意图，不得当成功。 |
| `QueryTimeout` | 是 | 只读池查询/写事务超过 deadline；无副作用地重试。 |
| `ShuttingDown` | 否 | 已在 Shutdown；用新 Core 或等待完成。 |
| `Stopped` | 否 | 已 Stopped（含 restore/import 后）；须由 Shell 新建 Core。 |
| `ProfileLocked` | 是（待释放） | 另一个 Core 持有 `.profile.lock`；不得绕过锁。 |
| `ProfileNotFound` | 否 | 现有 Profile 目录/DB 不存在；检查配置或创建。 |
| `ProfileAlreadyExists` | 否 | `CoreAuthMode::CreateProfile` 但目录已有 `.profile-ready`/DB；改用 `Unlock` 或新 id。 |
| `DeviceKeyMissing` | 否 | 现有 Profile 找不到密钥库 seed；禁止静默生成，走身份导入/恢复。 |
| `DeviceKeyInvalid` | 否 | seed 长度/格式错误。 |
| `KeyStoreFailure` | 视宿主 | OS 密钥库暂时失败/用户未授权；宿主可重试；Core 不降级保存。 |
| `InvalidCredentials` | 否 | `Unlock` 路径下账号 UID 或口令校验失败（不自动尝试恢复）；或 `rotate_account_password` 旧口令错误。 |
| `WeakPassword` | 否（改输入） | 创建/改密未过 12 字符 + 60-bit 粗估门槛。 |
| `RecoveryKeyRequired` | 否（改输入） | 创建 Profile 未提供恢复密钥。 |
| `RecoveryKeyInvalid` | 否 | 恢复密钥格式/校验失败。 |
| `CorruptData` | 否 | DB/日志/包裹/OpLog/Blob 校验失败；必须停止相关操作并报告，不得继续猜测。 |
| `Io` | 视原因 | 路径/权限/磁盘暂时失败；可重试但不得静默重试关键发布。 |
| `Internal` | 视原因 | 不变量破坏/不可预期错误；记录诊断，通常不可自动重试。 |
| `Unsupported` | 否 | 运行时不支持的特性；`feature` 指出。 |
| `InvalidPairTicket` | 否 | 票据编码/字段/时长/过期非法；整张拒绝。 |
| `VersionIncompatible` | 否 | 协议版本区间无交集；断开，非信任失败。 |
| `Unauthenticated` | 否 | OPAQUE/账号证明失败；计数并断开，不改信任。 |
| `PeerNotTrusted` | 否（等审批） | 对端非 Trusted（Unknown 或仅 Pending）时请求数据/任务。 |
| `PeerNotPending` | 否（重连） | 无实时 pending 会话或 SAS 过期；需重新握手。 |
| `PeerRevoked` | 否 | 对端已被撤销；除非用户显式重新配对，拒绝。 |
| `PeerOffline` | 是 | 无在线 Trusted 数据源；等上线/relay 后重试。 |
| `SasMismatch` | 否 | `approve_peer` 的 SAS 与当前 pending 不符；状态不变。 |
| `PolicyDenied` | 否（改策略/输入） | 采集关闭、共享方向关闭、路径/限额被策略拒绝。 |
| `NetworkUnavailable` | 是 | Endpoint 未就绪、无可用地址/Relay 或网络重建中；稍后重试。 |
| `ItemNotFound` | 否 | 条目不存在或已 tombstone；不得对 tombstone 做 pin/fetch/delete 之外的变更。 |
| `RepresentationNotFound` | 否 | `rep_index` 不在该条目。 |
| `BlobNotFound` | 否（等元数据） | 本地无 Blob 行/内容；应走 `ensure_representation_ready`。 |
| `BlobIncomplete` | 是（可拉取） | Blob 为 partial/missing；数据面拒绝创建只读租约。 |
| `SoftLimitExceeded` | 否（需确认） | 超过软限额且 `acknowledge_over_soft=false`；确认后可重试。 |
| `TooLarge` | 否 | 超过硬限额/文件数/总字节/帧上限；必须拒绝。 |
| `IngestLeaseInvalid` | 否（重新摄入） | 数据面租约未知、过期、类型不符或已消费；需重新 ingest。 |
| `FetchTimeout` | 是 | 保留给同步入口/内部路径的超时映射；Lazy Fetch 一旦返回 `fetch_id`，超时由带该 id 的 `FetchFailed{Timeout}` 终态事件交付；保留已验组可续。 |
| `FetchFailed` | 视原因 | 同步入口/内部路径的失败映射；Lazy Fetch 接受后的无源/被拒/协议/校验/存储失败由带 `fetch_id` 的终态事件交付；`message` 指明；可重新 ensure。 |
| `Canceled` | 否 | 被 `cancel_fetch`/删除/关机取消；保留暂存。 |
| `DtoTooLarge` | 否（缩小输入） | 单次控制面 DTO 超过预算；调用方缩小查询/请求。 |
| `TaskNotFound` | 否 | 任务 id 不存在。 |
| `TaskStateConflict` | 否（刷新状态） | 当前状态不允许该动作（例如 Completed 再 Pause）；用事件/查询刷新。 |
| `TaskConflict` | 否 | task_id 已存在且内容不同/重复 offer 冲突；幂等重复返回现有结果。 |
| `BackupInvalid` | 否 | 备份目录/清单/哈希/格式不合法；不覆盖当前 Profile。 |
| `IdentityBundleInvalid` | 否 | 容器头/口令/认证标签/TAR 路径/清单/DeviceKey 校验失败。 |
| `RestoreFailed` | 视阶段 | 已完成校验但在替换阶段失败；必须报告并保留可恢复的旧/新目录；需要重新启动维护。 |
| `RestartRequired` | 否 | 某操作要求重建 Core（例如需要更换网络配置）；按提示重启。 |

> 错误分类只表达**入口**，Core 自身产生的错误描述文本恒为**中性技术英文**（仅供诊断日志）；外壳必须通过强类型 `CoreError` 变体或 `core_error_code(&err) -> CoreErrorCode` 进行多语言本地化展示，严禁字符串解析或正则匹配 Core 英文报错消息。任务执行失败走 `TaskUpdated` + `TaskErrorCode`；后台同步失败走 `SyncUpdated`/日志/健康；不要在 `TaskUpdated` 里塞 `CoreError`，也不要把内部错误码字符串拼进 `CoreError`。

### 4.5.7 生命周期、关闭与健康 DTO

```rust
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CorePhase { Starting, Running, Degraded, ShuttingDown, Stopped }

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DegradedReason {
    NetworkEndpoint, NetworkTransport, Mdns, Relay, Store, BlobStorage, BlobVerify,
    KeyStore, Callback, LogSink, Sync, TaskScheduler, Backup,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownPhase { Seal, Quiet, Quiesce, DrainWrites, CloseStorage, FinalSilence }

#[derive(uniffi::Record, Clone, Debug)]
pub struct ShutdownPhaseReport {
    pub phase: ShutdownPhase,
    pub elapsed_ms: u64,
    pub timed_out: bool,
    pub stragglers: Vec<String>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct ShutdownReport {
    pub phases: Vec<ShutdownPhaseReport>,
    pub total_ms: u64,
    pub callbacks_closed: bool,
    pub profile_lock_released: bool,
    pub outstanding_leases: u32,
    pub stragglers: Vec<String>,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct StoreHealth {
    pub reliable_depth: u32,
    pub retryable_depth: u32,
    pub maintenance_depth: u32,
    pub in_flight_writes: u32,
    pub dropped_commands: u64,          // Reliable/Retryable 未能入队的累计（有界计数）
    pub dropped_maintenance: u64,
    pub read_pool_size: u32,
    pub read_pool_in_use: u32,
    pub last_write_ms: i64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct NetworkHealth {
    pub endpoint_ready: bool,
    pub mdns_active: bool,
    pub relay_connected: bool,
    pub trusted_online_peers: u32,
    pub pending_trust_peers: u32,
    pub active_sessions: u32,
    pub active_data_streams: u32,
    pub bytes_sent: u64,                // 自本 Profile 进程启动累计；仅轻量原子计数
    pub bytes_received: u64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct CacheHealth {
    pub remote_cache_bytes: u64,        // 完整 remote_cache 物理字节（LRU 约束对象）
    pub local_source_bytes: u64,        // 完整 local_source 物理字节（不参与容量驱逐）
    pub max_bytes: u64,                 // 当前 cache.max_bytes 的内存镜像
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct TransferHealth {
    pub active_transfers: u32,
    pub active_streams: u32,
    pub interactive_transfers: u32,
    pub queued_task_files: u32,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct TaskHealth {
    pub queued: u32, pub running: u32, pub paused: u32,
    pub completed: u32, pub failed: u32, pub cancelled: u32,
    pub active_task_files: u32,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct EventHealth {
    pub last_seq: u64,
    pub critical_depth: u32,
    pub coalesced_pending: u32,
    pub dropped_critical: u64,
    pub stream_gap: bool,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct CallbackHealth {
    pub active: bool,
    pub event_in_flight: u32,
    pub log_in_flight: u32,
    pub key_store_in_flight: u32,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct LogHealth {
    pub queued_records: u32,
    pub dropped_records: u64,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct CpuHealth {
    pub units: u32,
    pub in_use: u32,
    pub waiting: u32,
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct HealthSnapshot {
    pub instance_id: u64,
    pub profile_id: String,
    pub core_version: String,           // 编译期版本，如 "1.0.0"
    pub protocol_min_version: u32,
    pub protocol_max_version: u32,
    pub schema_version: u32,            // state.db 的 schema 版本（当前 1）
    pub phase: CorePhase,
    pub degraded_reasons: Vec<DegradedReason>,
    pub store: StoreHealth,
    pub network: NetworkHealth,
    pub cache: CacheHealth,
    pub transfer: TransferHealth,
    pub tasks: TaskHealth,
    pub events: EventHealth,
    pub callbacks: CallbackHealth,
    pub logs: LogHealth,
    pub cpu: CpuHealth,
    pub shutdown_phase: Option<ShutdownPhase>,
    pub started_ms: i64,
    pub uptime_ms: u64,
}
```

- `HealthSnapshot` 的跨字段观测**不保证**来自同一时刻；其价值是零阻塞、可随时调用。需要一致性时使用查询 API。
- `store.dropped_commands` 只统计未能入队/未得到执行机会的 Reliable/Retryable 写（必须可重试）；维护类丢弃只进 `dropped_maintenance`。所有深度都是瞬时值。
- `callbacks.active` 在阶段 6 之前为 `true`；`event_in_flight`/`log_in_flight`/`key_store_in_flight` 由回调闸门原子维护。`stopped` 后应回到 0。
- `started_ms` 为本地 `new` 完成时刻；`uptime_ms` 为 `now_ms - started_ms`（Stopped 后保持最后值）。
- `ShutdownReport` 的 `stragglers` 是阶段未按时退出的执行体/任务名；`callbacks_closed` 只有在验证无 in-flight 回调并在 gate 关闭后为 `true`；`profile_lock_released` 只有实际释放锁后为 `true`。超时不得伪报成功。

### 4.5.8 DTO 预算、回调契约与维护容器格式

**DTO 预算与零大载荷**：

- 控制面记录/枚举/错误中**禁止**出现 `Vec<u8>` 与 Base64 正文；`Vec<u8>` 仅允许出现在 `KeyStoreProvider` 的 32-byte DeviceKey 回调（以及 `LogRecord.fields_json` 的 JSON 文本中，非字节数组）。哈希、端点、空间 key id、路径全部用文本/固定小结构。
- 单次 Uniffi 调用/事件的 DTO 编码估算必须 ≤256 KiB。`list_history`/`search_history`/`list_transfer_tasks`/`list_peers` 采用“按条累加预算，超限即提前结束并返回游标”的策略；单个条目/表示有上限，保证不会出现无法返回的单条超限。超限输入（例如一次提交 256 个超长文件名的 FileList 元数据）应在构造前按 `TooLarge`/`DtoTooLarge` 拒绝，不得先分配再失败。
- 分页上限：历史/搜索/设备/任务默认 50、最大 200；`search.candidate_window` 500..5000；`HistoryItem` 的表示数与 `rel_name` 长度受策略上限约束（§4.10）。
- C 数据面（§4.6）不走 UniFFI DTO，不占这 256 KiB；它有自己的定长 C 结构与租约表。

**回调 / 并发 / 取消契约**：

- `CoreEventSink`、`LogSinkCallback`、`KeyStoreProvider` 的实现必须 `Send + Sync` 且线程安全；Core 可能在任意内部线程调用它们（事件与日志各在一个 Core 线程；KeyStore 在启动/维护边界）。
- 回调实现必须**不重入** Core、不阻塞、不执行长 IO；`CoreEventSink` 内不得调用 `CoreClient` 的 async/sync 方法，也不得调用 `shutdown`。违反这一契约导致 `shutdown` 阶段 6 不能取得 gate 写锁时，Core 会按 §4.4.7 在阶段 6 报告 `timed_out=true` 且 `stragglers` 含 `callback_gate`，且不提前释放引用。
- 宿主界面更新必须自己 marshal 到 UI 线程；Core 不保证回调线程是平台 UI 线程，也不保证同一回调跨平台有相同线程。
- `health_snapshot`、`get_policy`、`on_host_signal`、`cancel_fetch` 不等待写线程/网络；其余 async 方法等待受预算约束的命令/读池/传输。任何公开方法不得在 UI 线程上阻塞；`new`/`shutdown` 是仅有的同步长入口，Shell 必须移出 UI 线程。
- 取消/丢弃 future 不等于回滚（§4.5.1）；核心命令一旦提交即生效；传输取消走显式 API。
- `KeyStoreProvider` 回调异常（返回 `CoreError`）必须被当作宿主 I/O 失败：创建 Profile 时失败则回滚新建密钥；读取失败不得生成新身份；`delete_device_key` 失败时不能谎报已删除。

**备份目录格式（`export_data_backup` / `restore_data_backup`）**：

```text
<backup_dir>/
├── manifest.json
├── state.db                    # SQLite Online Backup API 得到的一致快照，保留 rowid
├── blobs/<xx>/<blake3_hex>     # 当 include_blobs=true 且快照引用且文件存在
└── outboard/<xx>/<blake3_hex>.obao  # 随 blobs 导出（存在则导出）
```

`manifest.json` 是 UTF-8 JSON（格式化 JSON 允许，不需要确定性），至少包含：

```json
{
  "format": "cb-backup",
  "version": 1,
  "created_ms": 1760000000000,
  "profile_id": "…",
  "account_uid": "…",
  "schema_version": 1,
  "include_blobs": true,
  "encrypted": true,
  "kdf": {"alg": "argon2id-v0x13", "m_kib": 65536, "t": 3, "p": 1, "salt_hex": "…"},
  "state_db": {"size_bytes": 0, "blake3_hex": "…"},
  "files": [{"path": "blobs/ab/ab…", "size_bytes": 0, "blake3_hex": "…"}]
}
```

- 一致性：`export_data_backup` 先用只读连接开启 SQLite 只读事务，通过 Online Backup API 生成 `state.db` 快照；快照的 `blobs`/`item_representations` 是拷贝依据。需要拷贝的 Blob 必须获取读租约/备份 pin，防止与 GC 竞态；拷贝时逐文件校验 BLAKE3。备份过程中发生删除时，以快照引用集为准；若文件无法读取则整个导出失败并清理半成品，不发布不可用备份。
- 范围：包含 `state.db`（所有当前表/策略/信任/OpLog/watermarks/任务行/包装密钥）、全部 live 条目（含 tombstone 行）与（可选）Blob/Outboard；**不包含** DeviceKey、日志、`staging/`、`previews/`、`exports/`、`.profile.lock`。包含 `state.db` 意味着备份包含 `spaces.wrapped_by_account` 与 `wrapped_by_recovery`；恢复仍需当前账号口令/恢复密钥解开（见下）。
- 导出是可在线进行的：不清空缓存、不请求用户停机。写队列的不可变快照与 Blob 拷贝并行；不阻塞 UI 查询（只占用一个读连接）。
- 恢复校验（替换前，必须全部通过）：目录/manifest 存在且格式/版本正确；若 `encrypted == true` 必须提供有效 `passphrase` 并在解密后校验每文件明文 BLAKE3；`state.db` 可打开、`user_version==1`、`PRAGMA quick_check` 通过；manifest 中每个文件的 size/BLAKE3 一致；blob 路径经 `util::path` 且全在备份根内；当前 Profile 的 `account_uid` 与 manifest 一致且当前 ARK/恢复密钥能解开导入 `spaces` 的包裹。任一失败 → `BackupInvalid`，**不进入停机/替换**。
- 恢复流程：校验通过后执行 §4.4.7 的 1–5 阶段（保留 `.profile.lock`），把当前 Profile 的 `state.db`/`blobs`/`outboard` 移到同一目录的临时旧副本，把校验后的备份校验/复制为新的 `state.db`/`blobs`/`outboard`，执行阶段 6（关回调/释放锁）；若替换失败，逆序恢复旧目录并返回 `RestoreFailed`（可能已停机，报告须说明 restart_required）。成功后返回 `MaintenanceReceipt{restart_required:true}`；由 Shell 重建 Core。恢复后启动对账会自动把任务 Running 归一为 `Queued{app_restart}`，并校验 Blob/Outboard。
- Blob 恢复后若 `include_blobs=false`：只恢复元数据，`blobs.state` 由启动/恢复对账标为 `missing` 并可按策略重拉。`local_source` 缺少文件时不会凭空重建。
- **可选口令加密与风险提示**：当传入 `ExportBackupRequest.passphrase = Some(p)` 时，`p` 按 §4.3.3 规范化并经 Argon2id（`m=64 MiB, t=3, p=1`，每备份随机 32B 盐）派生 32 字节密钥，以 XChaCha20-Poly1305（AAD 绑定文件名与相对路径）加密备份目录内的 `state.db` 与导出文件，不依赖账号口令也不含 `DeviceKey`。当 `passphrase = None` 时导出为本地明文备份（`encrypted=false`），Shell **必须在导出前向用户展示明确的高风险提示**。

**身份迁移包（`export_identity_bundle` / `import_identity_bundle`）**：

- 目的：把 **DeviceKey + Profile 数据**迁移到新设备，恢复后保持原 `EndpointId` 与信任关系；不包含日志/暂存/派生缓存。始终加密；口令使用口令门槛，独立于账号口令。
- 容器格式 `CBID`（单文件，流式）：

```text
header =
  "CBID"                                  // magic, 4 bytes
  || version: u32be (=1)
  || kdf: u8 (=1: Argon2id)
  || m: u32be (=65536) || t: u32be (=3) || p: u32be (=1)
  || salt[32]                             // CSPRNG，每次导出随机
  || nonce_prefix[16]                     // CSPRNG
  || chunk_size: u32be (=1048576)

frame =
  flags: u8 (0=data, 1=final)
  || ciphertext_len: u32be
  || ciphertext[0..ciphertext_len]        // 明文帧 + 16-byte tag
```

- 密钥：`key = Argon2id(passphrase_nfkc, salt, m=64 MiB, t=3, p=1, out=32)`（与 ARK 参数一致但**独立盐/独立用途**；不要把账号口令当导出 passphrase）。每个 data/final frame 的 nonce = `nonce_prefix[16] || u64be(frame_index)`；AAD = `header_bytes || u64be(frame_index) || flags`。`frame_index` 从 0 单调递增；`plaintext_len = ciphertext_len - 16`。final frame 的 plaintext 长度为 0，ciphertext_len 必须为 16；丢失/重排/截断/换序都因 AEAD/索引失败。
- 解密后的明文是一个规范 TAR（ustar，仅 regular file 条目），顶层为 `manifest.json`、`device_key.bin`、`profile/state.db`、`profile/blobs/...`、`profile/outboard/...`；不得含绝对路径、`..`、符号链接或硬链接。`device_key.bin` 为 32-byte seed；`manifest.json` 记录 `format:"cb-identity"`、`profile_id`、`account_uid`、`endpoint_id`（与 seed 公钥一致）、`schema_version`、Blob 列表与哈希。
- 导出：需要当前内存 DeviceKey；用 `KeyStoreProvider` 不是必需（内存已有）；把 profile 数据做一致快照后加密写入临时文件 → `fsync` → 原子 rename。导出期间暂停 Blob 物理删除（与备份相同的 pin 机制）；不阻塞读取。
- 导入：先校验容器头/口令/全部 AEAD 帧/TAR 路径/清单/DeviceKey 公钥；**必须**当前 Profile 的 `account_uid` 与导入清单一致，且当前 ARK 或恢复密钥能解开导入 `spaces` 的包裹（否则 `IdentityBundleInvalid`，不改 DeviceKey）。校验通过后：执行 §4.4.7 的 1–5 阶段，替换数据，调用 `store_device_key(current_profile_id, imported_seed)`；若该回调失败，回滚数据并保留旧 DeviceKey，返回 `KeyStoreFailure`；成功后执行阶段 6、返回 `restart_required:true`。导入后新 Core 使用完整导入数据与导入 DeviceKey；Host 需重建 Core（`instance_id` 重新分配）。
- 身份包口令错误、篡改、截断或 KDF 参数异常均返回 `IdentityBundleInvalid`；不得尝试“跳过损坏帧”。导出/导入都不得把 DeviceKey 明文写入普通临时文件（临时文件本身也是加密容器）。
- 身份包中的 `profile_id` 仅作记录；导入时使用当前目标 Profile 的目录与 keystore namespace。`endpoint_id` 在导入后必须与导入 DeviceKey 的公钥一致；不一致即拒绝。

**维护型操作的生命周期**：

- `restore_data_backup` / `import_identity_bundle` 是“停机 + 替换”操作；成功返回后当前对象不可再用于业务调用（`Stopped`）。Shell 必须在调用期间阻止用户发起新操作，并在返回后重建 Core。
- 两个操作都必须在替换前完成全部校验；校验失败时不得先停机。校验通过但替换/密钥库写入失败时必须按上述回滚并如实返回错误；不能只清理一半。
- 破坏性操作需要 Shell 的用户确认 UI；Core 不再提供第二层“确认令牌”；安全边界靠权限与调用方约束。备份/身份包的路径由 Shell 选择，Core 校验路径安全并拒绝覆盖非空目标（数据备份）或符号链接目标。

---

## 4.6 零拷贝数据面、回调静默闸门与独立日志层

### 4.6.1 为什么存在数据面

剪贴板的大图/大文本/文件列表与任务文件不得经 UniFFI DTO、JSON 或 Base64 跨语言。`cb_core_ffi` 额外暴露**唯一一组** 5 个 C 数据面原语，处理“原始字节/本地路径/只读租约”三件事：

```text
本机复制（控件 → Core）
  宿主工作线程：cb_data_ingest_bytes / cb_data_ingest_file
        →  { lease_id, blake3[32], size_bytes, durable }
  宿主：CoreClient.ingest_clipboard_meta({ representations: [{blake3, lease_id, mime, rel_name, ...}] })
        →  事务提交、消费租约、发 ItemAdded
粘贴/读取（Core → 控件）
CoreClient.ensure_representation_ready → FetchHandle{fetch_id,already_ready,blake3,size}
终态事件：RepresentationReady{fetch_id,...} / FetchFailed{fetch_id,...}
宿主：cb_data_open_blob_path(instance_id, blake3) → { lease_id, path, size }
  宿主：交给系统剪贴板/文件选择器，或在租约内 cb_data_read_slice 零拷贝读取
  宿主：cb_data_release_lease(instance_id, lease_id)
```

- 数据面**不承载控制语义**：不创建条目/任务、不进行用户确认、不做 policy 决定；它只做流式 BLAKE3 + 落盘、读租约与内存映射。控制面通过 `ingest_lease_id` 把“摄入结果”与条目提交关联。
- 数据面不经过 JSON/Base64；网络 Blob 传输由 §4.9 的统一传输引擎处理，也不在这里。
- 数据面函数是**同步**的：`ingest_*` 对大对象可能长时间占用调用线程，宿主必须从非 UI 工作线程调用；`open/read_slice/release` 是短操作但也可从工作线程调用。严禁在 Core 回调（`CoreEventSink`/`LogSinkCallback`/`KeyStoreProvider`）中调用它们。
- 数据面寻址使用 `CoreConfig.instance_id`（不是对象指针、不是 profile 路径）。`CoreClient::new` 成功后该 `instance_id` 注册到 `cb_core_ffi::data` 的进程内注册表；`shutdown` 阶段 6 注销。注册表在宿主进程内保存 `Arc` 级所有权，防止对象指针被回收后复用。
- `cb_core_ffi` 仅导出这一个数据面头文件；控制面符号由 UniFFI 生成；两者的符号集必须和 §4.2.5 一致。

### 4.6.2 C ABI 精确签名（唯一头文件 `cb_data.h`）

```c
#ifndef CB_DATA_H
#define CB_DATA_H

#include <stdint.h>

#define CB_DATA_ABI_VERSION 1u
#define CB_DATA_MAX_SLICE_MAP_BYTES (2ull * 1024ull * 1024ull * 1024ull)
#define CB_DATA_MAX_INGEST_BYTES    (64ull * 1024ull * 1024ull * 1024ull)
#define CB_DATA_MAX_PATH_BYTES      32768ull

/* cb_data_open_blob_path flags */
#define CB_DATA_OPEN_DEFAULT        0u
#define CB_DATA_OPEN_PREVIEW        0x00000001u /* 按 preview_thumb_hash 只读打开 previews/<xx>/<hash>.webp 派生缩略图 */

typedef int32_t CbDataStatus;
#define CB_DATA_OK                      0
#define CB_DATA_E_INVALID_ARGUMENT      1
#define CB_DATA_E_INVALID_INSTANCE      2
#define CB_DATA_E_NOT_READY             3
#define CB_DATA_E_NOT_FOUND             4
#define CB_DATA_E_SHUTDOWN              5
#define CB_DATA_E_BUSY                  6
#define CB_DATA_E_TOO_LARGE             7
#define CB_DATA_E_INVALID_LEASE         8
#define CB_DATA_E_IO                    9
#define CB_DATA_E_INTERNAL              10
#define CB_DATA_E_UNSUPPORTED           11
#define CB_DATA_E_SLICE_TOO_LARGE       12

typedef struct CbBlobReceipt {
    uint64_t lease_id;          /* 摄入租约；仅当返回 CB_DATA_OK 时有效 */
    uint8_t  blake3[32];        /* 32-byte BLAKE3 Root Hash（原始字节，不是 hex） */
    uint64_t size_bytes;
    uint8_t  durable;           /* 1 = 已 fsync；0 = 完成提交但 fsync 在后台 */
    uint8_t  reserved[7];       /* 必须为 0 */
} CbBlobReceipt;

typedef struct CbBlobLease {
    uint64_t lease_id;
    const char *path_utf8;      /* UTF-8 本地路径；在 release 前有效；NUL 结尾，path_len 不含 NUL */
    uint64_t path_len;
    uint64_t size_bytes;
    uint32_t flags;             /* 保留；当前恒 0 */
    uint32_t reserved;          /* 保留；当前恒 0 */
} CbBlobLease;

typedef struct CbSlice {
    const uint8_t *ptr;         /* 由 Core 持有；在对应 lease 释放前有效；只读 */
    uint64_t len;
} CbSlice;

/* ingest_* / read_slice 的 flags 当前必须为 0；open_blob_path 只允许 CB_DATA_OPEN_DEFAULT 或 CB_DATA_OPEN_PREVIEW。out 不可为 NULL。 */

int32_t cb_data_ingest_bytes(
    uint64_t instance_id,
    const uint8_t *data,        /* len=0 时可为 NULL；调用期间必须保持有效 */
    uint64_t len,
    uint32_t flags,
    CbBlobReceipt *out);

int32_t cb_data_ingest_file(
    uint64_t instance_id,
    const char *path_utf8,      /* 绝对路径；path_len 字节；不要求 NUL 结尾 */
    uint64_t path_len,
    uint32_t flags,
    CbBlobReceipt *out);

int32_t cb_data_open_blob_path(
    uint64_t instance_id,
    const uint8_t *blake3,      /* 32-byte 原始 Root Hash */
    uint32_t flags,
    CbBlobLease *out);

int32_t cb_data_read_slice(
    uint64_t instance_id,
    uint64_t lease_id,          /* 必须来自 cb_data_open_blob_path */
    uint64_t offset,
    uint64_t len,
    CbSlice *out);

int32_t cb_data_release_lease(
    uint64_t instance_id,
    uint64_t lease_id);         /* 幂等；无效/已释放的 lease 返回 CB_DATA_OK */

#endif /* CB_DATA_H */
```

**函数行为与边界**：

| 函数 | 行为 | 关键边界/错误 |
|---|---|---|
| `cb_data_ingest_bytes` | 同步流式读取宿主缓冲区，一遍计算 BLAKE3 root 与（>16 KiB 时）生成 Outboard，原子落 CAS；为结果建立 `IngestReservation` 租约；若内容已存在则去重并提升/保留 `local_source`；不创建条目。 | `data==NULL && len>0`、`out==NULL`、`flags!=0`、`len>CB_DATA_MAX_INGEST_BYTES` → `INVALID_ARGUMENT/TOO_LARGE`；实例未注册/已 Shutdown → `INVALID_INSTANCE/SHUTDOWN`；租约上限满 → `BUSY`；盘满/IO → `IO`。`len==0` 允许（空文件，落零字节对象）。 |
| `cb_data_ingest_file` | 对本地常规文件做同一流水线；打开一次文件句柄后读取（不按路径二次打开，避免 TOCTOU）；自动用 CPU 槽位处理大文件。 | 路径非绝对/非 UTF-8/过长/目录/非普通文件 → `INVALID_ARGUMENT`；文件变化导致读取大小与最终大小不同不是错误（以实际读到的字节为准）；无法打开/读错 → `IO`。 |
| `cb_data_open_blob_path` | 默认（`flags=0`）验证实例、Blob 行与内容完整/已通过启动校验、未被标删；若置位 `CB_DATA_OPEN_PREVIEW`，则按 32B 哈希只读打开 `previews/<xx>/<hash>.webp` 派生缩略图。创建 `BlobRead` 租约并返回只读本地路径、大小与租约；Core 以共享读方式持有/映射该文件，不获取排他锁。 | Blob/缩略图不存在 → `NOT_FOUND`；非预期的 `flags` → `INVALID_ARGUMENT`；`state!=complete`、`pending_gc=1`、启动验证未通过、租约上限 → `NOT_READY/BUSY`；读租约不校验控制面 Trust（这是本地读取）。 |
| `cb_data_read_slice` | 在 `BlobRead` 租约内返回 `[offset, offset+len)` 的只读零拷贝指针（内存映射或等价只读视图）；不复制。 | 非 `open_blob_path` 租约 → `INVALID_LEASE`；`offset+len>size` 或 `len==0+越界` → `INVALID_ARGUMENT`；整体映射超过 `CB_DATA_MAX_SLICE_MAP_BYTES` 或平台不支持 → `SLICE_TOO_LARGE/UNSUPPORTED`（改用路径）；文件被外部删除/IO → `IO`。 |
| `cb_data_release_lease` | 释放 `BlobRead` 或 `IngestReservation`；取消映射、允许 GC 继续；幂等。 | 实例不存在 → `INVALID_INSTANCE`；Shutdown/Stopped → `SHUTDOWN`；未知 lease 在运行中返回 `CB_DATA_OK`。 |

**数据面内存与生命周期规则**：

1. **租约两类**：
   - `BlobRead`：由 `open_blob_path` 创建。只要租约存在，Core 不得删除/驱逐/改写该 Blob；`evict_item_local_cache`、LRU、`pending_gc` 清理都必须跳过并在结果/健康中计数。租约释放后，GC 可在后续命令中清理。
   - `IngestReservation`：由 `ingest_*` 创建。`lease_id` 只能由同一个 `instance_id` 的 `ingest_clipboard_meta` 消费；消费时把预约转为真实 `ref_count`。未消费的预约在 `INGEST_LEASE_TTL_MS` 后失效并由维护 GC 回收；`cb_data_release_lease` 提前取消。租约只存在于进程内存，崩溃即失效；启动对账按普通孤儿 Blob 处理。
2. `lease_id` 在每个 `instance_id` 内单调分配且永不复用（包括释放后）；`0` 无效；`u64` 耗尽视为致命内部错误。租约表容量：读租约 `MAX_READ_LEASES = 1024`、摄入预约 `MAX_INGEST_RESERVATIONS = 256`，满返回 `CB_DATA_E_BUSY`；不得无界增长。
3. `CbBlobReceipt.blake3` 是原始 32 字节；转文本时使用小写 hex（§4.0.3）。`CbBlobReceipt.size_bytes` 是实际读入/落盘字节数；`durable` 遵循 §4.7.7 的 fsync 策略（≤8 MiB 同步落盘；大对象为 0、后台补齐）。`durable=0` 不影响本进程使用，只影响崩溃后启动验证。
4. `CbBlobLease.path_utf8` 与 `CbSlice.ptr` 的生命周期均到 `cb_data_release_lease` 为止；宿主不得缓存、释放、写入或映射写视图。宿主若需要在释放后继续使用，必须自行复制字节或用系统 API 持有自己的文件句柄；安全地使用文件句柄由宿主负责（Core 的租约只防 GC，不替代宿主对系统剪贴板延迟渲染的生命周期管理）。
5. 对相同 `blake3` 的并发读租约可存在多个；对相同 `blake3` 的写入/替换由 Core 的 per-hash 文件门（§4.7.5）串行化；读租约使文件门拒绝删除，从而避免“读了一半被 GC 删/改名”。Core 的只读打开/映射在 Windows 上必须使用共享读、共享删除方式，不排除杀毒软件扫描；禁止独占锁。
6. 所有 `cb_data_*` 返回值都是状态码；不得跨 `extern "C"` unwind。内部 panic 被 `catch_unwind` 捕获为 `CB_DATA_E_INTERNAL`，不得让宿主进程 abort。任何指针入参在调用期间必须有效；Core 不接管宿主缓冲区的所有权。
7. 数据面函数不触发宿主回调（不写事件/日志回调），只通过内部日志/健康计数；因此不受 `CallbackGate` 的读锁影响，但受 Shutdown/实例注册表状态影响。需要作为对外事件的结果由控制面方法（如 `ingest_clipboard_meta`）发出。
8. **`data_plane_in_flight` 有界关闭屏障**：注册表为每个 `instance_id` 维护原子 `data_plane_in_flight` 计数器（进入任何 `cb_data_*` 时检查未处于 `ShuttingDown` 后自增，退出前 RAII 自减）；`shutdown()` 阶段 1 `Seal` 立即置封锁态令新调用返回 `CB_DATA_E_SHUTDOWN`，阶段 2 `Quiet` 等待 `data_plane_in_flight` 归零后才进入阶段 5 注销实例与撤销租约，确保注销阶段无悬空指针或并发读竞争。
9. **租约超时常量**：`READY_PIN_TTL_MS = 30_000`（30 秒，覆盖“收到 `RepresentationReady` / `already_ready=true` → 打开 `cb_data_open_blob_path` 读租约”窗口）；`INGEST_LEASE_TTL_MS = 300_000`（300 秒，覆盖“数据面摄入 → 用户软限额确认 → `ingest_clipboard_meta` 消费”窗口）。

**数据面与控制面的原子衔接**：

- `ingest_clipboard_meta` 必须在同一写事务中验证并消费每个 `ingest_lease_id`：租约未知/过期/已被消费/类型不是 `IngestReservation` → 整单失败（`IngestLeaseInvalid`），不产生部分条目；成功则从这些 hash 的预约转为引用，并清零预约。失败后宿主可 `release` 仍未消费的租约（或等 TTL）；不得用过期渲染损坏条目。
- `RepresentationReady` 终态产生/交付时，Core 对该表示设置 `READY_PIN_TTL_MS=30 s` 的内存 pin（上限受控），期间不 LRU/不清理该 Blob；宿主必须在窗口内打开租约。`already_ready=true` 的 `FetchHandle` 也建立同一 pin。`READY_PIN` 不是持久租约、不阻止显式 `delete_item`；若条目被删除/TTL 过期，打开可返回 `NOT_READY`，宿主应重新 ensure。`ensure` 调用本身不等待传输，因此不再以“ensure 返回”作为 pin 起点。
- `ingest_*` 必须先将 Blob 行与文件写入（可恢复）再返回；`ingest_clipboard_meta` 的提交须检查 Blob 行仍在且文件存在/处于验证中；若期间被外部清理，返回 `IngestLeaseInvalid`（不会“成功创建引用但不存在的 Blob”）。
- 数据面与控制面的 DTO 字段都只使用 `blake3_hex` + `lease_id` 的关联；不得把源缓冲区/字典/临时文件路径放入控制面 DTO。`ingest_clipboard_meta` 的 DTO 大小仍受 §4.5.8 约束。

---

### 4.6.3 回调静默闸门 `CallbackGate`

**目标**：物理上封死跨语言回调的 UAF。任何 `shutdown()` 返回后，宿主不得再收到 `CoreEventSink` / `LogSinkCallback` / `KeyStoreProvider` 的任何调用；Core 也不得在仍有 in-flight 回调时 drop 回调对象。

```rust
pub struct CallbackGate {
    inner: parking_lot::RwLock<GateState>,   // 读锁覆盖整个宿主回调调用
    event_in_flight: AtomicU32,
    log_in_flight: AtomicU32,
    key_store_in_flight: AtomicU32,
    active_mirror: AtomicBool,               // 仅供 health_snapshot 无锁读取
}

struct GateState {
    active: bool,
    event_sink: Option<Box<dyn CoreEventSink>>,
    log_sink: Option<Box<dyn LogSinkCallback>>,
    key_store: Option<Box<dyn KeyStoreProvider>>,
}

impl CallbackGate {
    fn dispatch_event(&self, envelope: CoreEventEnvelope) {
        let guard = self.inner.read();                 // ①
        if !guard.active { return; }                   // ②
        let Some(sink) = guard.event_sink.as_ref() else { return; };
        self.event_in_flight.fetch_add(1, Ordering::AcqRel); // ③
        sink.on_event(envelope);                       // ④ 读锁保持到回调返回
        self.event_in_flight.fetch_sub(1, Ordering::AcqRel);
    }

    // log / key_store 的同形实现；key_store 的 load/store/delete 返回 Result。
    // 每个分发在读取 active 后、调用宿主前递增对应 in_flight；返回后递减。

    fn close(&self) -> bool {
        let mut guard = self.inner.write();            // ⑤ 等待所有读锁持有者
        guard.active = false;                          // ⑥ 不再有新回调
        self.active_mirror.store(false, Ordering::Release);
        guard.event_sink = None;                       // ⑦ 仅在写锁内释放宿主对象
        guard.log_sink = None;
        guard.key_store = None;
        true
    }
}
```

**必须遵守的语义**：

1. 每次回调分发必须在整个宿主调用期间持有读锁（不是“检查后放锁再调用”），这样 `close()` 的写锁才能等到所有回调返回。`health_snapshot` 只读 `active_mirror`/in-flight 原子，不获取此锁。
2. `active` 与回调引用必须在**同一把写锁**内切换。禁止在锁外清空回调对象、禁止提前 drop（会 UAF）、禁止先 close 后等事件泵结束（会有晚到事件）。
3. 关闭顺序：Seal → 停止事件/日志生产者 → join 事件泵与日志泵 → **`close()`** → 释放 Profile 锁。`CoreClient::new` 失败路径与维护型停机同样必须 close；失败后不再有回调。
4. 在 `close()` 拿到写锁后，任何晚到的 `dispatch_*` 都会在读锁内看到 `active=false` 并立即返回，不触碰宿主对象。`shutdown` 报告中的 `callbacks_closed` 只有在 `close()` 返回、且 in-flight 计数器归零后才可为 true。
5. **超时与宿主违约**：阶段 6 对 Core 自有线程的 join 有 deadline；若宿主回调在 `EVENT_CALLBACK_BUDGET_MS` 之后仍不返回，写锁无法取得。此时 Core 必须**继续等待**，并在报告的阶段 6 标记 `timed_out=true`、`stragglers` 含 `callback_gate`，不得为满足总预算而提前 drop 引用或提前宣告静默。正常实现（宿主回调不重入、不阻塞）下该等待在预算内结束。违反“回调不阻塞/不可重入”契约属于宿主缺陷。
6. 回调实现中禁止调用任何 `CoreClient` 方法或再次触发回调；禁止在回调里 `shutdown()`（会因读锁自持而死锁）。`KeyStoreProvider` 调用不得递归进入 `new`/导入流程。
7. `CoreEventSink` 与 `LogSinkCallback` 由不同 Core 线程分发，但共用此闸门；一个锁保护三组回调。`KeyStoreProvider` 只允许在启动、身份替换、删除等受控边界调用；`shutdown` 阶段 1 后不再发起新的 KeyStore 调用（维护型导入的 KeyStore 调用在停机前完成并受同一闸门保护）。
8. 任何 FFI 入口（包括 `CoreClient` 方法、数据面）不得在持有 `CallbackGate` 读锁时被宿主回调同步调用；若宿主违反，应视为宿主重入，Core 允许 `try_read` 失败并返回 `CoreBusy`（实现可选择），但不得死锁。默认实现依赖“回调不可重入”契约。

### 4.6.4 独立日志层 `cb_log_store`

**定位与单原生库双 UniFFI Namespace 契约**：`crates/cb_log_store` 是独立 rlib，只依赖 `uniffi` / SQLite / 无锁队列 / 轻量 serde；**与 `cb_core` / `CoreEvent` 保持零 Cargo 耦合**，但在交付层编译链接入唯一原生交付库 `crates/cb_core_ffi`，通过**独立的 UniFFI namespace `cb_log_store`** 暴露 `LogStoreClient`（含 `push_batch`、`query_logs`、`tail_after`、`delete_before`、`delete_by_ids`、`stats`、`shutdown`），与 `cb_core` namespace（`CoreClient`）严格物理隔离。`cb_core` 不打开、不依赖、不查询 `logs.db`，`CoreClient` 上严禁出现任何日志查询/统计/删除接口；三端外壳每端只分发一个原生库并共用同一 `logs.db` schema。

**核心数据结构（与 §4.5.2 的 Core 日志流同字段；适配器 1:1 映射）**：

```rust
#[derive(uniffi::Record, Clone, Debug)]
pub struct LogRecord {
    pub ts_ms: i64,
    pub level: LogLevel,          // 统一 5 级：Trace / Debug / Info / Warn / Error（宿主 Critical 映射 Error 并在 fields_json 附 {"severity":"critical"}）
    pub source: LogSource,        // Core / HostILogger / OsLog / Bootstrap / LogStore
    pub module: String,
    pub trace_id: Option<String>,
    pub profile_id: Option<String>,
    pub message: String,          // Core 产出恒为稳定中性技术英文（脱敏）
    pub fields_json: Option<String>,
}
```

**日志写入链（两级 batch，生产者永不阻塞）**：

```text
Core 日志泵（有界 ring 4096，100 ms/64 条批量）
  → LogSinkCallback::on_log_batch（宿主适配器，≤64 条/≤256 KiB）
        └─► cb_log_store::LogStore::push(record)     // 无锁 ring
宿主 ILogger / OSLog 桥接
        └─► cb_log_store::LogStore::push(record)     // 同一 ring
启动前日志（LogStore::new 后、start 前）
        └─► LogStore::push(record)                   // 等待 start 后落盘
cb_log_store flush 线程：
  每 100 ms 或累计 ≥64 条唤醒；一次最多取 1024 条，在单事务内 INSERT；
  log_id 由 logs.db AUTOINCREMENT 全局分配（单调、不复用）。
```

- **有界无锁环形（非阻塞丢弃）**：`LOG_STORE_RING_CAPACITY = 8192`（可配置）的多生产者 ring。`push` 绝不获取阻塞锁、绝不等待 DB、绝不阻塞调用线程；当 ring 满时采取**非阻塞分级丢弃**：首先丢弃未刷盘的 `Trace`/`Debug` 低级别条目，若仍满则**丢最旧**一条并原子累加 `dropped_count`（与 Core 内部 `LOG_RING_CAPACITY` 溢出累计 `HealthSnapshot.logs.dropped_logs` 对称），绝不阻塞生产者。
- `push` 返回 `bool`（是否保留新记录）；调用方不能因返回 false 重试。所有日志源共用同一 `dropped_count`；丢弃是全局计数，不是每源。
- **启动前暂存**：`LogStore::new(log_dir, retention)` 只创建 ring/线程状态，不打开 DB；`start()` 打开 `logs.db`、设置 schema 并启动 flush 线程，然后立即把 ring 中已有记录排空。`LogStore` 在 `start()` 前接受 `push`（含启动前 shell/Core 日志），不因 DB 未打开而阻塞；`start()` 之后同样接受 push。`start()` 幂等；`shutdown()` 会先排空 ring/批缓存再关闭。
- **批 flush**：flush 线程每 `100 ms` 被定时器唤醒，或累计 `≥64` 条被 `push` 唤醒；单次最多取 `1024` 条，在**一个 SQLite 事务**中写入。若 ring 中仍有 ≥64 条，写完后立即继续；否则等待下一个节拍。flush 失败（DB busy/IO）保留当前批并退避重试（100 ms → 1 s，最多 5 次）；超过则丢弃该批并累计 `dropped_count` + `flush_failures`，绝不让 flush 线程永久卡住或无限占用内存。
- **日志风暴**：`dropped_count` 由 flush 线程观察；当自上次观察以来发生丢弃且累计 ≥1 时，在**同一 flush 事务**内直接插入一条内部 `source=LogStore`、`level=Warn`、`module="cb_log_store"` 的告警记录（`fields_json` 含 `dropped_since_last` 与累计值），并持久化 `log_meta.dropped_total`。该告警**不经过 ring**（避免递归），也不计入丢新计数；限频（至少 1 s）。宿主可通过查询/统计看到 dropped；UI 应展示该告警。
- `LogStore` 的写入线程是唯一 `logs.db` 写者（独立于 Core）；查询走只读连接（建议 `READ_POOL_SIZE = min(2, ...)`），不阻塞 flush；查询过滤 `log_id`/时间/level/source/module 前缀/trace/profile。默认按 `log_id` 升序 tail；不允许无 `LIMIT` 的查询。
- `logs.db` 路径由宿主选择（例如 Windows 的 `<app_data_dir>/logs/logs.db`、macOS `~/Library/Logs/ClipBridge/logs.db`），不得位于任何 Profile 的 `state.db`/CAS 目录内；它的锁与 Core 的 `.profile.lock`、Core 的关闭时序无关。多个 Profile 的日志可合并在同一个全局 `logs.db`，用 `profile_id` 区分。`log_id` 在该 DB 内全局单调。

**`logs.db` schema（日志层独立 schema，`user_version=1`）**：

```sql
CREATE TABLE IF NOT EXISTS logs (
  log_id      INTEGER PRIMARY KEY AUTOINCREMENT,
  ts_ms       INTEGER NOT NULL,
  level       INTEGER NOT NULL,
  source      INTEGER NOT NULL,
  module      TEXT NOT NULL,
  trace_id    TEXT,
  profile_id  TEXT,
  message     TEXT NOT NULL,
  fields_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_logs_ts          ON logs(ts_ms);
CREATE INDEX IF NOT EXISTS idx_logs_level_ts    ON logs(level, ts_ms);
CREATE INDEX IF NOT EXISTS idx_logs_module_ts   ON logs(module, ts_ms);
CREATE INDEX IF NOT EXISTS idx_logs_trace       ON logs(trace_id);
CREATE INDEX IF NOT EXISTS idx_logs_profile_ts  ON logs(profile_id, ts_ms);

CREATE TABLE IF NOT EXISTS log_meta (
  key   TEXT NOT NULL PRIMARY KEY,
  value TEXT NOT NULL
);
-- log_meta 键：schema_version、dropped_total、flush_failures、last_warning_ms；可扩展。
```

- `AUTOINCREMENT` 保证 `log_id` 单调且不复用；并发生产者按 flush 顺序分配 ID；不同源的记录可能按到达顺序交错，`ts_ms` 保留原始时间（OSLog 可晚到）；查询可按时间排序但排序结果不等于全局到达序。
- 日志记录必须受长度上限约束（与 §4.5.2 相同：module/trace/message/fields）；超限按 UTF-8 边界截断。`fields_json` 必须是合法 JSON object 或 NULL；`message` 不含二进制。`push` 的入参校验尽量轻量；非法/超限记录降级为截断或 `dropped_count`，不得让生产者 panic/阻塞。
- `LogRetention { max_rows: Option<u64>, max_age_days: Option<u32> }` 由构造配置；flush 线程定期/批量删除超出 window 的旧记录（按 `log_id`/`ts_ms`，每批有界），`auto_vacuum=INCREMENTAL` 控制文件增长；删除不是关键路径，失败记录健康并重试。默认建议 `max_rows=500_000`、`max_age_days=30`，但最终值由宿主的日志页/合规策略决定。
- 启动/恢复：`logs.db` 使用 WAL，启动时由 SQLite 自动恢复；若 DB 损坏，日志层必须隔离坏文件并重建空库，**不能**影响 Core 启动/Profile 锁，也不能把日志故障升级为 Core 失败。日志层可丢日志，但必须计数。
- 与 Core 的分界：Core 只输出结构化流（`LogSinkCallback`）；Core 不打开 `logs.db`、不查询/删除/统计日志；`cb_core_ffi` 不把日志层查询方法放进 `CoreClient`；`cb_core` 的 Cargo 依赖不得出现 `cb_log_store`。
- 日志安全：Core 结构化日志不得包含剪贴板正文、文件内容、口令、`AccountRootKey`、`SpaceKey`、恢复密钥、`sas`/会话密钥或完整大载荷；只允许 id、哈希、长度、错误码、截断后的安全 preview。宿主写入的日志由其自身负责脱敏。日志层不得把 `fields_json` 当可执行内容。

---

## 4.7 存储布局、完整 SQLite DDL 与 FTS5

### 4.7.1 Profile 物理目录树与文件规则

```text
<data_root>/
├── .profiles.lock                         # 仅用于 profiles.json 的读改写短锁（§4.4.2）
├── profiles.json                          # Core 拥有：账号索引与当前活跃 profile_id（§4.4.2）
└── profiles/<profile_id>/
    ├── .profile.lock                      # OS 级排他锁（§4.4.2）；Core 生命周期内持有
    ├── .profile-ready                     # 激活标记：全部初始化完成；写入后 Profile 才可用
    ├── state.db                           # 唯一业务 SQLite（WAL；user_version=1）
    ├── state.db-wal / state.db-shm
    ├── blobs/
    │   └── <xx>/<blake3_hex>              # 不可变 CAS 内容；xx = hash 前两个小写 hex
    ├── outboard/
    │   └── <xx>/<blake3_hex>.obao         # 仅 >16 KiB 对象的 bao-tree Outboard；可重建/可灭失
    ├── previews/
    │   └── <xx>/<hash>.webp               # 派生缩略图缓存；非权威、可重建、不进备份同步
    ├── staging/
    │   ├── blobs/<blake3_hex>.part        # CAS 半成品；已验组在 blobs.verified_groups
    │   └── tasks/<task_id>/<file_index>.part  # 定向任务半成品；终验后原子 rename 到目标目录
    └── exports/                           # FileList 等按需物化视图；派生、可丢弃
```

`<host_log_dir>/logs.db`（仅当宿主选择 `cb_log_store`）由日志层/宿主拥有，与 Core Profile 物理分离（例如 Windows 的 `<app_data_dir>/logs` 或 macOS 的 `~/Library/Logs/ClipBridge`），**不属于** Core Profile 树；宿主不得把它放进任何 Profile 的 `state.db`/CAS/staging 目录。

- `<data_root>` 的绝对路径在启动时 canonicalize；`profile_id` 校验通过后才拼接路径。所有由相对名/策略名/对端输入得到的路径必须经 `util::path` 的 `validate_rel_name`/`safe_join_rel`/`ensure_within_root`；对目标目录还要求 `canonicalize` 后的路径仍位于允许根内（防符号链接逃逸）。
- 目录/文件权限：Unix 上 Profile 目录用 `0700`、数据库/Blob 用 `0600`；Windows 上继承用户 Profile 的受限 ACL。不得把 Profile 文件放入共享目录或公开可写目录。
- Blob 文件名为 64 位小写 hex 的 BLAKE3 Root Hash；`xx` 为前 2 位。Outboard 使用同名 + `.obao`。不得在 Cas 目录中存放未经验证的用户文件名；`FileList` 的名称只在目标目录/`exports/` 的受控物化步骤中使用，且经过路径闸门。
- `exports/` 与 `previews/` 不是权威数据：丢失可由 Blob 重建；不得让它们影响 `ref_count`、`pending_gc`、同步或备份完整性。`previews/` 不由 Core 的同步/备份/Gc（缓存清理除外）误当内容。
- `staging/blobs/` 与 `staging/tasks/` 物理隔离；`evict_item_local_cache` / `trigger_gc(GcScope::Cache)` 只清 `blobs`/`staging/blobs` 与缓存标记，**绝不**清 `staging/tasks/`，不改变进行中/待续任务。
- 日志数据库永远不放在 Profile 目录内，且不共享锁。`profiles.json` 与 `profiles/` 的创建/索引由 Core 负责（§4.4.2）；Shell 只读索引。Core 可能创建/清空自己的 Profile 目录、临时目录与导入/恢复 staging；这些操作必须遵守“失败不留下可被当作完整 Profile 的半成品”，新建 Profile 以 `.profile-ready` 作为激活标记。

### 4.7.2 SQLite 连接、PRAGMA 与事务不变量

**连接模型**：一个写连接（写线程独占，`SQLITE_OPEN_READ_WRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_NO_MUTEX`）；`READ_POOL_SIZE` 个只读连接（`SQLITE_OPEN_READ_ONLY`，并执行 `PRAGMA query_only=ON`）；写连接不在线程间移动，只读连接由池按查询借用，不跨请求持有事务。`cb_core` 之外的 crate 不得打开 `state.db`。日志层使用自己的连接。

**PRAGMA（新库创建与每次连接打开）**：

```sql
PRAGMA auto_vacuum = INCREMENTAL;   -- 必须在建表与 journal_mode=WAL 之前设置（新库）
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;        -- WAL 下应用崩溃安全；断电尾事务可回滚（见下）
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA cache_size = -16000;         -- 约 16 MiB 页缓存
PRAGMA mmap_size = 67108864;        -- 只读映射 64 MiB（若平台支持）
PRAGMA temp_store = MEMORY;
PRAGMA wal_autocheckpoint = 4000;   -- 页；维护线程另做 PASSIVE checkpoint
```

- `synchronous=NORMAL` 是当前架构的显式取舍：WAL 模式保证**应用崩溃**后数据库可恢复；操作系统掉电/断电可能回滚最近未 checkpoint 的事务。需要更强断电语义时，必须在 ADR/策略层显式改为 `FULL` 并重新验证性能预算，不能只在某个连接上偷偷改。内容对象的 `durable` 由 §4.7.7 的 fsync 规则单独保证。
- 每个写命令使用 `BEGIN IMMEDIATE` 事务（单写者下也保持明确的写锁），提交或回滚后释放；不得在持有写事务时执行长文件 IO/fsync/网络/宿主回调。每条多表不变量（§4.7.4）在同一个事务内完成。
- 只读查询每个逻辑请求使用一个 `BEGIN DEFERRED` 只读事务形成一致快照（列表 + `next_cursor`、搜索候选窗口 + 回表、任务页）；不得用多个独立查询拼出一个“页”。只读事务不得跨 FFI 请求存活。
- 禁止在多连接之间共享写事务、禁止在只读连接上执行写、禁止用 SQLite 事务包装文件 rename/fsync/网络 IO；需要跨介质协调时用“DB intent → 文件操作 → DB 完成/回滚”的两步事务（§4.7.5/§4.7.7）。
- **VACUUM 规则**：`clipboard_items` 显式定义 `seq_id INTEGER PRIMARY KEY AUTOINCREMENT` 并作为 FTS5 的 `content_rowid='seq_id'`，SQLite 保证 `INTEGER PRIMARY KEY` 在 `VACUUM` 期间不发生重排。日常维护仍优先使用 `PRAGMA incremental_vacuum` 回收 freelist；仅在显式运维窗口执行全库 `VACUUM` 时，必须在同一维护窗口随后执行 `INSERT INTO clipboard_items_fts(clipboard_items_fts) VALUES('integrity-check');` 复验一致性。
- `PRAGMA quick_check` 只在备份/恢复/维护验证时运行，不在每次启动/每页查询中运行；启动正常路径不扫描全库。
- WAL checkpoint：维护线程异步 `PASSIVE`；Shutdown 阶段 5 有界 `PASSIVE`（失败/超时继续关闭，不阻塞退出）。不得在请求热路径上做 `TRUNCATE` checkpoint。

### 4.7.3 完整 SQLite DDL（`PRAGMA user_version = 1`）

下列 DDL 是新建 Profile 的完整 schema。除明确列出的内部保留键/索引外，不得在运行期用 `CREATE TABLE`/`ALTER TABLE` 改 schema；后续演进必须走显式版本迁移。所有 `TEXT` 时间戳/毫秒字段为 Unix epoch 毫秒（i64）。

```sql
-- ============================================================================
-- 0. 空间与密钥包裹（每 Profile 默认只有 default 一行；多 Space 为未来能力预留）
-- ============================================================================
CREATE TABLE spaces (
  space_id                     TEXT NOT NULL PRIMARY KEY CHECK(length(space_id) BETWEEN 1 AND 64),
  name                         TEXT NOT NULL,
  space_epoch                  INTEGER NOT NULL CHECK(space_epoch >= 0),
  space_key_id                 BLOB NOT NULL CHECK(length(space_key_id) = 16),
  wrapped_by_account           BLOB NOT NULL CHECK(length(wrapped_by_account) = 73),
  wrapped_by_recovery          BLOB NOT NULL CHECK(length(wrapped_by_recovery) = 105),
  created_ms                   INTEGER NOT NULL,
  updated_ms                   INTEGER NOT NULL
);

-- ============================================================================
-- 1. 物理内容账本（所有大小>=0 或空的对象都可以是 Blob）
-- ============================================================================
CREATE TABLE blobs (
  blake3_hex        TEXT NOT NULL PRIMARY KEY CHECK(length(blake3_hex) = 64),
  size_bytes        INTEGER NOT NULL CHECK(size_bytes >= 0),
  origin            TEXT NOT NULL CHECK(origin IN ('local_source','remote_cache')),
  state             TEXT NOT NULL CHECK(state IN ('missing','partial','complete')),
  durable           INTEGER NOT NULL DEFAULT 0 CHECK(durable IN (0,1)),
  ref_count         INTEGER NOT NULL DEFAULT 0 CHECK(ref_count >= 0),
  pending_gc        INTEGER NOT NULL DEFAULT 0 CHECK(pending_gc IN (0,1)),
  last_access_ms    INTEGER NOT NULL,
  created_ms        INTEGER NOT NULL,
  verified_groups   BLOB                                -- state='partial' 的 16 KiB 已验组位图；否则 NULL
);
CREATE INDEX idx_blobs_origin_state ON blobs(origin, state);
CREATE INDEX idx_blobs_last_access  ON blobs(last_access_ms);
CREATE INDEX idx_blobs_pending_gc   ON blobs(pending_gc) WHERE pending_gc = 1;

-- ============================================================================
-- 2. 剪贴板条目（逻辑视图）与 3. 条目表示（一对多）
-- ============================================================================
CREATE TABLE clipboard_items (
  seq_id                   INTEGER PRIMARY KEY AUTOINCREMENT,
  item_id                  TEXT NOT NULL UNIQUE CHECK(length(item_id) = 36),
  space_id                 TEXT NOT NULL DEFAULT 'default' REFERENCES spaces(space_id),
  kind                     TEXT NOT NULL CHECK(kind IN ('text','rich_text','image','file_list')),
  origin_device_id         TEXT NOT NULL CHECK(length(origin_device_id) = 64),
  sort_ts_ms               INTEGER NOT NULL,
  total_bytes              INTEGER NOT NULL DEFAULT 0 CHECK(total_bytes >= 0),
  preview_text             TEXT,                        -- ≤256 UTF-8 bytes
  preview_thumb_hash       TEXT,                        -- 本机派生缩略图提示，不参与同步/引用计数
  pinned                   INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
  pin_hlc_ts_ms            INTEGER NOT NULL DEFAULT 0,
  pin_hlc_counter          INTEGER NOT NULL DEFAULT 0,
  pin_origin_device_id     TEXT,
  is_deleted               INTEGER NOT NULL DEFAULT 0 CHECK(is_deleted IN (0,1)),
  delete_hlc_ts_ms         INTEGER NOT NULL DEFAULT 0,
  delete_hlc_counter       INTEGER NOT NULL DEFAULT 0,
  delete_origin_device_id  TEXT,
  search_text              TEXT,                        -- ≤4096 UTF-8 bytes；仅此项变化驱动 FTS
  created_hlc_ts_ms        INTEGER NOT NULL,
  created_hlc_counter      INTEGER NOT NULL,
  created_ms               INTEGER NOT NULL,
  updated_ms               INTEGER NOT NULL
);
CREATE INDEX idx_items_space_sort   ON clipboard_items(space_id, is_deleted, sort_ts_ms DESC, item_id DESC);
CREATE INDEX idx_items_space_pinned ON clipboard_items(space_id, pinned, sort_ts_ms DESC) WHERE is_deleted = 0;
CREATE INDEX idx_items_origin       ON clipboard_items(origin_device_id);
CREATE INDEX idx_items_tombstone    ON clipboard_items(is_deleted, delete_hlc_ts_ms) WHERE is_deleted = 1;

CREATE TABLE item_representations (
  item_id       TEXT NOT NULL REFERENCES clipboard_items(item_id) ON DELETE CASCADE,
  rep_index     INTEGER NOT NULL CHECK(rep_index >= 0),
  mime          TEXT NOT NULL,
  rel_name      TEXT,                                   -- 仅 file_list 必须非 NULL；经 util::path
  blake3_hex    TEXT NOT NULL REFERENCES blobs(blake3_hex),
  size_bytes    INTEGER NOT NULL CHECK(size_bytes >= 0),
  PRIMARY KEY (item_id, rep_index)
);
CREATE INDEX idx_reps_blob ON item_representations(blake3_hex);

-- ============================================================================
-- 4. 定向文件传输任务（ADR-011）——与 Blob 缓存体系独立
-- ============================================================================
CREATE TABLE transfer_tasks (
  task_id               TEXT NOT NULL PRIMARY KEY CHECK(length(task_id) = 36),
  endpoint_id           TEXT NOT NULL CHECK(length(endpoint_id) = 64),
  direction             TEXT NOT NULL CHECK(direction IN ('outgoing','incoming')),
  state                 TEXT NOT NULL CHECK(state IN ('Queued','Running','Paused','Completed','Failed','Cancelled')),
  reason                TEXT,
  files_total           INTEGER NOT NULL CHECK(files_total >= 0),
  files_done            INTEGER NOT NULL DEFAULT 0 CHECK(files_done >= 0),
  files_failed          INTEGER NOT NULL DEFAULT 0 CHECK(files_failed >= 0),
  bytes_total           INTEGER NOT NULL DEFAULT 0 CHECK(bytes_total >= 0),
  bytes_done            INTEGER NOT NULL DEFAULT 0 CHECK(bytes_done >= 0),
  retry_count           INTEGER NOT NULL DEFAULT 0 CHECK(retry_count >= 0),
  current_transfer_id   TEXT,
  destination_root      TEXT,                           -- incoming：接收时策略快照的绝对路径
  created_ts_ms         INTEGER NOT NULL,
  updated_ts_ms         INTEGER NOT NULL,
  last_error_code       TEXT,
  last_error            TEXT
);
CREATE INDEX idx_tasks_endpoint_created ON transfer_tasks(endpoint_id, created_ts_ms DESC, task_id DESC);
CREATE INDEX idx_tasks_state_created    ON transfer_tasks(state, created_ts_ms DESC);

CREATE TABLE transfer_task_files (
  task_id          TEXT NOT NULL REFERENCES transfer_tasks(task_id) ON DELETE CASCADE,
  file_index       INTEGER NOT NULL CHECK(file_index >= 0),
  rel_name         TEXT NOT NULL,
  size_bytes       INTEGER NOT NULL CHECK(size_bytes >= 0),
  blake3_hex       TEXT CHECK(blake3_hex IS NULL OR length(blake3_hex) = 64), -- outgoing 哈希前 NULL
  state            TEXT NOT NULL CHECK(state IN ('hashing','queued','transferring','verifying','committing','committed','failed','cancelled')),
  bytes_done       INTEGER NOT NULL DEFAULT 0 CHECK(bytes_done >= 0),
  attempts         INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
  last_error_code  TEXT,
  local_path       TEXT,                                -- outgoing：源绝对路径
  source_mtime_ms  INTEGER,                             -- outgoing：源文件一致性 (size,mtime)
  committed_path   TEXT,                                -- incoming：终验后目标绝对路径
  verified_groups  BLOB,                                -- incoming：已 fsync 确认的 16 KiB 已验组位图
  PRIMARY KEY (task_id, file_index)
);
CREATE INDEX idx_task_files_blake3 ON transfer_task_files(blake3_hex) WHERE blake3_hex IS NOT NULL;

-- ============================================================================
-- 5. 信任、设备规则与策略（Core 唯一权威）
-- ============================================================================
CREATE TABLE trusted_peers (
  endpoint_id       TEXT NOT NULL PRIMARY KEY CHECK(length(endpoint_id) = 64),
  device_name       TEXT NOT NULL,
  trust_state       TEXT NOT NULL CHECK(trust_state IN ('pending_trust','trusted','revoked')),
  share_to          INTEGER NOT NULL DEFAULT 1 CHECK(share_to IN (0,1)),
  accept_from       INTEGER NOT NULL DEFAULT 1 CHECK(accept_from IN (0,1)),
  last_addrs_json   TEXT,
  created_ms        INTEGER NOT NULL,
  updated_ms        INTEGER NOT NULL,
  last_seen_ms      INTEGER,
  revoked_ms        INTEGER
);
CREATE INDEX idx_peers_state ON trusted_peers(trust_state, updated_ms DESC);

CREATE TABLE profile_policy (
  key         TEXT NOT NULL PRIMARY KEY,
  value_json  TEXT NOT NULL,
  updated_ms  INTEGER NOT NULL
);

-- ============================================================================
-- 6. 统一加密变更日志与 7. Per-Origin Version Vector
-- ============================================================================
CREATE TABLE oplog (
  seq                INTEGER PRIMARY KEY AUTOINCREMENT,
  op_id              TEXT UNIQUE NOT NULL,
  space_id           TEXT NOT NULL REFERENCES spaces(space_id),
  origin_device_id   TEXT NOT NULL CHECK(length(origin_device_id) = 64),
  origin_seq         INTEGER NOT NULL CHECK(origin_seq >= 1),
  entity_type        TEXT NOT NULL,                     -- item_upsert/item_pin/item_delete；未来扩展由能力协商
  entity_id          TEXT NOT NULL,                     -- item_id
  hlc_ts_ms          INTEGER NOT NULL,
  hlc_counter        INTEGER NOT NULL,
  created_ms         INTEGER NOT NULL,
  payload_blob       BLOB NOT NULL,                     -- SpaceKey AEAD 包裹；格式见 §4.8.3
  UNIQUE(space_id, origin_device_id, origin_seq),
  UNIQUE(origin_device_id, hlc_ts_ms, hlc_counter)
);
CREATE INDEX idx_oplog_space_origin_seq ON oplog(space_id, origin_device_id, origin_seq);
CREATE INDEX idx_oplog_space_origin_hlc ON oplog(space_id, origin_device_id, hlc_ts_ms, hlc_counter);
CREATE INDEX idx_oplog_space_hlc        ON oplog(space_id, hlc_ts_ms, hlc_counter);
CREATE INDEX idx_oplog_space_entity     ON oplog(space_id, entity_id);

CREATE TABLE sync_watermarks (
  space_id               TEXT NOT NULL REFERENCES spaces(space_id),
  origin_device_id       TEXT NOT NULL CHECK(length(origin_device_id) = 64),
  max_origin_seq         INTEGER NOT NULL DEFAULT 0 CHECK(max_origin_seq >= 0),
  hlc_ts_ms              INTEGER NOT NULL DEFAULT 0,
  hlc_counter            INTEGER NOT NULL DEFAULT 0,
  updated_ms             INTEGER NOT NULL,
  last_peer_endpoint_id  TEXT,
  PRIMARY KEY (space_id, origin_device_id)
);

-- ============================================================================
-- 8. FTS5：只索引 search_text，内容来自 clipboard_items 外部表
-- ============================================================================
CREATE VIRTUAL TABLE clipboard_items_fts USING fts5(
  search_text,
  content='clipboard_items',
  content_rowid='seq_id',
  tokenize='trigram case_sensitive 0'
);

-- 选择性更新：只有 search_text 真正变化才触达 FTS；pin/缓存/访问时间更新
-- 不在 SET 列表里，因此不会触发本组触发器（见 §4.7.6）。
-- 注意：单条合并 UPDATE 触发器（先删旧再插新）确保共享 trigram 更新与软删在 SQLite 3.50.4 下保持索引一致性。
CREATE TRIGGER clipboard_items_ai AFTER INSERT ON clipboard_items
WHEN new.is_deleted = 0 AND new.search_text IS NOT NULL AND new.search_text <> ''
BEGIN
  INSERT INTO clipboard_items_fts(rowid, search_text) VALUES (new.seq_id, new.search_text);
END;

CREATE TRIGGER clipboard_items_au AFTER UPDATE OF search_text, is_deleted ON clipboard_items
WHEN (old.is_deleted <> new.is_deleted)
  OR (COALESCE(old.search_text, '') <> COALESCE(new.search_text, ''))
BEGIN
  INSERT INTO clipboard_items_fts(clipboard_items_fts, rowid, search_text)
    SELECT 'delete', old.seq_id, old.search_text
     WHERE old.is_deleted = 0 AND old.search_text IS NOT NULL AND old.search_text <> '';
  INSERT INTO clipboard_items_fts(rowid, search_text)
    SELECT new.seq_id, new.search_text
     WHERE new.is_deleted = 0 AND new.search_text IS NOT NULL AND new.search_text <> '';
END;

CREATE TRIGGER clipboard_items_ad AFTER DELETE ON clipboard_items
WHEN old.is_deleted = 0 AND old.search_text IS NOT NULL AND old.search_text <> ''
BEGIN
  INSERT INTO clipboard_items_fts(clipboard_items_fts, rowid, search_text)
    VALUES ('delete', old.seq_id, old.search_text);
END;
```

**Schema 补充约定**：

- 表顺序与触发器顺序是 schema 的一部分；所有 `CREATE ...` 在同一个 schema 初始化事务里执行；若任一失败，整个 Profile 初始化回滚。`PRAGMA user_version` 必须设为 `1`。新建 Profile 的 schema 指纹（表/列/索引/触发器）在启动时校验；未知版本拒绝打开，不得静默重建。
- **不设** `account_uid` 过滤列：Profile 目录是隔离边界；跨账号唯一能见到对方数据的方式是错误地把另一 Profile 目录/锁打开（禁止）。
- `blobs.origin` 与 `ref_count`：`ref_count` 只计 `item_representations` 中对 `blake3_hex` 的引用；`preview_thumb_hash` 不计（缩略图为派生缓存）。`pending_gc` 只有在 `ref_count == 0` 时才可为 1；二者在同一事务维护。
- `clipboard_items.item_id` 为 UUIDv7 文本；`origin_device_id` 为 EndpointId（小写 hex）。
- `is_deleted=1` 的 tombstone 行保留最小元数据：`preview_text`/`search_text` 置 NULL，`item_representations` 行删除（释放引用），但 `item_id/space_id/delete_hlc*/delete_origin_device_id/created_hlc*` 保留；`delete_hlc` 用于 Tombstone Wins 与 30 天保留。
- `total_bytes` 是条目所有表示 `size_bytes` 之和（多 MIME 替代表示也计入，用于显示与硬限额判定）；`file_list` 为所有子文件大小之和。
- `pin_hlc_ts_ms/counter` 与 `delete_hlc_*` 用于 LWW/Tombstone；`pin_origin_device_id` 在 LWW 平局时按 origin 字典序裁决。
- `search_text` 只存纯文本摘要（≤4096 UTF-8 bytes）；不存整份正文。Core 对文本/富文本可用开头摘要，对 FileList 可含文件名；本地条目由 Shell 提供或 Core 从 preview/文件名派生；远端由 OpLog 携带同一摘要（§4.8）。
- `oplog.entity_type` 不设 CHECK 以允许后续扩展；当前仅写 `item_upsert`/`item_pin`/`item_delete`，`blob_key`（未来云端）是预留类型。未知实体在未协商对应能力时必须保留其密文、不得丢弃、不压缩或错误重写。
- `oplog.payload_blob` 永远不是明文：必须是以该空间 `SpaceKey` 加密的 AEAD 信封（§4.8.3），本地落盘密文与线协议 `OpLogEntry.ciphertext` 格式完全一致，同步时可直接复制；仅在离线 `SpaceKey` 收敛时（§4.3.4）在同一事务内由胜方密钥原地重加密。
- `profile_policy` 的内部保留键（不通过 `get_policy`/`update_policy` 暴露）：`account.uid`、`account.key_epoch`、`account.ark_version`、`account.created_ms`、`account.recovery_pub_key`。业务策略键见 §4.10；`account.*` 只能由身份模块事务写入；其它模块不得直接改。
- 所有 blob 路径的 `xx` 目录按需创建；不得在 `blobs/`/`outboard/` 下写入 `.tmp` 或任务文件；CAS 临时文件在 `staging/blobs/`；目录 fsync/rename 语义见 §4.7.7。
- 未来增加列/表必须走显式迁移并保持 `PRAGMA user_version` 递增；`clipboard_items_fts` 的任何重建都必须恢复触发器与内容一致性。

---

### 4.7.4 条目、引用与 Tombstone 的单事务不变量

以下所有“一个事务”均指 `BEGIN IMMEDIATE` 写事务；事件在提交之后才发。任何失败必须整体回滚，不得留下半条目、错引用或不一致的 FTS。

**（A）创建条目（本地 ingest 或远端 `item_upsert`）**：

```sql
BEGIN IMMEDIATE;

-- 远端 upsert：先确保 Blob 行存在（没有本地内容的条目以 missing 开始）；
-- 本地 ingest 的 Blob 行已由数据面建立，不得走这一步伪装成 missing。
INSERT INTO blobs (blake3_hex, size_bytes, origin, state, durable, ref_count, pending_gc,
                   last_access_ms, created_ms, verified_groups)
VALUES (:hash, :size, 'remote_cache', 'missing', 0, 0, 0, :now, :now, NULL)
ON CONFLICT(blake3_hex) DO NOTHING;

INSERT INTO clipboard_items (
  item_id, space_id, kind, origin_device_id, sort_ts_ms, total_bytes,
  preview_text, preview_thumb_hash, pinned, is_deleted, search_text,
  created_hlc_ts_ms, created_hlc_counter, created_ms, updated_ms
) VALUES (:item_id, :space_id, :kind, :origin, :sort_ts, :total_bytes,
          :preview_text, NULL, 0, 0, :search_text,
          :created_hlc_ts, :created_hlc_counter, :now, :now);

INSERT INTO item_representations (item_id, rep_index, mime, rel_name, blake3_hex, size_bytes)
VALUES (:item_id, :rep_index, :mime, :rel_name, :hash, :size);

-- 每个表示一次：引用计数 + 最近访问；q 本地来源时把既有 remote_cache 提升为 local_source。
UPDATE blobs
   SET ref_count = ref_count + 1,
       pending_gc = 0,
       last_access_ms = :now,
       origin = CASE WHEN :is_local_source = 1 THEN 'local_source' ELSE origin END
 WHERE blake3_hex = :hash;

INSERT INTO oplog (op_id, space_id, origin_device_id, origin_seq, entity_type, entity_id,
                   hlc_ts_ms, hlc_counter, created_ms, payload_blob)
VALUES (:op_id, :space_id, :origin, :origin_seq, 'item_upsert', :item_id,
        :hlc_ts, :hlc_counter, :now, :encrypted_payload);

INSERT INTO sync_watermarks (space_id, origin_device_id, max_origin_seq, hlc_ts_ms, hlc_counter,
                             updated_ms, last_peer_endpoint_id)
VALUES (:space_id, :origin, :origin_seq, :hlc_ts, :hlc_counter, :now, :peer_id)
ON CONFLICT(space_id, origin_device_id) DO UPDATE SET
  max_origin_seq = excluded.max_origin_seq,
  hlc_ts_ms = CASE WHEN (excluded.hlc_ts_ms, excluded.hlc_counter) > (sync_watermarks.hlc_ts_ms, sync_watermarks.hlc_counter)
                   THEN excluded.hlc_ts_ms ELSE sync_watermarks.hlc_ts_ms END,
  hlc_counter = CASE WHEN (excluded.hlc_ts_ms, excluded.hlc_counter) > (sync_watermarks.hlc_ts_ms, sync_watermarks.hlc_counter)
                     THEN excluded.hlc_counter ELSE sync_watermarks.hlc_counter END,
  updated_ms = excluded.updated_ms,
  last_peer_endpoint_id = COALESCE(excluded.last_peer_endpoint_id, sync_watermarks.last_peer_endpoint_id)
 WHERE excluded.max_origin_seq > sync_watermarks.max_origin_seq;

COMMIT;
```

- 本地 ingest 的 Blob 行由 `cb_data_ingest_*` 在数据面写入（state=complete, origin=local_source 或提升）；本事务消费 `ingest_lease_id` 的预约并转为 `ref_count`。没有合法预约不得创建引用。
- `total_bytes` 必须是所有表示 `size_bytes` 之和，`file_list` 的 `rel_name` 全部通过路径闸门；`representations` 的顺序/`rep_index` 为 0..n-1，缺失/重复即整单 `InvalidArgument`。
- 对已存在的 `item_id`：若为 live 且内容表示完全一致，则视为幂等重复（不再插入 OpLog/引用），仍按相同时间基准比较 HLC；若表示集合或 kind 不同，必须拒绝该 upsert（内容不可变；记录 hostile/conflict 日志），不得就地覆写。若 existing 为 tombstone，`item_upsert` 必须被忽略（Tombstone Wins，即使 HLC 更大也不复活）。
- 本地与远端对同一条目的 `oplog` 写入恰好一次；`op_id` 冲突（重复接收）必须 no-op，不得重复增引用。

**（B）pin/unpin（LWW）**：

```sql
UPDATE clipboard_items
   SET pinned = :pinned,
       pin_hlc_ts_ms = :hlc_ts,
       pin_hlc_counter = :hlc_counter,
       pin_origin_device_id = :origin,
       updated_ms = :now
 WHERE item_id = :item_id AND is_deleted = 0;

INSERT INTO oplog (... origin_seq=:origin_seq, entity_type='item_pin', entity_id=:item_id, hlc_ts_ms=:hlc_ts,
                   hlc_counter=:hlc_counter, payload_blob=:encrypted_payload ...);
-- 并按 §4.8 推进本地 origin 的 watermark
```

- 仅 live 条目可 pin；pin 不触碰 `search_text`，因此**不触发** FTS 触发器，也不写 FTS。
- LWW 比较键：`(hlc_ts_ms, hlc_counter, origin_device_id)` 字典序更大者胜；同键按 origin 字符串更大者胜。Tombstone 永远优先于 pin。
- 本地 pin 只有在状态真正改变时生成新 `item_pin` op；重复相同状态 no-op。`item_pin` 在条目尚未出现时到达（跨 origin 乱序）只能暂存在 `oplog`，不得改动不存在的条目；条目 upsert 到达后必须从本地 `oplog` 中扫描该 `(space_id, entity_id)` 的 `item_pin` 并取 LWW 胜者补应用。
- 不把 pin 作为 `item_upsert` 的字段；pin 是可 LWW 的独立操作。

**（C）删除（全设备同步 Tombstone）**：

```sql
BEGIN IMMEDIATE;
-- 先确认 live；如果已是 tombstone，则 no-op（返回 already_deleted）。

-- 读出该条目全部表示，逐条释放引用：
DELETE FROM item_representations WHERE item_id = :item_id;
UPDATE blobs
   SET ref_count = ref_count - 1,
       pending_gc = CASE WHEN ref_count - 1 = 0 THEN 1 ELSE pending_gc END
 WHERE blake3_hex = :hash AND ref_count > 0;

UPDATE clipboard_items
   SET is_deleted = 1,
       preview_text = NULL,
       preview_thumb_hash = NULL,
       search_text = NULL,             -- 触发 FTS 删除（§4.7.6）
       pinned = 0,
       total_bytes = 0,
       delete_hlc_ts_ms = :hlc_ts,
       delete_hlc_counter = :hlc_counter,
       delete_origin_device_id = :origin,
       updated_ms = :now
 WHERE item_id = :item_id;

INSERT INTO oplog (... origin_seq=:origin_seq, entity_type='item_delete', ...);
UPDATE sync_watermarks SET max_origin_seq = :origin_seq, ...; -- 本地 origin
COMMIT;
```

- `pending_gc` 的置位与 `ref_count` 的减一并发、同一事务；`ref_count=0` 时置 1。任何别的引用（其它条目、备份/读租约只是 pin，不增加 ref_count）都必须在减之前已计入/加锁；不允许多减。
- `search_text=NULL` 使 FTS 触发器删除索引；pin/缓存/访问字段的 UPDATE 不包含 `search_text`，所以不会触达 FTS。
- 删除本地 item 也写 OpLog（全设备同步），不是“仅本机隐藏”；`evict_item_local_cache` 才是仅本机缓存操作。
- 删除未知 item 的本地调用返回 `ItemNotFound`；而来自同步的 `item_delete` 若本地无该条目，必须创建一个**tombstone shell**（字段：`kind='text'` 占位、`origin_device_id=delete_origin_device_id`、`sort_ts_ms=delete_hlc_ts_ms`、`total_bytes=0`、preview/search/pin=0/NULL、`is_deleted=1`、`delete_hlc*=...`、`created_hlc*=delete_hlc*`、`created_ms=updated_ms=now`），以保证它不会在之后被旧 upsert 复活。tombstone shell 不参与正常展示，但参与 Tombstone 保留与同步防复活。
- Tombstone 行在 30 天保留窗口（`TOMBSTONE_RETENTION_MS`）内不得物理删除；当前默认永久保留 OpLog，仅在显式清理满 30 天的物理 tombstone 投影后仍以已保留的 `item_delete` OpLog 与 tombstone 窗口防止旧 upsert 复活。

**（D）本地派生元数据的可选择性刷新**：

- 条目内容（kind、表示集合、Blob）不可变；但 `preview_text`/`preview_thumb_hash`/`search_text` 是派生展示字段，可在内容已本地可用后被 Core 刷新。刷新只能通过以下条件 SQL，且**只有 `search_text` 的真正变化**才允许 FTS 触发器工作：

```sql
UPDATE clipboard_items
   SET search_text = :new_search_text,
       preview_text = COALESCE(:new_preview, preview_text),
       updated_ms = :now
 WHERE item_id = :item_id
   AND is_deleted = 0
   AND COALESCE(search_text, '') <> COALESCE(:new_search_text, '');
```

- 该刷新只影响本地状态，不生成 OpLog/不发送对端；若 `search_text` 相同则 `changes()==0`，FTS 永远不被触达。远端同步内容不可被本地刷新覆写为与对端不同的权威搜索文本（下一次同步不会带回差异；本地刷新是允许的派生偏差）。
- 不允许任何代码直接 `INSERT/UPDATE/DELETE clipboard_items_fts`；FTS 只由 DDL 中定义的触发器维护。若在运维窗口执行 `VACUUM`，必须按 §4.7.2 在该窗口内重建 FTS。

**（E）Tombstone 保留窗口（当前不做自动 Compaction/Snapshot Rebase）**：

- 保留期：`is_deleted=1` 的行至少保留 `TOMBSTONE_RETENTION_MS = 30 天`；在保留窗口内严禁物理删除 `clipboard_items` 中的 tombstone 行。
- 超过 30 天执行 `GcScope::Tombstones` 清理时，只清理满足 `delete_hlc_ts_ms < now - TOMBSTONE_RETENTION_MS` 且该条目的 `item_delete` 已在本机完整 `oplog` 中落账的投影行；由于当前保留完整 Per-Origin OpLog，新设备重放全量操作链时亦会自动观察到 `item_delete` 并拒绝复活旧 `item_upsert`。
- 清理后若一个条目 ID 再次以新内容出现，属于新 item（新 UUIDv7），旧 ID 的 tombstone 不会再复活；禁止复用 `item_id`。

### 4.7.5 物理对象生命周期与引用计数（三分治 + 单事务删除）

**对象分类**：

| 对象 | 位置 | 元数据/引用 | 是否受 `cache.max_bytes` LRU | 删除/回收规则 |
|---|---|---|---|---|
| `local_source` Blob | `blobs/<xx>/<hash>` | `blobs` 行；被表示引用 | **不受**容量驱逐；只受历史保留/显式删除 | 只在 `ref_count==0 && pending_gc==1` 后由 GC 清理；可随时由本地内容重建（保留引用时） |
| `remote_cache` Blob | `blobs/<xx>/<hash>` | `blobs` 行；被表示引用 | **受** LRU/容量驱逐与 `evict_item_local_cache` | 驱逐仅 mark `missing` 并删物理字节；仍被引用时可重新拉取；`ref_count==0` 后 `pending_gc` 再删除行/文件 |
| `staging/blobs/*.part` | `staging/blobs/` | `blobs.state='partial'` + `verified_groups` | 不受容量 LRU（仍属 CAS 半成品） | 完成后 rename；条目引用归零→pending_gc→清理；孤儿按启动/维护清扫 |
| `staging/tasks/*.part` | `staging/tasks/` | `transfer_task_files` 行；不进入 `blobs` | 不适用 | 终验后原子 rename 到目标目录；任务取消/删除/完成清理；`evict_item_local_cache` / `trigger_gc(GcScope::Cache)` 不触碰 |
| Outboard `.obao` | `outboard/<xx>/` | 无独立行；由内容哈希派生 | 不适用（非用户内容） | 可随时重建/丢弃；内容行被清理后回收；≤16 KiB 永不生成 |
| `previews/*` | `previews/` | 不参与引用计数 | 派生缓存 | 可随时丢弃/重建；不进入同步/备份/Blob 引用 |
| `exports/*` | `exports/` | 派生物化视图 | 不适用 | 可按维护/宿主需求清理；不进入同步/备份 |

**状态机**：

```text
missing ──(拉取开始)──► partial ──(所有组验真并提交)──► complete
   ▲                         │                              │
   │                         └──(ref_count→0/pending_gc)───┤
   └────────(LRU/evict 清缓存；ref 仍在)───────────────────┘
complete ──(显式删除/历史保留，ref→0)──► pending_gc=1 ──(GC 复核后)──► 行/文件删除
```

- `partial` 必有至少一个已 fsync 的 16 KiB 已验组位图（`blobs.verified_groups` 非 NULL）；`complete`/`missing` 的 `verified_groups` 为 NULL。位图定义：第 `i` 位（字节 `i/8`，bit `i%8`，LSB 优先）表示内容第 `i` 个 16 KiB 验证组（尾组按实际字节）已在写盘并 fsync 后确认；末尾未使用的 bit 必须为 0；组数 `ceil(size_bytes / 16384)`。`size_bytes=0` 的对象不需要位图与数据文件以外的组。
- `state='complete'` 不自动等于 `durable=1`；`durable=1` 只表示文件内容已经 fsync（或小对象按策略同步写）。`partial`/`missing` 的 `durable` 必须保持 0。完整对象的 `durable=0` 在启动验证完成后转 1（§4.7.7）。
- `origin` 是**粘性提升**：本地 ingest 发现同一 `blake3_hex` 已存在（即便原为 `remote_cache`）时，必须在数据面/写事务内把它提升为 `local_source`，此后容量 GC 不得驱逐它；不得把 `local_source` 降回 `remote_cache`。没有引用或已删除后，`local_source` 仍可因 `pending_gc` 被回收（保护只针对缓存容量 GC，不是永久保留）。
- 一个 Blob 可有多个引用（多个条目或多个表示）。`ref_count` 只由 `item_representations` 的行数变化驱动；`previews`、`exports`、任务文件、Outboard 不计。
- `pending_gc` 只能因 `ref_count` 降到 0（或创建时就无引用的摄入失败/过期）而置 1；在同一个事务内不能出现 `pending_gc=1 && ref_count>0`，也不能出现 `ref_count=0 && pending_gc=0` 的“合法可保留”状态（摄入预约以读租约/预约单独保护，不靠 ref_count）。
- 删除/驱逐中的引用关系：

| 操作 | 行/文件结果 |
|---|---|
| `delete_item` | 表示删除、ref 递减；若降到 0 则同事务 `pending_gc=1`；tombstone 保留；物理文件由 GC 删除 |
| 历史保留策略（`GcScope::History`） | 等同于对过期/超额条目执行 `delete_item`（写 `item_delete` op，全设备同步），不是本地隐藏 |
| `evict_item_local_cache` | 只处理该条目引用且**不与其他 live 条目共享**的 `remote_cache` Blob：置 `state='missing'`、清物理字节；ref 不变；不写 OpLog；`local_source`/共享 Blob 跳过；持有读租约/备份 pin 的跳过并报告 |
| 缓存容量 GC | 对 `origin='remote_cache'` 的 complete Blob 按 `last_access_ms` LRU 驱逐到 `cache.max_bytes` 以下：置 `missing`、在无租约时删物理字节；ref 不变；不动 `local_source` |
| 条目刷新/缩略图 | 不改变 ref_count；previews 不在 Blob 表中 |
| task sink commit | 只通过任务路径写目标目录；不进入 `blobs`；不改变 ref_count |

**GC 物理删除协议（防竞争不变量）**：

1. 维护/GC 从只读查询选出候选（`pending_gc=1 AND ref_count=0`，且不在任何读租约/`READY_PIN`/备份 pin 中；或 `state='missing'` 且有孤儿文件）。
2. 对候选哈希获取 **per-hash 文件门** `BlobFileGate`（可带超时；不得在持有写数据库事务时等待该门）。所有可能创建/覆盖/删除同一 hash 物理文件路径的操作（本地 ingest、fetch 完成 rename、GC unlink、eviction 物理删除）都必须先获取同一门。锁顺序固定为 **文件门 → 写队列**；写线程绝不获取文件门，禁止反向（避免死锁）。
3. 写线程在 `BEGIN IMMEDIATE` 中**复核** `pending_gc=1 && ref_count=0` 且无预约/租约，然后删除 `blobs` 行（或在仅驱逐场景保留行并标 missing）。复核失败即回滚、释放门、跳过。
4. 行删除提交后、释放文件门前删除对应 `blobs/<xx>/<hash>`（以及 outboard）。若 3/4 之间崩溃，留下无行孤儿文件；下次启动/定期 orphan sweep 清理。若删文件失败，行已删仍可由 orphan sweep 重试；不得反向“先删文件后删行”留下悬空 complete 行。
5. 读租约的存在使门/GC 跳过；`READY_PIN` 是短时控制面 pin，GC 必须尊重；`INGEST_RESERVATION` 同表受检。预约过期后可清理。
6. 启动对账把 `state='complete'` 但文件不存在的行改为 `missing`，把 `pending_gc=1 && ref_count=0` 的行继续清理，把 `.part` 与位图不一致的组视为缺失（§4.7.7）。**先校验、后暴露**：对启动后尚未验证完成的 `durable=0` 完整文件，数据面 `open_blob_path` 返回 `NOT_READY`。

**孤儿与临时文件**：

- `staging/blobs/<hash>.part` 只有在 `blobs` 有 partial 行时才可保留；没有对应行的 `.part` 在年龄超过启动宽限（避免刚写入尚未登记）后删除。孤儿清理必须与文件门协作，不得删除仍被读取/预约的对象。
- `staging/tasks/` 的孤儿以 `transfer_task_files` 非终态为准；启动时只删除没有对应任务/文件的目录，**不得**误删任务取消前仍需续传的位图/暂存。显式删除/终态任务才删其暂存。
- `blobs/` 与 `outboard/` 中无 DB 行且无活跃任务引用的文件是孤儿；启动/维护可按年龄清扫。`outboard` 是可重建缓存，孤儿清理不能影响 Blob 权威性。
- `BLOCKING_IO_PERMITS` 限制同时扫盘/清理量；orphan sweep 分批、可被取消、对单个大目录不得一次性 `read_dir` 全量载入内存（流式分批）。

---

### 4.7.6 FTS5：选择性索引、`rowid DESC` 有界候选窗口与查询 SQL

**索引对象**：`clipboard_items_fts(search_text)` 只索引 `clipboard_items.search_text`，内容表外部关联（`content='clipboard_items'`, `content_rowid='seq_id'`）。`search_text` 是纯文本摘要（含文本/富文本的截断摘要、FileList 文件名，或图像空/文件名），不是完整正文；因此 FTS 查询性能与内容大小解耦。

**规范化（写入与查询必须同一函数）**：

1. Unicode NFKC；
2. 大小写折叠（`to_lowercase`）；
3. 控制字符/换行/制表符折叠为单个空格，连续空白压成单个空格，两端去空白；
4. `search_text` 截断到 ≤4096 UTF-8 字节且不切断 UTF-8 字符（在字符边界截断）；`search query` ≤256 UTF-8 字节、至少 1 个 Unicode 标量值；
5. 查询为**字面子串**，不是用户可写的 FTS 语法；Core 构造 MATCH 操作数时必须将规范化查询整体加双引号并转义内部双引号（`"` → `""`）。任何 `AND/OR/NEAR/*` 等字符都按普通字符处理。
6. 查询 `<3` 个 Unicode 标量值时，trigram 分词器无法建立匹配三元组；此时必须使用 §下方“短查询回退”，不得返回伪造的全表结果，也不得把短查询当空结果静默处理。

**选择性更新（唯一允许的写入路径）**：

- `clipboard_items_fts` 只能由 §4.7.3 的触发器维护。`UPDATE` 必须只在确实要改 `search_text` 或 `is_deleted` 时把它们放进 SET 列表；pin、缓存、访问时间、preview、`preview_thumb_hash` 等 UPDATE 不得包含 `search_text` 或 `is_deleted`，因此触发器不会触发。`item_pin` 路径的 SQL 见 §4.7.4（B），它不触碰 `search_text` 或 FTS。
- 在触发器定义中，单条合并的 `clipboard_items_au`（`AFTER UPDATE OF search_text, is_deleted`）以 `(old.is_deleted <> new.is_deleted) OR (COALESCE(old.search_text, '') <> COALESCE(new.search_text, ''))` 为触发条件，并在单触发器内先按 `old.is_deleted = 0` 从 FTS 删除旧索引、再按 `new.is_deleted = 0` 插入新索引（在 SQLite 3.50.4 `trigram` 外部内容表下确保共享 trigram 更新及软删除均保持 `FTS5 integrity-check` 严密一致）。`AFTER INSERT` 与 `AFTER DELETE` 均仅在 `is_deleted = 0` 且 `search_text` 非空时维护 FTS。禁止在 store 代码里手写 FTS `'delete'`/插入，避免双写。
- 任何改 `search_text` 的语句都必须满足“没有变化就不写”以避免 WAL 写放大，例如 §4.7.4（D）的 `WHERE COALESCE(search_text,'') <> COALESCE(:new,'')`。删除/清空摘要也必须走 update，以触发 FTS 删除。
- 如将来需要新增“编辑摘要”同步 op：仍必须走同一触发器路径，并在能力协商/OpLog 版本中新增；不得绕过触发器。`clipboard_items_fts` 的 `rowid` 与外部表 `seq_id` 必须保持一一对应（不得把 FTS 表当普通表手工插入与 `clipboard_items` 不同步的行）。

**`list_history` 有界 keyset 查询（无 FTS）**：

```sql
SELECT ci.item_id, ci.space_id, ci.kind, ci.origin_device_id, ci.sort_ts_ms,
       ci.total_bytes, ci.preview_text, ci.preview_thumb_hash, ci.pinned, ci.created_ms
FROM clipboard_items AS ci
WHERE ci.space_id = :space_id
  AND ci.is_deleted = 0
  AND (:kind IS NULL OR ci.kind = :kind)
  AND (:origin IS NULL OR ci.origin_device_id = :origin)
  AND (:pinned_only = 0 OR ci.pinned = 1)
  AND (:from_ms IS NULL OR ci.sort_ts_ms >= :from_ms)
  AND (:to_ms IS NULL OR ci.sort_ts_ms < :to_ms)
  AND (:cursor_ts IS NULL OR ci.sort_ts_ms < :cursor_ts
       OR (ci.sort_ts_ms = :cursor_ts AND ci.item_id < :cursor_id))
ORDER BY ci.sort_ts_ms DESC, ci.item_id DESC
LIMIT :limit_plus_one;
```

- 先取 `limit+1` 判断是否还有下一页；随后用同一只读事务（或同一逻辑查询）按返回的 `item_id` 集合一次性加载 `item_representations JOIN blobs`（禁止 N+1），按 `(item_id, rep_index)` 排序组装。
- `cursor` 由上一页最后一条的 `(sort_ts_ms, item_id)` 构造；首次查询两个参数为 NULL。查询计划应使用 `idx_items_space_sort` 的范围扫描；`pinned_only` 需保证与索引/过滤一致（可以使用单独索引或过滤，但不得对全表做无界排序）。
- 返回前按 `MAX_CONTROL_DTO_BYTES` 做页字节预算；放入下一条会超限就停止并返回相应 cursor，不能截断该条目的表示列表。

**`search_history` 主查询（FTS5，`rowid DESC` 有界候选窗口）**：

```sql
WITH recent_matches AS MATERIALIZED (
    SELECT rowid AS rid
    FROM clipboard_items_fts
    WHERE clipboard_items_fts MATCH :fts_query     -- 已按上面规则加引号/转义的字面子串
    ORDER BY rowid DESC
    LIMIT :candidate_window                         -- 500..5000；默认取 search.candidate_window
)
SELECT ci.item_id, ci.space_id, ci.kind, ci.origin_device_id, ci.sort_ts_ms,
       ci.total_bytes, ci.preview_text, ci.preview_thumb_hash, ci.pinned, ci.created_ms
FROM recent_matches AS rm
JOIN clipboard_items AS ci ON ci.seq_id = rm.rid
WHERE ci.space_id = :space_id
  AND ci.is_deleted = 0
  AND (:kind IS NULL OR ci.kind = :kind)
  AND (:origin IS NULL OR ci.origin_device_id = :origin)
  AND (:pinned_only = 0 OR ci.pinned = 1)
  AND (:from_ms IS NULL OR ci.sort_ts_ms >= :from_ms)
  AND (:to_ms IS NULL OR ci.sort_ts_ms < :to_ms)
  AND (:cursor_ts IS NULL OR ci.sort_ts_ms < :cursor_ts
       OR (ci.sort_ts_ms = :cursor_ts AND ci.item_id < :cursor_id))
ORDER BY ci.sort_ts_ms DESC, ci.item_id DESC
LIMIT :limit_plus_one;
```

- 关键语义：
  - CTE **先**以 `rowid DESC` 取最多 `candidate_window` 个命中（最近插入的 FTS 行），再回主表做 `space/is_deleted/kind/origin/pinned/time/cursor` 过滤与时间排序。禁止把 `bm25` 与时间排序直接套在全表 FTS 命中集上做无界临时排序。
  - `candidate_window` 由调用方提供时限制在 500..5000，否则取 `profile_policy.search.candidate_window`（默认 2000）。`candidate_window` 是“每页查询的候选命中上限”，不是条目总数上限。
  - `window_exhausted`：在同一只读事务里对同一逻辑 CTE 计数（或等价的 `COUNT(*)`）判断其是否恰好取满 `candidate_window`。取满即 true；它保守表示“最近窗口可能仍有更老命中未被覆盖”，UI 应提示细化查询。未取满则 false。
  - 结果按 `(sort_ts_ms DESC, item_id DESC)` 排序；`next_cursor` 同上。页字节预算同 `list_history`；表示信息同样一次性批量加载。
  - 短查询（`<3` Unicode 标量值）必须使用**同一候选窗口**的最近条目回退，而不是扫描全表：先按 `(sort_ts_ms DESC, item_id DESC)` 取最近 `candidate_window` 条 live 项，再用 `instr(search_text, :needle) > 0` 过滤并做同样过滤；排序/分页/预算语义不变。该回退路径的 `window_exhausted` 以该最近窗口取满为 true。短查询回退只允许在候选窗口内有界执行。
- 候选窗口按 `rowid`（插入顺序）而不是按 `sort_ts_ms` 选取；这与“最近 500–2000 命中候选”的工程目标一致，也能在大多数剪贴板工作集上利用 FTS 的内部顺序。任何改变该语义的优化（例如新排序键）必须保留上面两段有界结构并重新基线化。
- `search_text` 空/NULL 的条目不会进入 FTS 索引；这是允许的（无安全摘要则不可通过 FTS 搜到）。UI 应引导用户拉取内容后由 Core/宿主刷新摘要，或使用 history 浏览；不得为了可搜索而把整份正文写进元数据。
- FTS 索引只保存摘要而非正文；因此搜索命中不代表正文已缓存。命中条目的表示可能仍是 `Missing`；`search_history` 返回的 `HistoryItem` 必须带每个表示的 `state`。

### 4.7.7 持久性、fsync 策略与启动对账

**写盘顺序（内容对象）**：

```text
接收/摄入 → staging 文件写入（流式 BLAKE3 + bao 验证/生成）
          → 分组验证（入站）或单遍计算（本地）
          → [周期检查点] fsync(staging 文件) → 写 blobs.verified_groups（Reliable）
          → 全部组完成：原子 rename 到 blobs/<xx>/<hash>（同卷）
          → 写 blobs.state='complete'（Reliable；大对象 durable=0）
          → [后台] fsync 文件 → 写 blobs.durable=1
```

- **小对象（≤ `FSYNC_THRESHOLD_BYTES` = 8 MiB）**：在标记 `complete` 前同步 `sync_all`（并按平台对目录 fsync/flush 目录项）；随后写事务置 `state='complete', durable=1`。绝大多数文本/小图走此路径，完成后即持久。
- **大对象（> 8 MiB）**：全部组验证后先原子 rename 并把 `state='complete', durable=0` 写入 DB；文件系统持久化由后台 fsync 队列补齐（有界队列；队列满时保留 `durable=0`，不做丢数据式的“直接标 1”）。fsync 成功后以 Reliable 写 `durable=1`；后台任务被取消/进程退出时 `durable=0` 保持，启动对账负责验证。
- **已验组检查点**：只把已经通过 bao 验证且已 fsync 的组写入 `blobs.verified_groups`。默认每累计 `8 MiB` 或每 `1000 ms` 做一次“fsync part → 写位图”的检查点；`Staging` 的未检查点组在崩溃后视为缺失并重新拉取。写入位图时若位图未变则跳过（避免 WAL 写放大）。**未 fsync 的组永不进入持久位图**。
- **原子 rename**：CAS `staging/blobs/<hash>.part` 与最终 `blobs/<xx>/<hash>` 必须位于同一文件系统卷（同一 Profile 内）；使用 `rename` 原子发布，不能跨卷。跨卷场景只允许定向任务落点（§4.9），CAS 永不做复制式提交。
- **Outboard**：本地对象 >16 KiB 在 ingest 时同一遍生成/落盘；远端对象可在后台按需生成（不得在 finalize 热路径为生成 Outboard 重读整文件）。Outboard 缺失是缓存缺失，不是内容失败；发送端可按需重建。≤16 KiB 永不生成 `.obao`。Outboard 写盘采用临时文件 + rename；不参与 `ref_count`/`pending_gc`，内容行清理时作为孤儿回收。
- **完整对象不二次全盘读**：接收 finalize 只在全组验证完成后发布，不重读整文件计算哈希；启动时仅对 `durable=0` 的完整对象做验证（或对 `partial` 做位图/尺寸校验）。这一规则是 §4.9 与 2 GB finalize < 50 ms 性能目标的基础。
- **Blob 服务**：在 `state='complete'` 且内容已通过必要验证后，`cb_data_open_blob_path` 可服务；`durable=0` 不阻止本进程使用，但崩溃后必须重新验证。启动对账未完成前，对该对象的 open 返回 `NOT_READY`（§4.6.2）。
- **数据库**：DB 事务提交使用 `synchronous=NORMAL`（§4.7.2）；内容持久性由上述文件 fsync + `durable` 保证。不得用 DB 的 WAL 提交状态替代 Blob 的 `durable` 语义。
- **删除**：物理删除顺序与 `pending_gc` 见 §4.7.5；删除后崩溃可能留下孤儿文件，由启动/定期 orphan sweep 处理；绝不能先删行/文件导致 DB 认为 complete 而文件不在。目录项 fsync 只在需要跨崩溃保留 rename/unlink 语义时执行，失败按 IO/Degraded 记录，不伪造成功。

**启动对账（与 §4.4.9 共同成立；此处给出对象级判定表）**：

| 持久化状态 | 文件情况 | 启动处理 |
|---|---|---|
| `complete, durable=1` | 文件存在、大小一致 | 直接可用；不重读、不重算 |
| `complete, durable=0` | 文件存在 | 后台/按需流式重算 BLAKE3；先标记内存 `verify_pending`，验证前不开放数据面；通过则 `durable=1`，失败/大小不符→`state='missing'`、清理不可信文件并记异常 |
| `complete`（任意 durable） | 文件不存在/大小不符 | 置 `state='missing'`（保留引用；条目表示显示 Missing）；按策略可重拉；若 ref_count=0 则 `pending_gc=1` |
| `partial` | `.part` 存在且与位图覆盖 | 只信任 `verified_groups` 中已 fsync 的组；其余组重拉；位图无效/越界→视为全缺失并丢弃不可信部分 |
| `partial` | 缺失/被截断 | 以位图与实际可用长度取交集；位图不能证明的内容视为缺失；不允许把截断文件直接当完整 |
| `missing` | 无文件/有孤儿文件 | 无文件保持 missing；有文件按 orphan sweep（文件门 + 年龄宽限）处理，绝不静默采纳未知字节 |
| `pending_gc=1 && ref_count=0` | 文件存在 | 按 §4.7.5 GC 协议复核后删除行/文件；有租约/备份 pin/验证中则跳过 |
| 无 DB 行的 `blobs/`/`outboard/` 文件 | 文件存在 | 孤儿清扫（年龄宽限、分批、受 `BLOCKING_IO_PERMITS` 限制）；若可能属于正在写入的摄入/提交则跳过 |
| `transfer_tasks` 非终态 | `staging/tasks` 存在/缺失 | 按 ADR-011 §5.7/§10.6 重放 intent/rename；`Running`→`Queued{reason:"app_restart"}`；不保留假内存连接 |
| `previews/`/`exports/` | 任意 | 派生缓存，可丢弃/重建；不影响启动成功与内容权威性 |

- 启动对账不执行全库 `VACUUM`；不重写 FTS；不修改参数化策略；不重建 API/密钥。启动对账的每个修复动作必须有结构化日志（含 hash/路径/原因），但不得打印正文。
- 若发现不变量破坏（例如 `ref_count` 与表示计数不一致、`complete` 行对应错误大小、`spaces` 包裹认证失败），进入 `CorruptData`/本地启动失败或 `Degraded(BlobStorage)`；不得用“重建空库”掩盖数据损坏。
- 备份/恢复的校验与导入是独立的维护流程（§4.5.8），不替代正常的启动对账；恢复后仍需启动对账。

---

## 4.8 混合同步：OpLog、Per-Origin Version Vector 与 Tombstone

### 4.8.1 同步模型、共享边界与通道

- **共享状态**：一个 `space_id` 的共享状态由「不可变 Blob + 追加式加密 OpLog」定义；`clipboard_items`/`item_representations` 是每台设备的本地投影，`oplog` 与 `sync_watermarks` 是同步账本。LAN 与未来云端共享同一 `space_id`、同一 OpLog 语义与同一 Blob 身份（明文 BLAKE3）；不另造两套协议。
- **只做 Trusted 对等同步**：不引入中心服务、不引入 `iroh-gossip`、不做跨 Space 的合并。设备通过 `cb/ctrl/1` 交换 OpLog/同步控制消息，通过 `cb/blob/1` 拉取字节；任务消息与剪贴板 OpLog 是两条独立业务，任务不写 OpLog。
- **Trust 与共享闸门**：
  - 剪贴板 OpLog（含状态向量与加密批次）只在 `Trusted` 且对应方向被允许时流动：A→B 需要 A 的 `share_to=true` **且** B 的 `accept_from=true`；B→A 反向对称。
  - `share_to`/`accept_from` 是**整条剪贴板同步通道**的闸门，不是按来源逐条过滤。同一 Space 内被双方 Trusted 的设备构成共享边界；A 的条目可经 C 的 OpLog 到达 B。若用户要停止共享，必须撤销信任或关闭方向闸门；关闭后已存在的数据不会自动从对端抹除（除非用户执行删除）。
  - 任务：发送方需要与对端的 `share_to`，接收方需要 `accept_from`（ADR-011 的硬闸门）；任务文件不走 OpLog，也不进入 `blobs`。
  - `PendingTrust` 不发/不收 OpLog / Blob 数据；`Unknown`/`Revoked` 直接拒绝。只在 Trusted 后才交换空间状态与 `SpaceKeyOffer`。
- **唯一共享范围**：当前默认只有一个 `space_id=default`；多 Space 与云端适配器留待后续扩展。同一账号的多设备必须先通过 §4.3 的信任与 SpaceKey 收敛，之后才能同步。
- **逻辑同步消息（语义；帧/字段编码由 [ClipBridge项目文档.md](ClipBridge项目文档.md) §2–§3 定义）**：

| 逻辑消息 | 方向 | 语义 |
|---|---|---|
| `OpLogVector { space_id, heads: [{ origin_id, max_seq }] }` | 双向 | 宣告某 `space_id` 下每个 `origin_id` 已连续持有的最大序号 `max_seq`（从 1 起连续无缺口；不包含密钥；`0` 或未出现即 0） |
| `OpLogBatch { space_id, space_key_id, ops: Vec<OpLogEntry> }` | 持有方 → 接收方 | 一组加密的 `OpLogEntry`；每批 `≤ 128` 个 op 且整帧 `≤ 256 KiB`；按 `origin_id` 升序、同 Origin `seq` 连续升序 |
| `OpLogAck { space_id, applied_heads, accepted, error_code? }` | 接收方 → 持有方 | 整批单事务原子提交确认或拒绝；失败不得部分推进 `sync_watermarks.max_origin_seq` |
| `SnapshotMeta`（`0x15`，预留） | 双向 | 保留给后续协商 `BIT4` 后使用；**当前不发送、不处理、不做 Compaction 或 Snapshot Rebase** |

- 这些消息的**帧层、握手、ALPN、重试与流复用**由 [ClipBridge项目文档.md](ClipBridge项目文档.md) §3.4 定义；Core 只实现语义状态机与数据约束。`OpLogBatch` 必须让心跳、策略、`TaskOffer`/`TaskReply` 保持响应，不得阻塞关键控制流。
- `OpLogVector`/`OpLogBatch`/`OpLogAck` 只在已建立认证、EKM 绑定、KeyConfirmation、`Trusted` 且空间密钥已收敛的会话上发送；对端变为非 `Trusted`/`Revoked` 时立即停止并丢弃未提交的临时状态。
- **同步执行体**：每个 `(peer, space)` 一个受 `TaskTracker` 监管的同步任务；以单写者事务提交；不得在控制面回调/网络接收循环中做长 DB 事务。同步的断线/重连只恢复水位与未确认区间，不改变信任或密钥。

### 4.8.2 `(origin_device_id, origin_seq)`、HLC 与版本向量

**Hybrid Logical Clock（HLC）**：

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hlc {
    pub ts_ms: i64,      // 逻辑物理时间（毫秒）
    pub counter: u32,    // 同一毫秒内的序号
}
// 全局总序：先 HLC（ts_ms, counter），再 origin_device_id 字符串字典序。
```

- 生成（唯一实现 `util::hlc`）：
  ```text
  send():
    now = util::time::now_ms()
    if now > last.ts_ms:       (ts, cnt) = (now, 0)
    else:                      (ts, cnt) = (last.ts_ms, last.counter + 1)
    if cnt overflows u32:      (ts, cnt) = (ts + 1, 0)
    last = (ts, cnt); return last
  observe(remote):
    if remote > local: local = remote
    // 下一次 send 必须严格大于已观察到的最大 HLC
  ```
  `now_ms()` 只能来自 `util::time`（可注入测试时钟）；不得用 `SystemTime::now` 直读。HLC 分配由轻量互斥/原子 CAS 串行化；同一 origin 的 HLC 必须严格递增，不允许回退。
- 持久化与恢复：启动时从本 Profile 的 `oplog`、`sync_watermarks` 及当前时钟取最大值作为 HLC 起点；同时读取本机 `origin_device_id` 的 `max_origin_seq`（无行则为 0），下一次本地操作分配 `origin_seq = max_origin_seq + 1`。重启后下一个 HLC 与 `origin_seq` 必须严格单调递增；不得用 `updated_ms` 代替。
- `item_id` 是 UUIDv7（时间有序、由 origin 生成），与 HLC 独立；`sort_ts_ms` 是条目 capture 时间（origin 的墙钟，用于展示/排序）；LWW 冲突裁决一律使用 HLC `(ts_ms, counter, origin_device_id)`，同步序列定位与去重一律使用 `(origin_device_id, origin_seq)`。
- `op_id` 格式：`"{origin_device_id}:{origin_seq}"`（或 `{origin_device_id}:{hlc_ts_ms}:{hlc_counter}` 与 `(space_id, origin_device_id, origin_seq)` 唯一约束协同）；线协议与本地落盘的权威操作身份键为 **`(origin_device_id, origin_seq)`**（`origin_seq >= 1`）。
- **Per-Origin Version Vector**：`sync_watermarks(space_id, origin_device_id)` 存储该 origin 已连续应用到本地状态的最大序号 `max_origin_seq`（`u64 >= 0`）及最近观察到的 `hlc_*`：
  - 对本地 origin：每次在单个 `BEGIN IMMEDIATE` 事务内写入本机 op 后同步推进 `max_origin_seq`；
  - 对远端 origin：在一批 `OpLogBatch` 完整事务提交后推进到该 batch 中该 origin 的连续最大 `origin_seq`；
  - `max_origin_seq` 只前进不后退（`max` 语义），不得跳过缺口，也不得因重放/重复 op 回退；
  - 没有行的 origin 视为 `max_origin_seq = 0`。
- **差集驱动交换**：双方各自发送 `OpLogVector`（宣告各自已知每个 Origin 的 `max_seq`）；持有方主动将对端欠缺区间的 `(peer_head[O], local_head[O]]` 密文打包进 `OpLogBatch` 推送，接收方整批事务原子应用后回发 `OpLogAck`。
- **单一账本决定**：**不做 OpLog Compaction、不做 Snapshot Rebase**（`BIT4 = 0`）；`oplog` 仅因离线 `SpaceKey` 收敛（§4.3.4）在同一事务内使用胜方 `SpaceKey` 原地重加密 `payload_blob`，绝不清空历史或重置 `max_origin_seq`。

### 4.8.3 OpLog 加密信封与操作载荷

**存储与线信封**：

```rust
// 本地 oplog 行的语义；payload_blob 与线协议 OpLogEntry.ciphertext 完全一致。
pub struct OplogEntry {
    pub op_id: String,              // 幂等索引（对应唯一约束）
    pub space_id: String,
    pub space_key_id: [u8; 16],     // 出站封装与收敛校对用 SpaceKey ID
    pub origin_device_id: String,   // 64 位小写 hex（对应线协议 32B origin_id）
    pub origin_seq: u64,            // >= 1；同一 origin 连续严格递增
    pub entity_type: String,        // item_upsert | item_pin | item_delete | (未来 blob_key)
    pub entity_id: String,          // 条目 id
    pub hlc: Hlc,
    pub payload_blob: Vec<u8>,      // 0x01 || nonce[24] || ciphertext || tag[16]
}
```

- 加密：`key = SpaceKey`（32B）；`XChaCha20-Poly1305`；nonce 24B CSPRNG 随机；**每次写入或重包均使用新随机 nonce，绝不复用**。
- AAD（逐字节对齐 [ClipBridge项目文档.md](ClipBridge项目文档.md) §3.4.4；不包含 `entity_type`/`entity_id` 便于未来云端零业务元信息转发）：

```text
aad = "cb-oplog"
   || u8(1)
   || u16be(len(space_id)) || space_id_utf8
   || space_key_id[16]
   || origin_id[32]
   || u64be(origin_seq)
   || i64be(hlc_ts_ms)
   || u32be(hlc_counter)
```

- 密文信封：`payload_blob = 0x01 || nonce[24] || ciphertext || tag[16]`；解密必须检查版本字节 `0x01`、最小长度（41B）、`space_key_id` 与本地当前权威密钥匹配，并校验 AEAD 与 AAD。`SpaceKey` 不符或 AEAD 失败 → 不得应用、不得推进 watermark，回发 `OpLogAck` 拒绝原因或断开并重新触发密钥收敛。
- **落盘即线协议加密，零重加密同步**：本地写入 `oplog.payload_blob` 时即用上述同一信封与 AAD 加密落盘；同步发送 `OpLogBatch` 时直接原样拷贝 `payload_blob` 与 `(origin_id, origin_seq, hlc_ts_ms, hlc_counter)`，无需解密重加密。未来 `SyncTransport` 上传云端亦只传密文与最小向量元数据，绝不上传明文 `entity_type`/`entity_id`。
- 明文 `OpBodyV1` 使用**规范化 CBOR**（RFC 8949 deterministic encoding，整数最短编码、map 键按确定顺序），统一版本号 `"v": 1`：

```cddl
OpBodyV1 = {
  "v": uint,                       ; = 1
  "entity_type": ("item_upsert" / "item_pin" / "item_delete" / tstr),
  "entity_id": tstr,               ; 条目 id；本版本为 item_id
  "body": { ... }                  ; 见下
}

ItemUpsertBody = {
  "kind": ("text" / "rich_text" / "image" / "file_list"),
  "sort_ts_ms": int,
  "total_bytes": uint,
  "preview_text": tstr / null,     ; ≤256 UTF-8 bytes
  "search_text": tstr / null,      ; ≤4096 UTF-8 bytes
  "representations": [
    {
      "rep_index": uint,
      "mime": tstr,
      "rel_name": tstr / null,
      "blake3_hex": tstr,
      "size_bytes": uint
    }
  ]
}

ItemPinBody = { "pinned": bool }
ItemDeleteBody = {}                 ; 空 map
```

- 约束：
  - `ItemUpsertBody.representations` 的 `rep_index` 必须连续 `0..n-1`；`rel_name` 仅在 `kind=file_list` 时非空（其它必须 null）；所有路径经 §4.7 的闸门；`blake3_hex` 由 `util::hash` 校验。
  - `ItemUpsertBody` 不含 `item_id`（由 `entity_id`）、不含 item origin（由 op 的 origin 决定）、不含 `preview_thumb_hash`（本机派生）、不含 pin 状态（pin 是独立 op）。`created_hlc` 取本 op 创建的 HLC。
  - 一个 `item_upsert` 的规范化 CBOR 明文不得大于 `MAX_OP_PAYLOAD_BYTES = 240 KiB`；超出在本地 ingest/构造时拒绝（`TooLarge`/`InvalidArgument`），不得截断表示。
  - `item_pin`/`item_delete` 的 body 固定；未知字段必须忽略（前向兼容），必要字段缺失/类型错误视为协议错误、不应用该 op。
  - 未知 `entity_type`：当前必须保留原始密文、`origin_seq` 与 HLC 元数据，按连续序列推进 `max_origin_seq` 但不修改本地投影，**不得丢弃、不得压缩**；离线 `SpaceKey` 收敛换密时亦只需用旧密钥解开外层 AEAD 后以胜方 `SpaceKey` 原封不动重包明文载荷（无需理解 `entity_type` 语义）。收到未知类型不得断开会话。
  - `blob_key` 是未来类型，当前不生成；若收到且本版本不理解，按上一项保留。
- **直接复制**：同步发送 `oplog.payload_blob` 原样（仍用 SpaceKey 加密）；发送端不需要解密/重加密，直接复制 `payload_blob`。
- **op 与状态**：`item_upsert` 创建 live 条目（内容不可变）；`item_pin` LWW 修改 pin；`item_delete` 创建/更新 tombstone。`item_delete` 对不存在的条目的 tombstone shell 规则见 §4.7.4。所有 op 的 `origin_device_id` 是此 op 的作者（不一定是条目最初作者）；`item_upsert` 的条目 origin 即该 op 的 origin。
- **本地生成**：所有本地复制/粘贴产生的条目、pin、delete 都在写事务内生成上述 op（分配递增 `origin_seq` 与 HLC），并推进该 space 的本地 origin watermark。远端应用时不得“重写”原始 op；保留原始 `(origin_device_id, origin_seq)` 与密文。
- **OpLog 保留**：`oplog.seq` 是本机插入序，不是跨设备顺序；当前不删除 `oplog` 行（无 Compaction）。`oplog` 的 `entity_type`/`entity_id` 列必须与解密后的 `OpBodyV1` 一致（若不一致，视为恶意/篡改，整批拒绝）。
- **搜索/摘要**：`search_text` 在 upsert body 中同步；本地派生刷新不写 OpLog（§4.7.4 D）。

---

### 4.8.4 同步流程、批量应用与断点恢复

**会话前提**：`Trusted`；双方 SpaceKey 摘要一致（若不一致先按 §4.3.4 收敛）；方向闸门 `share_to`/`accept_from` 允许；协议/能力协商完成。以下流程对每个 `space_id` 独立运行；两个方向对称执行。

```text
OpLogVector(space) ◄──────────────────────────────────────────────► OpLogVector(space)
   │                                                                   │
   └─ 持有方计算差集 (peer_head[O], local_head[O]] ──► OpLogBatch* ───► OpLogAck
         （≤128 ops / ≤256 KiB；按 origin_id 升序，同 origin seq 连续；整批单事务后 Ack）
```

**1）向量交换与差集推算**：

```text
local_head[O] = 本机 sync_watermarks 中 origin O 的 max_origin_seq（无行 = 0）
peer_head[O]  = 对端 OpLogVector 中 origin O 的 max_seq（未列出 = 0）
delta[O]      = (peer_head[O], local_head[O]]   // 仅当 local_head[O] > peer_head[O]
```

- 双方均支持全量冷启动回放：新设备首次加入时 `local_head` 全为 0，对端收到全零 `OpLogVector` 后按 Per-Origin 批次直接补齐全部加密 OpLog；不存在“落后即抛弃历史改发 Snapshot”的分支。
- 若双方向量完全相等，跳过。本地产生新 op 时，仅对已收敛且允许 `share_to` 的在线 `Trusted` 对端推送增量 `OpLogBatch`。

**2）批次切分与原子应用**：

- 发送方将差集切片为 `OpLogBatch`（每批 `≤ MAX_SYNC_BATCH_OPS = 128` 项且整帧序列化 `≤ 256 KiB`；至少 1 个 op）；按 `origin_id` 升序、同一 `origin_id` 按 `origin_seq` 连续升序填充，且受按 `(peer, space)` 单飞约束（等待上一批 `OpLogAck` 后再发下一批）。
- 接收方收到 `OpLogBatch` 后，先校验 `space_key_id == 当前权威 space_key_id`，再在**单个 `BEGIN IMMEDIATE` 写事务**内校验并应用整批：
  - 逐条校验 `(origin_id, seq)` 严格接续本机 `max_origin_seq + 1`（或已存在则验证同序号同内容幂等跳过，绝不允许跳跃缺口或同序号不同内容）；
  - 校验 AEAD / AAD / CBOR 载荷与路径大小约束；任一项失败则整批回滚、不推进 `sync_watermarks`，回发拒绝 `OpLogAck`。
- 整批提交成功后推进 `sync_watermarks.max_origin_seq`（及最高观测 HLC）并回发 `OpLogAck(accepted=true)`；`OpLogAck` 丢失导致重放时由 `(origin_device_id, origin_seq)` 幂等跳过。
- `share_to`/`accept_from` 在会话中被关闭或对端被 `Revoked`：立即停止新批次并丢弃未提交缓冲，已提交数据不回滚。

**3）Blob 拉取（延迟，不在 OpLog 中）**：

- 元数据同步只建立/确认表示（Blob 行状态可为 missing）；正文永远按需拉取。宿主调用 `ensure_representation_ready`（交互直通）或任务引擎拉取任务文件；两者共用 §4.9 引擎与 `cb/blob/1`。
- 发送端只对满足 `Trusted` + `share_to`（本机对该对端）且条目仍 live、Blob 属于该条目的请求提供字节；接收端 `accept_from` 不满足时不得发起拉取。越权/不存在用统一错误，不泄露“该 hash 是否存在”。
- `TransferRef::ClipboardBlob { item_id, blob_hash }` 的请求必须验证 `blob_hash` 是该 item 当前表示之一，且 item 未删除；不得接受任意 hash 读取。
- 数据结构/传输的内容身份仍是明文 BLAKE3；LAN 传输（`cb/blob/1`）用 §4.9 的明文 Bao 验证。元数据同步不承载 Blob 字节。

**4）事件与调度**：

- 每批提交后按需发 `ItemAdded`/`ItemUpdated`/`ItemDeleted`；冷启动全量回放若单批变更条目极多，可由 Core 对事件节流或提示界面按 `list_history` 重新对齐，**不使用 `HistoryReset`**。
- `SyncUpdated` 以 200 ms 合并；`StreamGap` 只用于事件队列溢出，不用于同步失败。同步失败走日志/健康/SyncUpdated(Error)，不影响本地 clipboard 功能。
- 信任撤销/会话关闭会取消同步任务；OpLog 已提交状态保持，watermark 不因断线推进。

### 4.8.5 合并与冲突裁决（确定性）

对每个来自 `item_upsert`/`item_pin`/`item_delete` 的 op，应用规则按以下**优先级**执行；不得由 UI/FFI 决定冲突：

1. **解码、序列连续性与幂等**：先验证 `space_key_id`、AEAD/AAD 与规范化 CBOR 格式；`(origin_device_id, origin_seq)` 若 `<= local_head[origin]`，核对密文/载荷一致性后幂等跳过（不得重复增引用/发事件，同序号内容冲突即协议错误）；若 `origin_seq == local_head[origin] + 1`，接续应用；若出现缺口（`> local_head[origin] + 1`），整批拒绝不应用。
2. **Tombstone Wins**：若 `entity_id` 已存在 tombstone：
   - `item_upsert`、`item_pin`：忽略（不复活、不改 pin）；
   - `item_delete`：幂等，`delete_hlc` 取现有与 newcomer 的最大值（若更大则更新 tombstone 行/必要的保留信息），不重建表示；
   - 这一规则与 HLC 大小无关，绝不接受“新 upsert 覆盖删除”。
3. **`item_upsert`（创建）**：
   - 本地无该 `item_id`：创建条目与表示，建立/递增 Blob 引用，写 `item_upsert` op（来自网络时也保留原密文行）；条目 `origin_device_id = op.origin`，`created_hlc = op.hlc`；
   - 本地已有 live 且 kind/表示集合（含 `rep_index` 顺序、`blake3_hex`、`size_bytes`、`mime`/`rel_name`）完全一致：幂等 no-op；
   - 本地已有 live 但内容/表示不同：**首次创建者胜**（UUIDv7 冲突在可信设备间应为不可能；记录协议/冲突日志、忽略 newcomer，不改引用，不推进该 op 之外的引用副作用）；
   - 本地仅有 tombstone shell：按 Tombstone Wins 忽略。
   - 不合法表示（越界 rep_index、FileList 缺少 rel_name、路径/哈希/大小非法、超过上限、payload >240 KiB）：拒绝该 op；批次内出现任一非法 op，整批回滚。
4. **`item_pin`（LWW）**：
   - 仅当条目 live 可应用；若条目不存在，op 保留在 `oplog` 中等待 upsert；若条目 tombstone，忽略并保留 op。
   - 比较键 `(hlc_ts_ms, hlc_counter, origin_device_id)`：只有严格更大者才更新 `pinned/pin_hlc_*/pin_origin_device_id`；相等或更小忽略。pin 的 op 写入/保留在 OpLog；LWW 胜者最终与所有设备一致。
   - 条目 upsert 到达时（此前已有 pending pin op），必须按 §4.7.4 的规则扫描该 `(space, entity_id)` 的 `oplog` 中可解密 `item_pin`，取最大键应用；不得丢失先到的合法 pin。
5. **`item_delete`**：
   - live → tombstone（清表示/引用/FTS/预览/pin，保留最小行，写 OpLog；§4.7.4 C）；
   - 不存在 → tombstone shell（§4.7.4 C）；不得因“本地没有”而忽略；
   - 已 tombstone → 幂等，必要时扩展 delete_hlc；不重建；
   - 任何 pin 在同一批/之后到达均不得复活。
6. **`item_upsert` 对已 live 条目的派生字段**：不因同步 op 更新 `preview_text`/`search_text`/`preview_thumb_hash`（内容不可变）；这些字段的更新由创建 op 携带或本地派生（§4.7.4 D）。因此远端收到 old upsert 不会把本地摘要改成不同权威值。
7. **未知/未来**：按 §4.8.3 保留、不应用、不压缩；能力协商与版本区间决定是否允许未知实体；任何未知实体不得触发条目删除或 watermark 跳过之外的写。
8. **提交顺序**：每个批次必须在同一事务内完成 OpLog 行插入、投影/引用/FTS、watermark 更新；提交后才发送 ack、产生事件。若事务失败，整个批次不生效；不得只推进一半 watermark。

**合并后的顺序与展示**：`list_history` 按 `(sort_ts_ms DESC, item_id DESC)`；合并冲突不使用 `sort_ts_ms`。pin 不改排序；delete 立即从列表/搜索移除（FTS 触发器）。

### 4.8.6 Tombstone 保留与后续扩展边界

- **单一永久账本**：**不执行 OpLog Compaction，也不执行 Snapshot Rebase**；每个空间维护一条按 `(origin_device_id, origin_seq)` 严格连续的加密 OpLog 链（以及对应的 `sync_watermarks.max_origin_seq` 版本向量）。新设备冷启动或离线设备久未联机后，均通过标准 `OpLogVector` ↔ `OpLogBatch` 增量回放直接补齐并原地收敛，绝不丢失第三方历史或改写原始操作序列。
- **Tombstone 最小 30 天保留窗口**：`TOMBSTONE_RETENTION_MS = 30 天` 是 Core 固定安全不变量（不得被 `profile_policy` 缩短）；只有删除发生超过 30 天后 `GcScope::Tombstones` 才可移除 `clipboard_items` 中的 tombstone 投影行。由于完整 `oplog` 中仍永久保留 `item_delete` 记录，后续重放全量操作链或迟到旧 op 均不会复活已删除条目。
- **后续扩展槽**：若未来剪贴板元数据日志体量达到需要跨端截断归档的阈值，可通过协商能力位 `BIT4` 与预留帧 `0x15 SnapshotMeta` 在后续协议中平滑引入快照校验点；当前协议恒置 `BIT4 = 0`，且拒绝发送或处理 `0x15` 之外的自定义快照消息。

### 4.8.7 云同步预留：`SyncTransport`、`blob_dek` 与密文哈希

- **当前不实现**云端同步；只在 `sync/cloud.rs` 保留接口与数据格式。云端路径必须复用同一 `space_id`、OpLog、watermarks 与不可变 Blob 语义；不得改变本地 Core 状态机、信任模型或现有表结构。M4 验收时实现自托管/S3 等适配器。
- 未来 `SyncTransport`（非 UniFFI 导出，内部 trait）提供：上传/拉取已加密的 OpLog 批次、上传/拉取密文 Blob 分块。它**不得**接触 `SpaceKey`、`AccountRootKey` 或明文 Blob；上传给远端的内容只有密文与最小版本/传输元数据。示意：

```rust
pub trait SyncTransport: Send + Sync {
    fn push_op_batches(&self, space_id: &str, batches: &[CipherOpBatch]) -> Result<(), SyncTransportError>;
    fn pull_op_batches(&self, space_id: &str, after: &[OriginWatermark], limit: usize)
        -> Result<Vec<CipherOpBatch>, SyncTransportError>;
    fn put_cipher_blob(&self, plan: &CipherUploadPlan, source: &mut dyn CipherSource)
        -> Result<RemoteCipherRef, SyncTransportError>;
    fn get_cipher_blob(&self, remote: &RemoteCipherRef, sink: &mut dyn CipherSink)
        -> Result<(), SyncTransportError>;
}
```

- **统一哈希 vs 云端密文哈希**：
  - 本地 CAS 与 LAN P2P（`cb/blob/1`）走**明文 BLAKE3 + bao-tree**：`blake3_hex` 明文 root，验证组 16 KiB；这是所有设备共享的内容身份与续传基础。
  - 未来云端上传对每个 Blob **每次上传**生成随机 32-byte `blob_dek`（CSPRNG），用 XChaCha20-Poly1305 按块加密明文；对**密文分块**计算 BLAKE3 + bao-tree（`BlockSize(4)`）用于远端传输完整性与续传；`blob_dek` 与明文 `blake3_hex`、密文大小/分块参数/密文 bao root/远端对象定位信息一起放在 **SpaceKey 加密的 OpLog `blob_key`** 记录中。云端对象名使用随机 id，不得使用明文哈希。
  - 上传时可重新生成 `blob_dek` 与密文对象（同内容再次上传得到不同密文），**禁止收敛加密/内容确定密钥**，避免同内容相等性侧信道与服务端去重推断。本地 Blob、LAN 校验与本地 `blob_key` 解密链**不因云端上传而改写**；云端仅作为额外不可信副本。下载时先通过 `SyncTransport` 的密文 bao 验证、再解密、再验证明文 `BLAKE3 == blake3_hex`，通过后才可写入本地 CAS。
  - 密文分块的 AEAD AAD 必须绑定 `blake3_hex`（明文身份）、分块索引与总块数；`blob_dek`/AAD 仅本地与设备间（经 SpaceKey 加密的 OpLog）可见。**`blob_dek` 只存于 SpaceKey 加密的 OpLog，绝不存于服务器元数据、设备配置或明文文件**。
  - `blob_key` 实体（OpLog body）字段草案：`blake3_hex`（明文 root，作 entity_id）、`blob_dek`（32B，bstr）、`chunk_size`、`ciphertext_size`、`ciphertext_blake3_hex`、`upload_id`/远端引用、`created_ms`。该类型当前只保留预留路径，不生成。
- OpLog 上传：`CipherOpBatch` 只携带已加密的 `oplog` 密文与必要的 `op_id`/HLC/版本向量元信息；`entity_type/entity_id` 等业务元数据若不在密文头中，则由适配器从本地加密载荷中取得，不以上述明文形式传给服务端。服务端无法解密 OpLog/Blob；云端适配器不持有密钥。
- 云端拉取与本地 OpLog 合并仍遵守 §4.8.4–§4.8.6（含 Tombstone Wins 与 30 天最小保留窗口）。云端的“删除”必须传播 `item_delete` 并遵守 30 天窗口；不能由服务端以元数据方式决定。`SyncTransport` 不得自行发明冲突策略。
- 适配器实现范围（M4）：自托管轻量服务、S3/WebDAV 等；只改 `sync/cloud.rs` 与适配器配置，不改 Core 表/状态机。没有云端账号时全功能离线可用。

---

## 4.9 统一字节传输引擎（BLAKE3 + bao-tree）

### 4.9.1 位置与唯一接缝

`cb_core::transfer` 是 L1 的**零业务语义字节搬运引擎**；剪贴板 Lazy Fetch（`domain::clipboard`）与定向文件任务（`domain::tasks`）共享同一份引擎、同一校验、同一续传与同一自适应并发。引擎不查 `clipboard_items`/`transfer_tasks`，不连 iroh 会话，不持有任务状态；它只通过以下三个类型与上层交互（与 [architecture.md](docs/architecture.md) §4.1 一致）：

```rust
pub type ItemId = String;
pub type TaskId = String;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Blake3Hash(pub [u8; 32]);

/// 传输对象标识：引擎不解释业务含义，只透传给 Source/Sink 与进度事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferRef {
    ClipboardBlob { item_id: ItemId, blob_hash: Blake3Hash },
    TaskFile      { task_id: TaskId, file_index: u32, blob_hash: Blake3Hash },
}

/// 发送端字节源：提供文件/Blob 读取句柄与可选 bao Outboard 读取器。
pub trait ByteSource: Send + Sync {
    fn open_read(&self, target: &TransferRef) -> TransferResult<SourceHandle>;
}

/// 接收端落点：提供暂存/校验写入句柄，及验证完成后的原子提交动作。
pub trait ByteSink: Send + Sync {
    fn prepare_staging(&self, target: &TransferRef, total_len: u64) -> TransferResult<StagingHandle>;
    fn commit_verified(&self, target: &TransferRef, staging: StagingHandle) -> TransferResult<CommittedLocation>;
}

pub type TransferResult<T> = Result<T, TransferError>;
```

- `TransferRef` 只有上述两个业务分支；未来“多源下载”仍使用同一枚举与同一 `ByteSource`/`ByteSink`，不新增第三种业务接缝。云端密文 Blob 等**不是** `TransferRef` 的分支：它们由各自适配器处理。
- `ByteSource::open_read` 必须完成发送端授权与源校验（见 §4.9.5）；`prepare_staging` 必须加载已有的**持久已验组位图**并返回可续传句柄；`commit_verified` 只接受全部组已验真的句柄，并负责最终发布（CAS 或任务目标目录）。引擎不保证提交前数据已经 fsync；它负责调用 `StagingHandle::checkpoint`/commit 契约。
- `SourceHandle` / `StagingHandle` 是内部类型（不进 UniFFI），允许方法阻塞文件 IO；引擎必须通过阻塞池/CPU 槽位调用它们，不在 async worker 上直接阻塞。

```rust
pub struct SourceHandle {
    pub root_hash: Blake3Hash,
    pub total_len: u64,
    pub has_outboard: bool,             // 仅 >16 KiB 为 true
    // 内部：文件句柄 / Outboard reader / 源校验状态
}

impl SourceHandle {
    /// 读取一个 16 KiB 验证组的数据与 bao 证明；尾组长度可短；≤16 KiB 对象为单组且 proof=None。
    /// 可阻塞（文件 IO）；发送端引擎在阻塞/CPU 上下文中调用。
    pub fn read_group(&mut self, group_index: u64) -> TransferResult<SourceGroup>;
}

pub struct SourceGroup {
    pub index: u64,
    pub data: Vec<u8>,                  // 实际长度 ≤16 KiB
    pub proof: Option<BaoProof>,        // >16 KiB 时对应该组的切片证明
    pub is_tail: bool,
}

pub struct StagingHandle {
    pub target: TransferRef,
    pub root_hash: Blake3Hash,
    pub total_len: u64,
    pub staging_path: std::path::PathBuf,
    // 内部：durable 位图、当前内存已验组、写入/fsync/DB 句柄
}

impl StagingHandle {
    /// 已持久化（fsync 后写入 DB）的 16 KiB 已验组位图；prepare 时从 DB 加载。
    pub fn durable_verified(&self) -> &GroupBitmap;
    /// 读取当前已验证（含尚未持久化）的组，用于进度/裁剪本传输的缺失区间。
    pub fn verified(&self) -> &GroupBitmap;
    /// 将已验组（数据已由引擎验证）定位写入 staging 文件；不重复写已 durable 的组。
    /// 可由多个流并发调用；实现按组偏移原子写入并保护位图。
    pub fn write_group(&self, group_index: u64, data: &[u8]) -> TransferResult<()>;
    /// 记录一个组已验证（内存位图）；持久化由下一次 checkpoint 完成；不得把未验证的组标记为 verified。
    pub fn mark_verified(&self, group_index: u64) -> TransferResult<()>;
    /// fsync staging 文件，然后把当前已验证组并入 durable 位图并写 DB（Reliable）。
    /// 并发调用须串行化；执行期间新验证的组不得被提前标为 durable。
    pub fn checkpoint(&self) -> TransferResult<()>;
}

pub struct CommittedLocation {
    pub target: TransferRef,
    pub root_hash: Blake3Hash,
    pub path: std::path::PathBuf,
    pub size_bytes: u64,
    pub durable: bool,                  // 发布时是否已同步 fsync；大对象可为 false（后台补）
}

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("invalid target")] InvalidTarget,
    #[error("not permitted")] Denied,
    #[error("source unavailable")] SourceUnavailable,
    #[error("source changed")] SourceChanged,
    #[error("verification failed")] VerifyFailed,
    #[error("protocol error")] Protocol,
    #[error("io error: {0}")] Io(String),
    #[error("storage full")] StorageFull,
    #[error("unsupported capability")] Unsupported,
    #[error("canceled")] Canceled,
    #[error("timeout")] Timeout,
    #[error("internal: {0}")] Internal(String),
}
```

- `TransferError` 是引擎内部错误；`domain::tasks` 按 ADR-011 映射到 `TaskErrorCode`：`SourceChanged → TASK_SOURCE_CHANGED`、`VerifyFailed → TASK_VERIFY_FAILED`、`StorageFull → TASK_NO_SPACE`、`Unsupported → TASK_UNSUPPORTED`、`Denied → TASK_DENIED`；`Protocol`/`Io`/`Timeout` 属于传输/存储失败，由任务层按其既有 error_code 分类或保持可重试，不新增未定义的任务错误码；`ByteSource::open_read` 的 `Denied` 不得泄露对端 hash 存在性。
- `StagingHandle::verified/durable_verified` 的位图格式与 §4.7.5 相同：LSB 优先、第 `i` 组在第 `i/8` 字节第 `i%8` 位；对空对象（`total_len=0`）定义组数 `max(1, ceil(total_len/16384)) = 1` 以满足“空文件也完成一次验证”；其单个组的长度为 0、root 为 BLAKE3(空)；`has_outboard=false`，位图在该情形用 1 位。消费端/文件层必须对空对象有明确支持，不得把它当“无组”跳过提交。
- 引擎不负责分配 `transfer_id` 之外的业务 id；`transfer_id` 由接收方为一次尝试生成并在该次尝试的流之间共享；接收方以 `(target, blob_hash, transfer_id)` 幂等。任务级对账仍用 ADR-011 的 `task_id/file_index/blake3_hex`。
- **接收方拉取**为唯一方向（ADR-011 §4.1）：发送端只按 `BlobRequest` 提供证明与数据；接收端按已验证组位图决定缺什么；不允许发送方单方面推字节。

### 4.9.2 BLAKE3 + bao-tree 验证与全路径安全续传

- **算法与粒度**：内容身份 = BLAKE3 Root Hash（32B）。采用 `bao-tree 0.16`；`BlockSize(4)` 表示 16 个 1 KiB BLAKE3 叶块组成一个 **16 KiB 验证组**；尾组可短于 16 KiB。根哈希是整个文件的 BLAKE3 root。
- **≤16 KiB 零 Outboard**：内容大小 **≤ 16 KiB**（含恰好 16 KiB）不生成、不要求 `.obao`；接收方用整文件 BLAKE3 验证。单个组的数据即全部内容，proof 为 None；发送与续传按“组 0”管理。大多数剪贴板文本走此路径。
- **>16 KiB**：生成/使用 bao Outboard；接收方对每个 16 KiB 组验证 bao 切片证明，**任何 1 字节篡改在 16 KiB 粒度立即中止**；不得先写入完整文件再整文件哈希。证明必须由 Root Hash + 组数据验证；非法/超长证明立即断流并记 `VerifyFailed`/`Protocol`。
- **边收边验**：接收循环消费 `bao-tree 0.16` 切片解码流，对每个已验 16 KiB 验证组核对 Root Hash 与期望字节长度 → 调 `StagingHandle::write_group`（已验证数据） → `mark_verified`。可以并发写不重叠的组偏移；写入顺序不等于组序。不得把未验证字节写入最终 published 位置；暂存可以写但不得提交。
- **全路径统一续传**：所有路径（剪贴板 CAS、定向任务）均按 16 KiB 已验证组位图续传；不使用单 offset 续传或 sidecar 文件。缺少的组以 `ChunkRange` 集合请求；已 durable 的组在重启后可直接信任（按 §4.9.2 的 checkpoint 规则）。多流乱序写入产生稀疏文件是允许的；**提交前必须所有组已验真**，所以不会拼出“中间是零”的文件。
- **持久化位图可信边界**：`StagingHandle::durable_verified()` 只包含已经 fsync 数据并写入 DB 的组；`verified()` 还包括内存中已验真但尚未 fsync 的组。收端可继续使用内存已验组加速本次运行，但进程崩溃后只有 durable 组在重启时被信任；其余组重拉。checkpoint 的写入顺序必须是“fsync 数据文件 → 写 DB 位图”；不得反过来。默认每 8 MiB 或每 1000 ms 检查点；`commit_verified` 前可以再 checkpoint 一次，但大对象 finalize 不要求同步 fsync 整个文件（见 §4.9 的 finalize 例外）。
- **写完全部组即验证完成**：完成条件 = 位图覆盖全部 `group_count` 组（包括尾组/空对象组）；`ByteSink::commit_verified` 由引擎仅在此时调用。提交不再重读整文件算哈希；这同时满足“写完即验真”和“2 GB finalize < 50 ms（不含最终后台 fsync）”。对 ≤16 KiB 小对象，验证即 BLAKE3 内存/流式一次；不引入 outboard。
- **Outboard 可重建**：`.obao` 是可丢弃缓存；本地源在 ingest 时同一遍生成，远端缓存可在首次作为发送源/需要证明时按需生成或后台生成；接收方验证不需要本地 Outboard（证明已随组携带）。生成必须走 CPU 槽位（大块 BLAKE3 + Outboard），不得在 async 网络循环里重读大文件。Outboard 与内容同目录约定 `<outboard>/<xx>/<hash>.obao`；其缺失不是内容错误。
- **接收端不信任发送端**：`bao-tree 0.16` 切片解码器按组边界对照 `blake3_hash` 与期望字节长度即时校验；同一组重复数据若已验证且字节一致则忽略（多源未来），不一致或流提前截断/校验异常则 `VerifyFailed`。范围偏移/长度须 16 KiB 对齐（尾组除外）且不得覆盖越界/未对齐请求；发送端拒绝非法范围。
- **发送端源校验**：`ByteSource::open_read` 检查授权、条目/任务存在、Blob/源文件存在、`root_hash` 与长度匹配；对任务文件按 `(size, mtime)` 记录并在重试/每次打开时验证，变化 → `SourceChanged`（映射 `TASK_SOURCE_CHANGED`）；打开/读取文件失败 → `SourceUnavailable`/`Io`。对端给出的任何路径不得用于本地读取（ADR-011 F1 原则）；发送端只读创建任务/条目时登记的本地文件/Blob。
- **不做跨设备内容哈希探测**：不存在“若对端有此 hash 就跳过/发送”的协议；`BlobRequest` 只针对已知条目/任务的合法表示，未授权 hash 的拒绝与不存在不可区分。禁止 `blob_hash` 预言机。

### 4.9.3 区间、流配额与两位消费者

**传输计划与区间**：

- 接收方从 `ByteSink::prepare_staging(target, total_len)` 取得 `StagingHandle`（含 durable 位图与总长），计算 `group_count` 与缺失组；把缺失组按连续区间组织成 `ChunkRange { offset, length }`，每区间 16 KiB 对齐（最后一个尾组可短）。区间长度上限 `MAX_RANGE_BYTES = 16 MiB`（1024 个组）；实际请求由接收方按 RTT/在途/并发自适应切分，但**绝不以单 offset 续传**，始终以缺失组集合为准。
- **单个合并 `ChunkRanges` 切片编码流（逐字对齐 [ClipBridge项目文档.md](ClipBridge项目文档.md) §3.5）**：每条 `cb/blob/1` bidi 流上，接收方发送携带 `session_proof`（由 `blob_auth_key` 计算，详见 §3.5.1）与有序互不重叠 16 KiB 对齐 `chunk_ranges` 的 `BlobRequest`；发送方校验双方 `Trusted`、`share_to` / `accept_from` 与 `session_proof` 后，先返回 `BlobResponse`，随后将 `chunk_ranges` 合并为一个 **`bao-tree 0.16` `ChunkRanges` 集合**并写出**单个连续的 `bao-tree 0.16` 标准切片编码流**直抵流 FIN，**绝不存在任何自定义逐组帧（无每组包头/长度前缀/CBOR 包装）**。接收端以相同的 `ChunkRanges`、`size_bytes`、`BlockSize(4)` 与 `blake3_hash` 调用 `bao-tree 0.16` 解码器流式验真，按 16 KiB 验证组边界定位写入 `StagingHandle` 并推进位图；**0 字节对象**（`size_bytes == 0` 对应固定空 BLAKE3 哈希）在本地直接提交，**永不发起 `cb/blob/1` 请求**。
- 区间调度按缺失组的连续段（fragments）划分；流结束可复用为下一个区间的流；单传输同时最多 6 条流、单会话最多 24 条（`MAX_STREAMS_PER_TRANSFER=6`、`MAX_STREAMS_PER_SESSION=24`）。会话级额满时，交互传输优先。

**完整性与重试**：

- 单个区间失败（流 reset、空闲超时、证明失败）时，保留已提交的 durable 组；未提交的组丢弃/重写；按同一缺失区间重试，每区间最多 3 次；连续 3 次失败或验证失败则：
- 剪贴板：该 `fetch_id` 的终态由 `FetchFailed` 事件交付，保留位图供下次 `ensure`；不把已验组丢弃；
  - 任务：交给 `domain::tasks` 决定重排/退避/失败（任务不因一次区间失败变 `Failed`；可按 ADR-011 回 `Queued` 重试）；`SourceChanged`/`VerifyFailed` 映射任务错误码。
- 连续失败/校验失败降低并发（§4.9.4）；发送端不完整/源变化必须返回错误，接收端不以“已下载字节数”当完整性；只有组位图覆盖全部组才提交。
- 空闲超时 `TRANSFER_IDLE_TIMEOUT_MS=30s`；finalize 的提交/rename 上限 `TASK_FINALIZE_TIMEOUT_MS=30s`（任务）；任务整体无进展由 `domain::tasks` 在 30 min 后处理（ADR-011）。剪贴板交互获取由 `LAZY_FETCH_TIMEOUT_MS` 产生终态 `FetchFailed{Timeout}`，Shell 可用 `cancel_fetch(fetch_id)` 提前取消。
- 取消：`CancelToken` 逐级传播到所有流；取消不删除已验证/staging 数据（除非用户明确删除条目/任务）；`finish_transfer` 是唯一收口（释放 permits、事件、暂存处理由 Sink/Domain 决定）。取消/断线不得留下发布到目标目录的半文件。

**流配额与交互优先（对齐 ADR-011）**：

| 资源 | 上限 | 说明 |
|---|---:|---|
| 每传输流数 | 1..6（自适应） | 上限固定；由 §4.9.4 控制，不由任务层覆盖 |
| 每会话流数 | 24 | 所有传输共用；其中 2 条**预留**给交互 |
| 交互预留 | 2 | 剪贴板 Lazy Fetch 优先；任务流不得占用这 2 条 |
| 任务并发文件 | 全局 2、每 peer 1 | 由 `domain::tasks` 单队列控制（ADR-011），不属于引擎 |
| 剪贴板调度 | 直通，不经过任务队列 | `clipboard::fetch` 直接调用引擎，Priority=Interactive |

- **剪贴板交互直通**：`ensure_representation_ready` 触发的传输直接进入引擎，带最高优先级；不排入 `domain::tasks`，不持有任务状态；它对流配额的抢占只影响**尚未验证完成的 task 区间**，通过流 reset + 任务回 `Queued`（保留位图）实现，不算任务失败。保证用户粘贴的首字节延迟；在 1 个大任务与连续粘贴的场景，交互 p95 不劣化。
- **任务单队列**：`domain::tasks` 按 ADR-011 调度（全局最多 2 个文件在传、每 peer 1 个；单队列，不做优先级车道）；交互流饱和/被抢占时，任务调度器暂停派发并退避重试（`Queued` + 原因），而不是把任务标 `Failed`。任务层不持有流/证明/区间逻辑，只消费引擎结果。
- 会话断开、网络重建、QNT/QUIC Multipath 路径切换：引擎中止未完成流并把结果交由上层；任务回 `Queued`、剪贴板 `ensure` 可重试；已 durable 组保留。不将路径切换误判为内容校验失败。
- `TransferState` 的内部状态机只在 `transfer` 内迁移：`Planned → Streaming → Finalizing → Committed`（或 `Failed`/`Cancelled`）；每次迁移必须可观测；任务层只映射最终结果/进度，不得改写该状态机。唯一 Endpoint 与 QNT/Multipath 由 mesh/iroh 承担，不在应用层做多连接分片。

### 4.9.4 1–6 条并发流的自适应升降级算法

**冷启动档位**（参考 ADR-002 的实证理念，按 16 KiB 组适配；不是任务层参数）：

| 条件 | 初始流数 N |
|---|---:|
| `total_len < 8 MiB` | 1 |
| `total_len ≥ 8 MiB` 且 `srtt < 20 ms` | 1（LAN 冷启动保守；可由后续探针证明收益再加） |
| `20 ms ≤ srtt < 80 ms` | 2 |
| `srtt ≥ 80 ms` | 3（若可用缺失区间与剩余量支持；上限 6） |

- 最大 `N = min(6, MAX_STREAMS_PER_TRANSFER, 可用缺失区间数, 会话剩余流配额)`；交互预留之外可用配额不足时，任务流按优先/回退处理。`total_len < 8 MiB` 不启用多流；探针只在剩余未验组 `> 16 MiB` 时启用，避免小文件抖动。
- **信号**：`srtt`（平滑 RTT）、窗口 goodput、丢包/重传率、发送阻塞占比（发送 `write` 等待超过 srtt 的比例）；尽量来自 iroh/noq 连接统计/应用窗口计数，不靠额外探测包。无统计接口时以“每 200 ms 应用层已验字节/在途时间”和重试/超时代替，但公式语义不变。
- **评估窗口**：`T = clamp(4 × srtt, 300 ms, 2 s)`；每次调整后至少等一个窗口（滞回）；冷却 `2T`。
- **升级（探针）**：若还有 `> 16 MiB` 未验组、`N < 6` 且未标记 `ceiling_reached`：
  1. 在下一窗口开始时 `N' = N + 1`（新开一条流；仅在缺失区间足够时分派）；
  2. 观察下一个窗口的聚合 goodput `g_new`，与升级前基线 `g_old` 比较；
  3. `gain = (g_new - g_old) / g_old`；`gain > 8%` → 接受并继续探针；否则 `N = N - 1` 并标记 `ceiling_reached`（本传输不再上探），避免抖动。
- **升级（发送窗饱和）**：若“发送阻塞占比 > 40%”且 `N < 6`，允许 `N += 1`（不受 gain 探针限制，但仍受会话配额/缺失区间/上限约束）。
- **降级**：若丢包率 `> 1%` 或 `srtt > 2.5 × srtt_baseline`：`N = max(1, N-1)`，冷却 `2T`，并降低后续 probe 频率；若某流连续 3 次超时/重传激增，也 `N = max(1,N-1)`，该流区间重试。降级不得丢弃已 durable 组。
- **特殊情形**：`ceiling_reached` 后仍遇丢包可继续降级；`N` 不允许低于 1；总在途字节受会话/传输预算约束；`total_len` 剩余不足以支持多条流时把新流仅用于剩余组，不空闲占流。
- **上界/下界**：N∈[1,6]；任务层不得设置流数/窗口；交互预留在会话级优先。该控制器无持久化 peer profile（不新增表）；同一传输内收敛，重连重新从冷启动档位开始。
- **单流优先场景**：LAN (`srtt<20ms`) 通常停在 N=1；小文件/尾段不上探；多源场景下，控制器可把不同缺失区间分配给不同源，但每源每传输仍 ≤6、总会话 ≤24。

### 4.9.5 源/Sink 的业务职责（引擎之外）

- **`ClipboardSource`（发送端）**：由 `domain::clipboard` 实现 `ByteSource`。`open_read(ClipboardBlob{item_id,blob_hash})` 必须：
  - 验证对端与条目/表示存在、条目未删除、本端对该对端 `share_to`、`blob_hash` 是条目的表示之一；
  - 从本地 CAS 打开（`state='complete'`；若 missing/partial 则 `SourceUnavailable`）；必要时生成/重建 Outboard；
  - 不接收对端提供的路径/名称；不将 `rel_name` 用于本地读取。
- **`ClipboardBlobSink`（接收端）**：由 `domain::clipboard` 实现 `ByteSink`。
  - `prepare_staging`：打开/创建 `staging/blobs/<hash>.part`，从 `blobs.verified_groups` 加载 durable 位图；若 Blob 已是 complete 则返回“已完成”句柄/快速路径（引擎不重复下载）；
  - 引擎完成后 `commit_verified`：校验所有组、原子 rename 到 CAS、写 `state='complete'`/引用变更/`durable`（按 §4.7.7）；更新条目表示状态并发出 `RepresentationReady`/`FetchProgress`（或由 domain 在提交后发）。`pending_gc`/读租约/文件门在此事务协调。
- **`TaskSource` / `TaskSink`**：由 `domain::tasks` 实现；`TaskSource` 只读创建任务时登记的本地路径并按 `(size,mtime)` 检查；`TaskSink` 使用 `staging/tasks/<task_id>/<file_index>.part`，`commit_verified` 执行 ADR-011 的提交顺序（intent → 必要时复制到同卷临时文件 → fsync → 原子 rename → DB 完成 → `TaskFileDone`）；跨卷复制失败不留下半文件；`StorageFull → TASK_NO_SPACE`。任务目标目录来自 `transfer_tasks.destination_root` 快照，不由对端 offer 指定。
- **进度**：引擎向调用方返回/上报 `bytes_done/total_bytes`（以已验证组字节计；不把未验字节谎报为完成）；`domain::clipboard`/`domain::tasks` 负责转换为 `FetchProgress`/`TransferProgress`（200 ms 合并）和 `TaskUpdated`。任务传输期间不得阻塞控制面查询/心跳（ALPN 物理分离 + 独立流）。
- **失败落点**：`ByteSink::commit_verified` 的失败不发布目标；任务按 ADR-011 的终态/重试规则处理；剪贴板 `commit` 失败保留 partial/已验组，等待重试或 GC。引擎不决定任务 `Failed`。
- **落盘与数据库协调**：Sink 的 `checkpoint`/commit 必须遵守 §4.7.5/§4.7.7：DB 变更与文件 rename/fsync 用 intent/完成两步，不在 SQLite 事务内做长 IO；文件门在物理写/删时持有。引擎不得绕过 Sink 自行发布文件。

### 4.9.6 多源下载预留（当前不启用）

- 同一 `Blake3Hash` 可能有多个在线 Trusted 且持有所需区间的发送源；引擎的计划类型预留 `Vec<SourceChoice>`（每个 source 关联一个 peer/EndpointId），允许把**互不重叠的缺失 `ChunkRange`** 分配给不同源并行拉取：
  ```rust
  pub struct SourceChoice {
      pub endpoint_id: String,            // 仅用于选择/遥测；引擎不信任它做校验
      pub source: std::sync::Arc<dyn ByteSource>,
      pub max_parallel_ranges: u16,
  }
  ```
- 当前每个传输只使用一个源（剪贴板：当前/首个可用的 Trusted 持有者；任务：创建任务时的对端）；多源调度不改变 `ByteSink`/已验组/水位/状态机，只需扩展任务层的数据源选择。多源下同一组冲突以“已验证字节一致”为准；不一致 `VerifyFailed`。不得向不同源泄露超出其授权范围的请求。
- 不实现多连接/多 Endpoint 分片；路径并发由 iroh 的 QNT/QUIC Multipath 承担。多源只在既有单 Endpoint 邻接范围内选择源。

---

## 4.10 `profile_policy` 全量策略

### 4.10.1 策略模型、DTO 与全量键表

`profile_policy(key, value_json, updated_ms)` 是 Core 唯一策略真相源。每个业务键一行、值为其 JSON 表示；`get_policy` 聚合为强类型 `ProfilePolicy` 的内存快照，`update_policy` 以**分节替换**方式写入。Shell 不维护影子字段，界面必须由 `get_policy` 与 `PolicyUpdated` 渲染。

```rust
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct CapturePolicy { pub enabled: bool, pub max_files_per_list: u32 }

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct LimitsPolicy {
    pub soft_text_bytes: u64, pub soft_image_bytes: u64, pub soft_file_total_bytes: u64,
    pub hard_text_bytes: u64, pub hard_image_bytes: u64, pub hard_file_total_bytes: u64,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HistoryPolicy { pub max_items: u32, pub max_age_days: u32 }

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct CachePolicy { pub max_bytes: u64 }

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct SearchPolicy { pub candidate_window: u32 }

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct TransferPolicy {
    pub accept_policy: TransferAcceptPolicy,
    pub download_dir: String,
    pub max_task_files: u32,
    pub max_task_file_bytes: u64,
    pub max_task_bytes: u64,
    pub max_pending_incoming_bytes: u64,
    pub parallel_files_global: u32,
    pub completed_retention_days: u32,
    pub completed_max_records: u32,
    pub name_conflict_policy: NameConflictPolicy,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct TrustPolicy { pub policy: TrustPolicyMode }

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct SyncPolicy { pub enabled: bool }

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct PeersPolicy { pub default_share_to: bool, pub default_accept_from: bool }

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct ProfilePolicy {
    pub capture: CapturePolicy,
    pub limits: LimitsPolicy,
    pub history: HistoryPolicy,
    pub cache: CachePolicy,
    pub search: SearchPolicy,
    pub transfer: TransferPolicy,
    pub trust: TrustPolicy,
    pub sync: SyncPolicy,
    pub peers: PeersPolicy,
    pub network: NetworkPolicy,
    pub log_level: LogLevel,
}

/// 分节替换：每个提供的节整体替换，未提供节保持不变；任一节校验失败则整包回滚。
#[derive(uniffi::Record, Clone, Debug, Default, PartialEq, Eq)]
pub struct PolicyPatch {
    pub capture: Option<CapturePolicy>,
    pub limits: Option<LimitsPolicy>,
    pub history: Option<HistoryPolicy>,
    pub cache: Option<CachePolicy>,
    pub search: Option<SearchPolicy>,
    pub transfer: Option<TransferPolicy>,
    pub trust: Option<TrustPolicy>,
    pub sync: Option<SyncPolicy>,
    pub peers: Option<PeersPolicy>,
    pub network: Option<NetworkPolicy>,
    pub log_level: Option<LogLevel>,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferAcceptPolicy { ManualApprove, AutoAcceptTrusted }

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustPolicyMode { ManualApprove, AutoTrustSameAccount }

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameConflictPolicy { AutoSuffix, Reject }
```

**全量键表**（`profile_policy` 的业务键；每行对应 `value_json` 的类型与校验）：

| 键 | 类型 | 默认值 | 校验范围 / 约束 | 热更新副作用（下一个操作生效，不回溯破坏已有数据） |
|---|---|---|---|---|
| `capture.enabled` | bool | `true` | 无 | 后续 `ingest_clipboard_meta` 在 false 时返回 `PolicyDenied`；Shell 可据 `PolicyUpdated` 停/启剪贴板监听；不影响已存在条目、远端 OpLog 同步或任务。 |
| `capture.max_files_per_list` | u32 | 128 | 1..=512 | 后续**本机 ingest**的 FileList 表示数量上限；超出拒绝/需拆分；不影响已存在条目。远端 upsert 使用协议硬上限 512 校验，不因本机采集策略拒绝已有共享能力。 |
| `limits.hard_text_bytes` | u64 | 16 MiB | 64 KiB..=2 GiB | 后续本地文本 ingest 与新收到的远端文本元数据超过即 `TooLarge`；已存在条目与已开始的拉取不受影响。 |
| `limits.hard_image_bytes` | u64 | 256 MiB | 64 KiB..=8 GiB | 同上，作用于图片。 |
| `limits.hard_file_total_bytes` | u64 | 2 GiB | 64 KiB..=128 GiB | 同上，作用于 FileList 总字节。 |
| `limits.soft_text_bytes` | u64 | 1 MiB | 0 或 1..=对应硬上限（0=不做软限额确认） | 后续本地 ingest 超过软限额且 `acknowledge_over_soft=false` 时返回 `SoftLimitExceeded`；不影响远端已接收/已存在条目；默认不自动预取正文。 |
| `limits.soft_image_bytes` | u64 | 30 MiB | 同上 | 同上（图片）。 |
| `limits.soft_file_total_bytes` | u64 | 300 MiB | 同上 | 同上（FileList 总字节）。 |
| `history.max_items` | u32 | 50,000 | 0..=1,000,000；0=不限制 | 后续 `GcScope::History` 保留最多 N 条**未置顶** live 条目；超出的旧条目发全设备同步 `item_delete`（Tombstone Wins）；已置顶条目不自动删除。 |
| `history.max_age_days` | u32 | 0 | 0..=3650；0=不限制 | 后续 GC 删除超过天数的未置顶 live 条目（同步 tombstone）；置顶项豁免。 |
| `cache.max_bytes` | u64 | 1 GiB | 64 MiB..=1 TiB | 仅约束 `origin='remote_cache'` 的完整内容；触发缓存 LRU trim；不驱逐 `local_source`；已建立读租约/备份 pin 的对象延后；不改 `ref_count`。 |
| `search.candidate_window` | u32 | 2000 | 500..=5000 | 后续 `search_history`（未显式指定 candidate_window 时）使用；不重建 FTS。 |
| `transfer.accept_policy` | enum | `ManualApprove` | `ManualApprove` / `AutoAcceptTrusted` | 仅影响**新的** incoming `TaskOffer`；已呈现的 pending offer 不自动接受；自动接受仍要求 Trusted 且 `accept_from`。 |
| `transfer.download_dir` | string | 平台默认（见下） | 绝对路径；禁止落在 `<data_root>` 受保护子树内（含 `profiles.json`、`profiles/`、`logs/` 及任意 Profile 的 `blobs/`、`staging/`、`outboard/`、`state.db`，仅 Android/iOS 允许其私有 `exports/incoming` 默认目录）；父目录可创建；防符号链接逃逸 | 仅影响后续 incoming 任务；接收时把解析后的绝对路径快照到 `transfer_tasks.destination_root`；已存在任务的 `destination_root` 不变；非法路径使更新整体拒绝。 |
| `transfer.max_task_files` | u32 | 512 | 1..=512（ADR-011 `MAX_TASK_FILES` 初值；整帧必须 ≤256 KiB） | 后续 `create_transfer_task`/`TaskOffer` 校验；已接受任务不因降低限额失败。 |
| `transfer.max_task_file_bytes` | u64 | 4 GiB | 1 MiB..=1 TiB | 后续任务文件准入（发送/接收）；已存在任务不追溯。 |
| `transfer.max_task_bytes` | u64 | 16 GiB | 1 MiB..=2 TiB | 后续任务总字节准入；已存在任务不追溯。 |
| `transfer.max_pending_incoming_bytes` | u64 | 8 GiB | 256 MiB..=4 TiB | 后续 incoming offer 的磁盘/准入守卫（pending + 在途字节合计）；超出以 `TASK_NO_SPACE` 拒绝；不影响已有任务。 |
| `transfer.parallel_files_global` | u32 | 2 | 1..=2（ADR-011 全局上限） | 调度器下一次派发使用新上限；运行中的文件不被中止；减小后不启动新文件。 |
| `transfer.completed_retention_days` | u32 | 30 | 0..=3650；0=不按天清理 | 后续任务终态记录清理保留天数；不影响非终态任务、不删其暂存。 |
| `transfer.completed_max_records` | u32 | 200 | 0..=5000；0=不按条数清理 | 后续保留最近 N 条终态记录（Completed/Failed/Cancelled）；优先保留未完成的。 |
| `transfer.name_conflict_policy` | enum | `AutoSuffix` | `AutoSuffix` / `Reject` | 后续任务提交（rename 到目标目录）时的重名处理：自动后缀（如 `name (2).ext`）或拒绝（`TASK_CONFLICT`）；不覆盖已有文件。 |
| `trust.policy` | enum | `ManualApprove` | `ManualApprove` / `AutoTrustSameAccount` | 后续握手/首次信任生效；当前 PendingTrust 行不自动提升；Revoked 永不自动恢复。 |
| `sync.enabled` | bool | `true` | 无 | false 时停止本机剪贴板 OpLog 的发送与接收；不删除任何数据、不改水位；任务传输不受影响；true 时重新交换 `OpLogVector`。 |
| `peers.default_share_to` | bool | `true` | 无 | 仅对**未来创建/首次进入 Trusted** 的对端行作为初始 `share_to`；不自动修改既有 peer 的行。 |
| `peers.default_accept_from` | bool | `true` | 无 | 同上，初始 `accept_from`。 |
| `network.mdns_enabled` | bool | `true` | 无 | 控制局域网 mDNS 发现开关；热更新平滑启停 mDNS 发现，不销毁已建立会话。 |
| `network.relay_mode` | enum | `Default` | `Disabled` / `Default` / `Custom` | 切换中继模式；`Custom` 时须至少提供 1 个合法 HTTPS URL；平滑重配底层 iroh Endpoint。 |
| `network.relay_custom_urls` | Vec<string> | `[]` | 最多 8 个 HTTPS URL（`relay_mode=Custom` 时必填且非空） | 仅在 `relay_mode=Custom` 生效；非法 URL 或非 HTTPS 整包拒绝。 |
| `log_level` | enum | `Info` | `Trace`/`Debug`/`Info`/`Warn`/`Error` | 后续 Core 结构化日志流的过滤级别；不影响已写入的日志；不改变 `cb_log_store` 保留策略。 |

**默认 `transfer.download_dir` 的平台解析**（Profile 创建时解析并持久化；之后可 `update_policy` 更改）：

- Windows：系统 Downloads 已知文件夹 + `\ClipBridge`；
- macOS：`~/Downloads/ClipBridge`；
- Linux：`$XDG_DOWNLOAD_DIR`（若为绝对路径）否则 `~/Downloads`，再追加 `/ClipBridge`；
- Android / iOS：`<data_root>/profiles/<profile_id>/exports/incoming`（Core 只写应用私有目录；`content://`/SAF 导入由 Shell 负责）。

**策略的内部保留键**（存在同一 `profile_policy` 表，但**不属于** `ProfilePolicy`，`get_policy` 不返回、`update_policy` 禁止改动）：

| 保留键 | 类型 | 写入者 | 说明 |
|---|---|---|---|
| `account.uid` | string | 身份模块 | 规范化 `account_uid`；与 `CoreConfig.account_uid` 校验一致 |
| `account.key_epoch` | u64 | 身份模块 | `AccountRootKey` 包裹代次；改密码递增；见 §4.3.4 |
| `account.ark_version` | u32 | 身份模块 | ARK/KDF 参数版本（当前 1） |
| `account.created_ms` | i64 | 身份模块 | Profile 创建时间 |
| `account.recovery_pub_key` | string (64 hex) | 身份模块 | 本 Profile `RecoveryKey` 派生的 X25519 公钥，用于无口令或离线收敛时重包 `wrapped_by_recovery` |

- 保留键只能由身份模块在事务内写；其它模块不得读取/修改；`update_policy` 收到保留键或未知键一律 `PolicyDenied`/`InvalidArgument`，不得部分应用。
- 上述内部保留键不计入「全量键表」；它们不参与 `PolicyUpdated` 载荷（但 `account_key_epoch` 的变更通过 `CoreEvent::AccountKeyRotated` 暴露）。
- `profile_policy` 写入规则：创建 Profile 时写入全部业务默认键与保留键；`update_policy` 只写 patch 提供节对应的键（每键 `updated_ms`）；读取缺失业务键时使用本表默认值并在内存补齐，不得因为缺失键失败。
- `update_policy` 必须在单写者**一个 `BEGIN IMMEDIATE` 写事务内**先整体校验所有提供节（含跨字段关系，如 `soft <= hard`、`relay_mode=Custom ⇒ relay_custom_urls` 非空、路径安全、枚举与上下限），校验全部通过再写键；任一项失败则整包不写、返回 `InvalidArgument`（保留键/未知键可用 `PolicyDenied`）。写入成功→替换内存快照→应用热副作用→提交后发 `PolicyUpdated { policy: 完整 ProfilePolicy }`。运行期应用到网络/GC/调度等副作用是异步、幂等且可重试的；失败不得回滚已提交的权威策略，只记录日志/`Degraded` 并在后续重试。
- `get_policy` 同步读取内存快照（不 SQL、不等待写队列）；`Stopped` 后仍可返回最后快照；响应不得包含内部保留键或密钥。
- 限额/采集策略是单机本地策略，不跨设备同步；同一共享 Space 的不同设备可以不同。远端 upsert 的本机准入不得用旧版策略静默改写已接收条目；`limits.*`/`capture.*` 只影响后续 ingest 与后续远端元数据接收的准入（一旦拒绝，远端状态不计入本地；用户可提高限额后重新同步/重试）。
- `history.*` 是本机触发的**共享删除**策略：任一设备执行 GC 产生的 tombstone 会经 OpLog 传播；配置前应知晓其跨设备效果。默认（50,000 条/不按天）下通常只在极大历史时触发。
- 本条表与 ADR-011 §7 的开放项对应：完成记录保留（200 条/30 天）、命名冲突（AutoSuffix）、不接受每任务临时覆盖目标目录（唯一权威为 `profile_policy`）在本表定案；改动须同步 ADR。

---

## 4.11 验收矩阵、性能预算与机械门禁

### 4.11.1 M0–M4 验收矩阵（Core 侧 + 跨层 Smoke）

> 通过的含义：对应命令/测试全部真实运行且为绿；不允许用 ignored/blocked/未验证代替，不允许把 `Degraded` 当成功。M0–M2 是当前版本的最低可交付底座；M3 完成外壳集成与切换；M4 是后续云端/多 Space 的架构预留验收。

| 里程碑 | Core 必须交付 | 必过测试 / 门禁 | 通过标准 |
|---|---|---|---|
| **M0：骨架与 FFI 探针** | workspace 三 crate（`cb_core`、`cb_core_ffi`、`cb_log_store` 骨架）；纯 Cargo workspace 构建；锁定 Rust 工具链与 `uniffi = "=0.31.0"` / `uniffi-bindgen-cs v0.11.0+v0.31.0`（SHA `e10ce410eb3a10cc19c7928b93ea8d84e038c034`）；`cb_core_ffi` 唯一原生交付库（含 `{cb_core, cb_log_store}` 双 UniFFI namespace + `cb_data.h` 五函数，实施顺序见 [engineering-plan.md](docs/engineering-plan.md)）；`KeyStoreProvider`/`CoreEventSink`/`LogSinkCallback`；`CallbackGate`；`cb_log_store` 无锁 ring 骨架；Profile 锁与基本 lifecycle | 绑定生成与三端编译（.NET 10 WinUI3 JIT/R2R/Native AOT、Swift、Kotlin）；生成物 diff；`crates/cb_core/tests/arch.rs` 基础门禁；C 数据面 5 函数 ingest/open/read/release 集成测试；回调闸门并发关闭压力测试；无裸 `tokio::spawn`；导出面仅包含双 namespace 脚手架与 5 个数据面函数 | 所有绑定生成物与锁定输出一致、三端编译通过；shutdown 返回后无回调；数据面五函数符号与头文件一致；无额外的 FFI 符号或头文件 |
| **M1：安全组网 + Profile 存储 + 剪贴板核心闭环** | DeviceKey/EndpointId、ARK/恢复密钥、随机 SpaceKey 双包裹、密码轮换、离线双初始化收敛、PairTicket、RFC 7250 RPK + `cb-ekm` + OPAQUE + 双向 KeyConfirmation + SAS + Trust 状态机；mDNS/QNT/Relay/Router（`cb/ctrl/1`、`cb/blob/1`）；Profile 目录与 `.profile.lock`；完整 DDL/FTS/OpLog/sync_watermarks；三级背压写队列、只读池、无锁 health、CPU 槽位、TaskTracker、取消令牌、六阶段 shutdown；`ingest_clipboard_meta`、`list_history`、`search_history`、`ensure_representation_ready`、pin/delete/evict；日志流 + `cb_log_store` 落盘；最小 UniFFI 控制面 | 加密/密钥向量与确定性派生；SpaceKey wrap/rotate/recovery/convergence 测试；握手角色/EKM/KeyConfirmation 防 MITM 与 SAS 测试；PairTicket CBOR/URI 与到期/Revoked 测试；`.profile.lock` 互斥；`busy_timeout`/崩溃后恢复；WriteClass 三档行为；回调静默；Profile 隔离；25k 行 FTS p95；history keyset 无重复；单写者事务不变量；双节点文本/图片/文件 Lazy Fetch；Trusted 前拒数据；`cb_log_store` 丢旧计数/启动前缓冲/合并测试 | M1 的关键正确性全绿；25,000 条历史多条件搜索 p95 ≤150 ms；小文本 p50/p99 达标；空闲 CPU <0.5% 单核；无 SQL 在 health 路径；无回调越过 shutdown；解密/AAD/签名负测试全部拒绝 |
| **M2：统一 `bao-tree` 传输引擎 + 定向任务** | `TransferRef`/`ByteSource`/`ByteSink` 三接缝；`SourceHandle`/`StagingHandle`/checkpoint；BLAKE3 + bao-tree 0.16、`BlockSize(4)`、16 KiB 组；≤16 KiB 零 outboard；1–6 自适应流（冷启动档 + AIMD + 冷却）；全路径续传（CAS + Task）；会话流配额与交互优先；ADR-011 任务状态机/4 条控制消息/单队列/暂停恢复/崩溃恢复/目标落点/磁盘守卫/跨卷原子 rename；运行期重试/超时/源变化/验证失败映射 | 篡改 16 KiB 组即拒；2 GB 传输 finalize <50 ms 的 release 基准；多流杀接收端/重启只请求缺失组（CAS 与任务各一）；流失败重试/降级；多源预留单元测试；任务创建/接受/暂停/恢复/取消/重试/幂等/启动恢复；路径穿越/Windows 保留名/超长名/符号链接拒绝；磁盘满 `TASK_NO_SPACE`；跨卷复制+fsync+rename；`evict_item_local_cache`/`trigger_gc(GcScope::Cache)` 不清 `staging/tasks/`；控制面 p99 不因数据流劣化 | 2 GB 写完即验证完成、finalize（不含后台 fsync）<50 ms；任何 1 字节篡改在 16 KiB 粒度中止且目标目录无半文件；任务崩溃后无遗留 `Running`、回 `Queued{app_restart}`；路径/磁盘/跨卷用例全绿；交互优先 p95 不劣化 |
| **M3：多端外壳集成与切换** | `cb_log_store` 接入宿主日志页；UniFFI 生成绑定在 Windows/Android/macOS 外壳切换；生成数据面绑定并消费唯一 `cb_data.h`；`profiles.json`/`.profile-ready` 激活流程回归；Linux 预留 | Windows/macOS/Android 生成绑定编译与最小冒烟；MSTest/Gradle/Xcode 对应测试（由外壳文档定义）；日志页读取 `cb_log_store`（或宿主日志组件）通过；Profile 激活与索引修复用例回归 | 外壳真实接入 UniFFI + 数据面，仅使用当前导出面；日志层拆分后 Core 不出现日志查询 API；三端编译与冒烟全绿 |
| **M4：云端 E2EE Sync 与设备分组（后续扩展预留）** | `SyncTransport` 适配器（自托管/S3/WebDAV 等）；每 Blob 随机 `blob_dek` + 密文分块重算哈希 + SpaceKey 加密 OpLog `blob_key`；`SyncTransport` 不接触明文；多 `space_id` 与 SpaceKey 分发；多源下载调度；云端 Tombstone 与版本向量一致 | 适配器联调（自托管至少一种）；密文 bao 验证/解密/明文 BLAKE3 三重校验；同内容重复上传密文不同（无收敛侧信道）；服务端无法解密；云端落后/离线/重同步；多 Space 隔离；多源下载区间不重叠/无重复接受；既有 M0–M3 全部回归 | 云端同步只复用既有 OpLog/Blob/水位/冲突规则；不新增表/状态机即可工作；deK 不泄漏；多源结果与单源一致；M0–M3 回归绿 |

**测试覆盖硬要求**：M1 起必须有一套**可自动运行**的双节点集成夹具（真实 iroh Endpoint/Router/ALPN，而非纯内存假传输）；必须覆盖 MITM/换绑、信任状态非法迁移、字节篡改、离线改密提示、离线双初始化 `SpaceKey` 收敛重加密、崩溃与重启、并发下关闭。M2 起必须保留 release 性能基准。性能基准不可用“单次测量/不同机器直接对比”代替；采用同机交错 A/B，记录 p50/p95/p99（见 §4.11.2）。

### 4.11.2 架构性能预算表

> 下列前六项来自 [architecture.md](docs/architecture.md) §7.3 的架构级目标；第 7 项为本文件的 Core 可观测预算。标注“外壳协同”的由外壳与 Core 共同满足；Core 必须提供所需机制与证据，不得在性能报告中把责任推给外壳以外。

| 场景 | 目标 | 支撑机制（Core 责任为主） | 验收归属 |
|---|---|---|---|
| Windows 冷启动 → 窗口可见 / 首页可用 | **≤350 ms / ≤600 ms** | 窗口先于 Core 初始化；Core 本地 bootstrap 不阻塞 UI；Profile/CAS 对账异步化；首屏轻量投影；网络启动有界且可延迟 | 外壳 + Core（M1/M3） |
| 本机小文本（≤64 KiB）复制 → 发出网络广播 | **p50 ≤2 ms，p99 ≤8 ms** | `cb_data_ingest_bytes` 零拷贝流式 BLAKE3；≤16 KiB 零 outboard；单写者单事务；事件泵不在 SQL/锁内；CPU 槽位；异步网络 | Core（M1） |
| 30 MB 大图复制 → 首页/历史列表出现条目 | **≤50 ms（UI 零卡顿）** | 控制面/数据面硬分离；正文绝不过 JSON/Base64；大图摄入在宿主工作线程；元数据提交后异步缩略图；事件轻量 | 外壳 + Core（M1）；数据面原始摄入另记基线 |
| 2 GB 大文件传输 | **写完即验证完成；finalize <50 ms**（不含后台 fsync） | BLAKE3 + bao-tree 16 KiB 边收边验；不重读整文件；`commit_verified` 仅做原子发布；Checkpoint 节拍化 | Core（M2） |
| 25,000 条历史多条件全文搜索 | **p95 ≤150 ms** | FTS5 选择性更新；`rowid DESC` 有界候选窗口；回表过滤/排序；无全表 bm25 + 时间临时排序；表示批量加载 | Core（M1） |
| 桌面托盘后台空闲 | **CPU <0.5% 单核；常驻零轮询** | 纯事件驱动；可见性门控；无锁 `health_snapshot`；维护定时器而非轮询；mDNS/网络由 iroh 管理 | Core + 外壳（M1） |
| Core 内部：`health_snapshot()` | **零 SQL、零通道/互斥锁、零跨线程往返；p99 ≤20 µs（设计目标）** | 原子计数/不可变字段；不读磁盘/DB | Core（M1） |

- 性能预算的测量规则：`--release`、同一机器/同一会话交错 A/B、记录 p50/p95/p99 与样本数；不得用均值掩盖尾延迟；基准测试与实现同仓库、可重复运行。基准不达标即界面/里程碑门禁红。若硬件/平台确实无法达标，必须记录基线、owner 决定与回退方案；不得静默放宽或把测试标 ignored。
- 2 GB finalize 的“<50 ms”排除后台 fsync（§4.7.7）但包含所有组验证完成后的最终发布/DB 提交；不得以“未 fsync”为由跳过已经验组的 commit。若引入 group 验证之外的整盘重读，即违反该预算。
- 30 MB 图/大文本的目标包含 UI 不卡顿与 Core 收到 post-commit 事件前的吞吐；Core 数据面摄入本身的耗时须单独测量并作为基线，不能借“UI 不卡”掩盖后台过慢。本规范不承诺慢速硬件上的绝对 ms；承诺的是机制与相对基线。
- `idle CPU <0.5%` 的测量窗口至少 60 s，排除首次启动/用户操作；若 Core 有常驻轮询/sleep 循环或未使用的保活定时器，必须修复而不是调大取样窗口。
- 设备端 `25,000` 条历史搜索基线与 2 GB 传输基线应在 M1/M2 的 CI 或显式 nightly 任务中保留结果；M4 的云同步不得回退 M0–M3 预算。

### 4.11.3 能力唯一出处表

| # | 能力 | 唯一归属（当前架构） | 类型 | 门禁 |
|---:|---|---|---|---|
| 1 | BLAKE3 一次性/流式/文件/密钥派生/Outboard 根 | `util::hash`（唯一直接调用 blake3 的模块） | A | G1 |
| 2 | hex 编解码、`Blake3Hash` 解析/格式化 | `util::hash` + `util::hex` | A | G1 |
| 3 | 规范化 CBOR 编解码（OpLog/PairTicket/控制帧） | `sync::codec`（唯一 canonical CBOR 入口） | A | G1 |
| 4 | 时间源与单调时钟、毫秒/UTC 转换 | `util::time` | A | G2 |
| 5 | HLC 分配、观察、总序比较 | `util::hlc` | A | G2 |
| 6 | UUIDv7 生成/解析（Item/Task/Transfer） | `util::id` | A | G1/G4 |
| 7 | CSPRNG 随机数（密钥/nonce/ticket/ID） | `util::rng` | A | G4 |
| 8 | 路径安全三闸门（validate/safe_join/ensure_within_root） | `util::path` | A | G3 |
| 9 | 原子写临时文件、fsync、rename、目录 fsync | `util::fs` | B | G3/G14 |
| 10 | `account_uid` 规范化、ARK 盐/Argon2id、口令门槛、恢复密钥解析 | `identity::account` | A/C | G4/G6 |
| 11 | DeviceKey/EndpointId 与 OS keystore 命名空间 | `identity::device` | B | G2/G9 |
| 12 | SpaceKey 生成、双包裹、轮换、离线收敛、`SpaceKeyOffer` 验证 | `identity::space` + `identity::wrap` | A/C | G1/G4/G15 |
| 13 | PairTicket 生成/解析/校验（CBOR/URI） | `mesh::pairing` | A | G1/G3 |
| 14 | RFC 7250/EKM、OPAQUE 角色、KeyConfirmation、SAS | `mesh::handshake` + `identity::sas` | C | G2/G9 |
| 15 | 设备信任状态机与自动/人工审批 | `domain::peers` | B/C | G9/G11 |
| 16 | 剪贴板准入、限额、采集策略、Lazy Fetch 触发 | `domain::clipboard` + `domain::policy` | C | G6/G11 |
| 17 | 策略默认/校验/键表/热更新副作用 | `domain::policy` + `domain::policy::defaults`（唯一常量表） | A/B | G6/G11 |
| 18 | 全部有上限的队列/超时/并发/预算常量 | `runtime::budget` + `proto::limits` | A | G5 |
| 19 | SQLite 模式、写连接、读池、事务/PRAGMA | `store::schema` / `store::writer` / `store::reader` | B | G7/G14 |
| 20 | FTS 触发器与有界搜索/历史分页 SQL | `store::search` + §4.7.3 DDL | B | G7/G14 |
| 21 | Blob CAS 布局、`ref_count`/`pending_gc`、GC 与文件门 | `store::blobs` / `store::gc` | B | G14 |
| 22 | OpLog 编码/加密/解密/收敛重包、`max_origin_seq` 推进 | `sync::oplog` + `sync::watermark` | B | G15 |
| 23 | 确定性合并、Tombstone Wins 与 30 天窗口清理 | `sync::merge` | B/C | G15 |
| 24 | 统一传输计划、区间/流控制、bao 证明验证 | `transfer::plan` / `transfer::controller` / `transfer::bao` | B/C | G13 |
| 25 | 任务状态机/调度/恢复/落点安全（ADR-011） | `domain::tasks` | B/C | G13 |
| 26 | 事件/错误/日志 DTO 的唯一构造与映射 | `cb_core_ffi::api::{events,error}` + `cb_core::runtime::logging` | B/C | G6/G11 |
| 27 | 回调对象所有权、单入口分发、静默关闭 | `cb_core_ffi::gate::CallbackGate` | B | G9 |
| 28 | 数据面 5 个 C 原语、租约表、映射/路径句柄 | `cb_core_ffi::data` + `include/cb_data.h` | B | G8/G14 |
| 29 | 结构化的健康快照（只读原子） | `runtime::health`（FFI 仅映射） | B | G5/G7 |
| 30 | 独立日志落盘/查询/保留（不耦合 Core） | `cb_log_store` | B | G6（独立 crate 门禁） |

- **唯一出处的含义**：出现第二份等价实现即缺陷；不是抽象成 trait。A 类能力是唯一 `pub fn`，B 类能力是唯一拥有者 + 窄命令面，C 类能力是唯一纯函数 + 枚举化输出。`util` 模块不得反向依赖任何业务模块；`cb_core_ffi` 只做映射，不得复制判定逻辑。
- 新增能力必须先放到正确层并更新本表与门禁；出现无法放置的需求，先改架构/ADR，不在调用点复制。
- `domain::policy::defaults` 必须从本表 + §4.10.1 唯一生成/校验；`cb_api` 的默认值不得重复手写第二份。
- 外层的宿主 UI 影子策略不属于 Core 能力清单，但外壳验收必须检查 `get_policy`/`PolicyUpdated` 单向流；Core 不提供第二个入口。

### 4.11.4 已否决的架构备选

**已否决（不得重新提议；要重新打开必须先提交新的 ADR 并更新本表）**：

| 备选 | 结论与理由 |
|---|---|
| Transactional Outbox | Core 与外壳同进程；崩溃窗口两侧一致，靠启动对齐与 `instance_id`/事件 `seq` 即可，无需额外表与发布循环。保留“事件 seq/游标”便宜果实。 |
| 通用插件/能力注册总线 | 当前只有剪贴板与任务两个明确领域；静态分层即可；不付抽象税。 |
| `Repo` trait / 单一后端抽象 | 只有 SQLite；用物理模块拆分，不把 `Transaction` 对象化。 |
| 第二套通用 CPU 线程池（rayon） | 先用带权 CPU 槽位 + 阻塞池；只有真实吞吐瓶颈/阻塞排队成为门禁证据时才升级并记 ADR。 |
| 句柄“泄漏 Box 换安全” | 租约/代次句柄已能安全释放且可诊断；不以泄漏换安全。 |
| `Plane` trait + `Box<dyn>` 注册表 | 执行体数量有限、顺序固定；具体字段 + 固定顺序编译期检查足够。 |
| 手写 InMemoryStore | 测试用 SQLite `:memory:` + 同一份 DDL，避免第二套语义。 |
| 两段式启动公开 API（`prepare`/`start`） | 不向 Shell 暴露 `cb_prepare`/`cb_start`；`new()` 是唯一启动入口。内部 `ProfileBootstrap` 是 FFI 私有实现细节，不是第二公开启动接口。 |
| `iroh-docs` / `iroh-gossip` | 只用 iroh 的传输/发现/中继；业务控制面自有协议，不被外部状态同步模型绑定。 |
| 每传输多条连接/连接池（ADR-002 连接控制器） | 使用唯一 Endpoint + QNT/QUIC Multipath；不在应用层做多连接分片。 |
| 每任务分块应用层 checksum 消息 | 统一由引擎的 bao 16 KiB 组校验；任务层不另造每块校验。 |
| 任务优先级车道 / 计费网络抢占 / 部分接受 / 发送方推送 | ADR-011 已否决；先单队列 + 交互直通 + 全接受/全拒绝。 |
| 单 offset 续传 / sidecar 位图 | 多流乱序写入不连续；必须以 16 KiB 已验组位图为准。 |
| 应用关闭把任务写成 `Paused` | 重启后无法自动续传；关闭写 `Queued{app_restart}`，用户暂停/系统挂起才写 `Paused`。 |
| 剪贴板走任务调度器 | 交互热路径多一次排队；剪贴板直通引擎，任务走单队列。 |
| 跨设备内容去重/哈希预言机 | 不因 `blake3_hex` 相同跳过内容；避免探测对端是否持有某文件。 |
| 协议与 ABI 双轨 / 手写 JSON C ABI 与多头文件 | 只保留当前协议、UniFFI 自动绑定与唯一 `cb_data.h` 数据面；不提供第二套协议或 ABI。 |
| `logs.db` 查询/统计进入 Core 或 UniFFI | 日志流与日志层解耦；Core 不暴露日志查询 API。 |
| 运行时写 `account_uid` 过滤列 | Profile 目录物理隔离，不设过滤列；防止遗漏/跨 Profile 残留。 |
| 自研 X.509 证书/TOFU pinning/`BlindVerifier` | 使用 iroh RFC 7250 RPK + Ed25519 EndpointId + EKM/OPAQUE 绑定取代；不设 TOFU 指纹。 |
| TCP fallback / 单版本严格相等 | 使用 TLS/QUIC（iroh）与版本区间 + 能力位；无 TCP fallback。 |
| 整文件 SHA-256、落盘后全盘重读 | BLAKE3 + bao-tree 边收边验、不二次读盘。 |
| 在 Core 内保留 `logs.db` 主模型 | 日志存储归属独立 `cb_log_store`；Core 不持有 `logs.db`。 |

- 表中条目均为已否决方案；若要重新打开，必须先提交新的 ADR 并更新本表。
- 外壳只消费 Core 的事件/查询，不维护业务影子状态（`UI Intent → Core Command → Core State/Event → UI Render`）。
- 与 ADR-011 的一致：接收方拉取、单队列、每 peer 1/全局 2、暂停恢复/取消/重试、无部分接受/优先级车道、目标目录来自 `profile_policy`、剪贴板直通均按 ADR-011，不由本文件另立相反策略。

### 4.11.5 机械门禁（clippy.toml + arch 测试 + CI 绑定 diff）

**（1）`clippy.toml`：编译期禁止第二份能力实现**

```toml
# disallowed-methods/types 属于 restriction lint，默认 allow；
# CI 必须显式 -D clippy::disallowed_methods -D clippy::disallowed_types。
disallowed-methods = [
  { path = "blake3::hash",        reason = "BLAKE3 统一走 util::hash（G1）" },
  { path = "blake3::keyed_hash",  reason = "BLAKE3 统一走 util::hash（G1）" },
  { path = "blake3::derive_key",  reason = "BLAKE3 统一走 util::hash（G1）" },
  { path = "blake3::Hasher::new", reason = "BLAKE3 统一走 util::hash（G1）" },
  { path = "sha2::Sha256::new",   reason = "BLAKE3 是唯一内容哈希；禁止直接使用 SHA-256（G1）" },
  { path = "ring::digest::Context::new", reason = "禁止第二套哈希驱动（G1）" },
  { path = "std::time::SystemTime::now", reason = "时间统一走 util::time（G2）" },
  { path = "uuid::Uuid::new_v4",  reason = "UUID 统一走 util::id（G4）" },
  { path = "uuid::Uuid::now_v7",  reason = "UUID 统一走 util::id（G4）" },
  { path = "tokio::spawn",        reason = "任务统一走 CoreTasks/TaskTracker（G12；文本 arch 测试兜底）" },
  { path = "serde_json::json",    reason = "控制面/事件禁止手拼 JSON（G6/G11）" },
]
disallowed-types = [
  { path = "blake3::Hash",    reason = "使用 model::Blake3Hash；仅 util::hash 可转换（G1）" },
  { path = "blake3::Hasher",  reason = "BLAKE3 统一走 util::hash（G1）" },
  { path = "sha2::Sha256",    reason = "禁止直接使用 SHA-256；内容与校验统一为 BLAKE3（G1）" },
]
```

- 豁免只允许在文件顶部写 `#![allow(clippy::disallowed_methods, clippy::disallowed_types, reason = "…")]`（注明门禁号）；禁止 crate/workspace 级整体关闭；禁止不带 reason/无到期日的临时豁免。`util::hash`、`transfer::bao`、`identity::opaque`、`runtime::tasks` 是仅有的已知白名单；新增白名单须评审并登记到期日。
- 不能由 clippy 精确捕捉的（宏、SQL 字面量、模块依赖、回调入口、容量常量、文件/目录预算）用 `crates/cb_core/tests/arch.rs` 与 crate 级测试兜底；门禁不因“编译器抓不到”而降级。
- 每条门禁必须附**注入证据**：在测试/受保护工作流中临时加入违规代码并证明 CI 变红，恢复后变绿；至少覆盖 G1（哈希）、G8（导出面）、G10（回调入口/DAG）、G11（DTO 载荷）、G12（spawn/阻塞）、G14（FTS/引用）、G15（OpLog 明文）、G17（绑定 diff）。无注入证据不得宣称门禁有效。

**（2）`crates/cb_core/tests/arch.rs` 结构门禁（G1–G17）**

| 门禁 | 强制约束 | 检查方式 |
|---|---|---|
| G1 | 哈希/hex/CBOR 唯一出口；无第二套 BLAKE3/SHA/hex 编解码 | clippy + arch 文本扫描：生产源码中的 `blake3::`/`sha2::`/`hex::encode` 仅出现在 `util::hash`；`Blake3Hash` newtype 构造唯一 |
| G2 | 时间/HLC 唯一来源 | clippy 禁 `SystemTime::now`；arch 扫描 `now_ms/unix_now/HLC` 构造只许 util；所有测试可注入时钟 |
| G3 | 路径安全三闸门唯一 | arch 扫业务模块禁止裸 `Path::join`/string join 拼接对端输入；调用 `util::path`；含 symlink escape 测试 |
| G4 | RNG/UUID/恢复密钥生成唯一 | clippy 禁直接 `uuid`/`rand` 入口；arch 扫 `OsRng`/`thread_rng` 只许 util::rng/identity；测试注入固定 RNG |
| G5 | 预算常量单源 | arch 扫 `STORE_QUEUE_*`/`MAX_*`/`TIMEOUT_*` 字面量；未登记常量 red；与 §4.4.6/§4.10 表一致 |
| G6 | 事件/错误/日志结构唯一 | arch 扫事件类型构造、错误字符串、`LogRecord` 字段只许映射层；禁止手拼控制 JSON（`serde_json::json`/Value） |
| G7 | SQLite 访问/事务唯一 | 依赖扫描：`rusqlite` 只在 `cb_core::store` 以及独立 `cb_log_store`；禁止 `Arc<Mutex<Connection>>`；只读池不可写；写线程唯一 |
| G8 | 导出面与 C 数据面唯一 | `cb_core_ffi` 为唯一原生交付库（含 `{cb_core, cb_log_store}` 双 UniFFI namespace + `cb_data_*` 5 函数）；不存在其他 FFI 符号或平台私有头文件；头文件声明集 == `cb_data_*` 导出集（恰好 5 个） |
| G9 | 回调静默与所有权 | 源码扫描所有宿主回调调用点只在 `CallbackGate` 分发方法；`shutdown` 后禁止新调用；门禁测试/压力测试覆盖（“规则必须可被违反时才可信”） |
| G10 | 依赖方向 DAG | 解析 Cargo.toml + `use`：`cb_core` 不依赖 uniffi/log_store；`cb_core_ffi` 不依赖 rusqlite/iroh；`transfer` 不导入 `domain::*`；`domain::tasks` 不导入 iroh/ALPN/bao；`cb_log_store` 不依赖 cb_core；无 `iroh-docs`/`iroh-gossip`/`quinn`/`mdns-sd` 直依赖 |
| G11 | 控制面零大载荷/预算 | 扫描 `cb_core_ffi/src/api` 的 UniFFI record/enum：禁止 `Vec<u8>`/Base64/大对象字段（KeyStore 32-byte 回调除外）；页/批大小有预算；DTO 事件字段只允许白名单 |
| G12 | 执行与阻塞纪律 | arch 文本扫描生产源码 `tokio::spawn`/`std::thread::spawn`/裸 `spawn_blocking`/`block_on` 仅允许 runtime 具名入口；`async fn` 不调用阻塞 store/IO；shutdown 走 `CancellationToken`；`health_snapshot` 体不出现 SQL/通道/锁 |
| G13 | 传输单引擎与任务分层 | `transfer` 不出现任务/剪贴板表名；`domain::tasks` 不出现流/帧/bao 证明符号；剪贴板不走任务调度器；内容校验只走 `transfer` 的 bao 引擎 |
| G14 | 存储不变量/FTS | 解析 DDL/源码：要求 `clipboard_items.seq_id`、`clipboard_items_fts`（`content_rowid='seq_id'`）+ 合并 `clipboard_items_au` 触发器存在；无 `account_uid` 列；表集合与 §4.7.3 DDL 一致；`ref_count`/`pending_gc` 只由 store 事务写；FTS 只由触发器；搜索 SQL 含 `rowid` 有界窗口；`VACUUM` 后 `FTS5 integrity-check` 通过；`ON CONFLICT`/迁移禁用表重建 |
| G15 | OpLog 加密/防复活 | 源码/DDL 扫描：`payload_blob` 只由 `sync::oplog` 加密入口写入；禁止明文 OpLog SQL；`SpaceKey` 不写日志/事件；AAD 构造函数唯一；`item_delete`/Tombstone 30 天窗口/离线收敛重加密测试 |
| G16 | 文件/目录预算 | 单 `.rs` ≤600 行（无文件豁免）、单目录 ≤8 `.rs`；超限基线只减不增；`arch` 测试直接失败 |
| G17 | 绑定/生成物锁 | CI 检查 `uniffi = "=0.31.0"`、`uniffi-bindgen-cs v0.11.0+v0.31.0`（SHA `e10ce410eb3a10cc19c7928b93ea8d84e038c034`）、`Cargo.lock`、生成物逐字 diff、三端编译/冒烟；生成器与输出不一致即失败 |

**G7/G14/G15 的静态检查不能替代的行为测试**（必须在 CI 跑，不能只靠 grep）：

- `clipboard_items_fts` 只在 `search_text`/`is_deleted` 改变时更新（pin/访问时间更新后 FTS 行不变；共享 trigram 更新、软删、物理删已软删行、`VACUUM` 后 `FTS5 integrity-check` 全 PASS）；
- `rowid DESC` 候选窗口/搜索 SQL 的计划与结果正确性（25k 基础集、短查询回退、窗口耗尽标志）；
- 条目创建/删除/GC 的 `ref_count`/`pending_gc` 单事务不变量（并发/崩溃注入）；
- 读取租约、`READY_PIN`、备份 pin 阻止物理删除；GC 复核后才 unlink；
- OpLog 密文往返、AAD 篡改失败、错误 SpaceKey 拒绝、无明文写入、Tombstone Wins 与离线双初始化 `SpaceKey` 收敛重加密；
- 回调闸门与 Shutdown 的压力/竞态（10k 次并发 emit + shutdown）；
- 传输 16 KiB 篡改、校验组位图持久化（fsync 后）与崩溃后只信任 durable 组。

**（3）CI 跨端绑定与版本门禁（G17）**

- 版本源：`Cargo.lock` 与 `Cargo.toml` 锁 `uniffi = "=0.31.0"`；工具锁文件锁 `NordSecurity/uniffi-bindgen-cs` tag `v0.11.0+v0.31.0`（精确 commit SHA `e10ce410eb3a10cc19c7928b93ea8d84e038c034`）与官方 `uniffi-bindgen 0.31.0`；`rust-toolchain.toml` 锁 Rust `1.99.1`（单事实源见 [engineering-plan.md](docs/engineering-plan.md)）；CI 先验证一致，再生成 `{cb_core, cb_log_store}` 双 namespace 绑定。
- 生成物：C#/Swift/Kotlin 绑定在各自外壳的生成目录（或 CI 认可的输出目录）中纳入版本控制；CI 用锁定工具生成到临时目录并逐字 diff（统一 LF、失败即报错）。生成器的版本/参数变更必须同提交更新所有生成物与证据。禁止“构建时临时生成但不检查”的假门禁。
- 编译与冒烟：
  - Windows：.NET 10 WinUI3 项目在 JIT、R2R、Native AOT 下编译生成 C# 绑定，并运行最小 async 调用/回调/数据面探针；
  - Android：Kotlin 生成绑定 + debug APK + 最小 JNI/suspend 探针；
  - macOS：Swift 生成绑定 + 真实 Xcode target（非 SwiftPM stub）+ 最小 async 探针；
  - 三平台冒烟必须覆盖 `CoreClient::new`、`shutdown` 回调静默、数据面 5 函数与 `health_snapshot`。
- 符号审计：只允许 `cb_core_ffi` 的 `{cb_core, cb_log_store}` 双 UniFFI namespace 脚手架符号 + `cb_data_*` 五函数；不存在其他 FFI 符号、额外头文件、JSON C ABI 或平台私有 FFI 实现；头文件符号集与二进制导出集逐项一致，缺/多都失败。
- CI 结构：在既有 daily CI（`ci-config`、`rust`、`windows`、`android`、`macos`、`ci-result` 等既有任务/计划）中增加上述检查，**不新增打包任务、不改变 7 jobs/5 plan tasks 结构**；Windows 日常 CI 不构建安装器；绑定编译/冒烟属于平台任务必需项，跳过不等于成功。
- 标准 Rust 门槛（AGENTS.md 的 CI 基线）：
  ```text
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --locked -- -D warnings \
      -D clippy::disallowed_methods -D clippy::disallowed_types
  cargo test --workspace --locked
  cargo deny check advisories bans licenses sources
  ```
  必须再加：arch 测试、C 数据面 ABI 检查、绑定 diff、三端编译/冒烟；前两类由 `ci-config`/`rust` 强制，后两类由各平台入口脚本强制。任何安全 advisory 在新依赖或升级时仍按仓库既定策略处理，不得为了转绿忽略。
- 运行时/平台注册：`cb_core_ffi` 在 `.NET 10 WinUI3` R2R/Native AOT 下的 `DllImport`/UniFFI 兼容性由 Windows 流水线真实构建证明，不以“本机可编译”代替。
- 测试门禁与证据：每个里程碑的基准/注入证据/失败复现（kill -9、磁盘满、篡改、MITM、回调竞态）必须能在仓库脚本/CI 中重跑；报告中记录命令、提交、环境与结果；不把本地一次性运行视为 CI 证据。

### 4.11.6 完成定义（Definition of Done）

- 实现必须同时满足：本文件 §4.0–§4.11 的规范；架构文档与 ADR-012 的产品边界；项目文档 §2–§3 的线协议与握手；ADR-011 的任务语义；所有 M0–M3 门禁为绿。
- 不允许用以下理由宣布完成：未编译 Android/macOS、绑定是“生成的所以不用测”、网络环境不稳定、性能基线与硬件相关、日志层后续再接、测试文件仍在但被忽略。
- 任何新增/修改的公开契约（UniFFI 方法、DTO、CoreEvent、CoreError、C 数据面、DDL、策略键、错误码）必须在同一变更中同步本文件、项目文档 §2–§3（若涉及线协议/握手）、架构文档/ADR（若涉及架构）与生成物；不做“文档以后补”。

---

> **本文件结束。** 架构取舍请查 [ADR-012](docs/adr/012-architecture-reset.md) 与 [architecture.md](docs/architecture.md)。
