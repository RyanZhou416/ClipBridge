# ADR-011：定向文件传输任务（v4 统一传输任务规格）

- 状态：**已采纳并纳入 v4 目标架构（见 [ADR-012](012-architecture-v4-reset.md) 与 [architecture-v4.md](../architecture-v4.md) §4）**
- 日期：2026-12-04（v4 升级：2026-12-15）
- 前置：[ADR-012](012-architecture-v4-reset.md)（v4 架构重置）与 [architecture-v4.md](../architecture-v4.md)（当前权威目标架构，尤其 §4、§9）；[ADR-002](002-adaptive-large-file-transfer.md) 的 v3 阶段 A / B1 / B2 / C1 仅作为多流自适应与控制/数据分离理念的历史实证。
- 本文只做设计，不含实现。版本说明：第一版删掉了优先级车道、部分接受、失败策略、每块校验、用户可见中间态与"入口收敛 A/B"；第二版修正了续传模型；**v4 版**将传输底座升级为 `iroh 1.x`、校验升级为 `BLAKE3 + bao-tree`、唯一接缝对齐 `architecture-v4.md` §4.1、FFI 升级为 `UniFFI`，并重写任务恢复、存储与里程碑。

> **v4 升级摘要（2026-12-15）**：v3 的 `quinn` 参数、单控制连接（K=1）、多端点/连接池、整文件 SHA-256、`.cbpart` 1 MiB 位图 sidecar、CAS 路径拒绝非零起点续传、34 函数 JSON C ABI 与单版本号严格相等，全部只作为历史对照，不再作为本规格的实现约束。v4 以 [ADR-012](012-architecture-v4-reset.md) 的 `iroh 1.x` + `BLAKE3/bao-tree` + `UniFFI` + Profile 隔离存储为底座。

## 0. 生态位：传输的"控制面 + 状态所有权"，不是数据面

一句话：**Core 里唯一的跨设备字节搬运基础设施由 `cb_core::transfer` 提供**。上层（剪贴板 Lazy Fetch、定向文件任务、未来的文件夹同步/备份）只提交"传输任务"，不自己发包、排队、续传。

这个分层不是新发明，是成熟传输系统的共同骨架：

| 层 | 本项目（v4） | Chromium | Android | BITS |
|---|---|---|---|---|
| 用户可见任务（同意/队列/进度/暂停） | `domain::tasks` 的 `TransferTask` | `DownloadItem` | `DownloadManager` 行 | Job |
| 网络执行（区间/流/重试） | `cb_core::transfer` + `iroh 1.x` | `DownloadJob` | （内部） | Transfer |
| 落点（目标路径/原子可见） | `ByteSink`（`ClipboardBlobSink` / `TaskSink`） | `DownloadFile` | （内部） | file |
| 调度 | `domain::tasks` 单队列 + 剪贴板直通 | `DownloadManager` | 系统服务 | 队列 |

### 0.1 它拥有什么

| 拥有 | 说明 |
|---|---|
| 任务生命周期 | 任务/文件的持久状态、状态机、终态收敛、重启恢复 |
| 调度 | 单队列、并发闸门、退避重试、无进展超时、交互优先 |
| 任务协议 | `TaskOffer / TaskReply / TaskFileDone / TaskControl`（4 条） |
| 落点决策 | 目标目录策略的执行、文件名安全、原子 `rename`、磁盘守卫 |
| 任务策略执行 | 读取并执行 `profile_policy` 的接受策略、目标目录、配额；不保存影子策略 |
| 任务事件 | 类型化 `TaskUpdated` + 进度事件（可带 `task_id`） |

### 0.2 它不拥有什么（越界即架构错误）

| 不拥有 | 归属 |
|---|---|
| 连接、发现、NAT 穿透、Relay、重连 | `cb_core::mesh` + `iroh 1.x`（任务只发命令，从不 dial） |
| 字节搬运、区间、流、bao 证明、单流重试 | `cb_core::transfer`（任务层出现流/帧/证明符号即门禁红） |
| 持久化机制 | Profile 的 `state.db` 单写者（任务行不另开 DB/文件锁） |
| items/history/blobs 语义 | `clipboard` + `store`（任务不写这些表） |
| 用户策略的持久化 | Core `profile_policy` + `trusted_peers`（任务层只消费，壳只发命令） |
| UI、通知、剪贴板读写 | 平台外壳（WinUI3 / SwiftUI / Android Kotlin） |

### 0.3 判据

1. **唯一字节通道**：新功能只能新增"任务的消费者"，不能新增传输实现；
2. **控制面与数据面分离**：v4 用 `cb/ctrl/4` 与 `cb/blob/4` 两个 ALPN 物理分离，任务层只做协商/调度/记账；
3. **状态归 store、执行归 runtime**：任务状态跨进程可恢复，调度器不持第二份真相；
4. **对端输入唯一闸门**：offer 的 `rel_name/size/blake3_hex` 全部不可信，只有任务层校验能放它们进文件系统；
5. **交互优先**：剪贴板拉取永远高于任务传输。

## 1. 问题陈述

需求：把定向文件传输做成基础传输设施，未来两类上层能力都基于它：

1. 专用传输任务：A 主动把 N 个文件发给 B，有队列、进度、暂停/续传、失败重试；
2. 剪贴板图片/文件同步（Lazy Fetch）：按需拉取，但复用同一套引擎、校验、续传与重试。

`ClipBridge项目核心文档.md` §4.2.2 B 把"定向传输文件任务（队列/进度/暂停/恢复）"列为 v2 非目标；§4.2.5 已写明边界：v1 File 属于 Lazy Fetch（目标是"能粘贴"），v2 定向传输是独立任务（目标是"像 AirDrop/SendTo 一样可靠传文件"）。本文在 v4 目标架构下把后者转正，并与剪贴板共享同一套统一传输引擎。

## 2. 从 v3 基线到 v4 目标

### 2.1 v3 历史基线（不构成 v4 约束）

| 能力 | v3 历史事实 | v4 目标 |
|---|---|---|
| 网络底座 | `quinn` 手动端点、单控制连接、多端点实验 | `iroh 1.x`（`noq`）+ 唯一 `Endpoint` + per-ALPN `Router` |
| 控制/数据 | 同一连接分帧 | `cb/ctrl/4` 控制面 + `cb/blob/4` 数据面 |
| 校验 | 整文件 SHA-256，落盘后二次全盘读 | `BLAKE3 + bao-tree` 16 KiB 验证组边收边验、零二次读盘 |
| 续传 | `.cbpart` 1 MiB 位图 sidecar；剪贴板 CAS 路径拒绝 `offset>0` | 16 KiB 已验组位图；剪贴板 CAS 与任务全路径统一安全续传 |
| 信任 | 自签证书 + TOFU | RFC 7250 RPK 双向 TLS 1.3 + OPAQUE/EKM 信道绑定 + `PendingTrust`/`Trusted` |
| FFI | 34 函数手写 JSON C ABI + 三份头文件 | `UniFFI` 控制面 + 零拷贝路径/字节通道 |
| 存储 | 部分表带 `account_uid`，缓存目录与任务混用 | Profile 物理隔离 `state.db` + `staging/tasks/` |
| 任务层 | 无持久定向任务 | 本文 |

v4 沿用 v3 已验证的区间账本、多流并发、块级背压、幂等收口与自适应并发**理念**；具体传输、校验、协议与 FFI 全部按架构重置重新实现。

### 2.2 v4 目标链路（接收方拉取）

```text
TaskOffer / TaskReply                                 cb/ctrl/4
  └─ receiver domain::tasks 准入，按 profile_policy 决定接受
      └─ ByteSink::prepare_staging(TransferRef::TaskFile, total_len)
          └─ 缺失 ChunkRange 集合 → 1..=6 条 cb/blob/4 bidi 流
              └─ BlobRequest + BaoChunk（16 KiB 验证组 + 证明）
                  └─ 每 16 KiB 即时对照 Root Hash 验真、定位写入、记录已验组
          └─ 全部组验真 → ByteSink::commit_verified
              └─ TaskFileDone                                cb/ctrl/4
```

发送端只做数据源：

```text
BlobRequest                                            cb/blob/4
  └─ ByteSource::open_read(TransferRef)
      └─ 校验 share/trust 与源文件强校验器
          └─ bao 切片证明 + 16 KiB 数据流 → FIN
```

控制面不承载数据帧；任何 1 字节篡改在 16 KiB 验证粒度立即中止，不进入目标目录。

## 3. 目标形态：一个新聚合、一条数据面、一个接缝、一个调度器

```text
L4  Native Shells          WinUI3 / SwiftUI / Android Kotlin：传输页、接受弹窗、托盘/通知
L3  cb_core_ffi            UniFFI 控制面（task_create/task_list/task_control + 类型化事件）
                           零拷贝路径通道（受控本地路径/句柄，不传文件字节）
L2  domain::tasks          任务执行体：持久队列 + 调度 + 重试 + 恢复（单队列）
    mesh                   唯一 MeshManager：Endpoint、信任、唯一会话、ALPN 路由
L1  cb_core::transfer      统一引擎：TransferRef + ByteSource + ByteSink；
                            BLAKE3 + bao-tree 16 KiB 边收边验、全路径续传
L0  iroh 1.x + Storage     Endpoint/Router + mDNS/QNT/Relay + Profile state.db/CAS/staging
```

**唯一接缝**（对齐 [architecture-v4.md](../architecture-v4.md) §4.1，引擎里只加这三个类型，数据面逻辑不动）：

```rust
/// 传输对象标识：引擎不解释业务含义，仅透传给 Source/Sink 与进度事件。
pub enum TransferRef {
    ClipboardBlob { item_id: ItemId, blob_hash: Blake3Hash },
    TaskFile      { task_id: TaskId, file_index: u32, blob_hash: Blake3Hash },
}

/// 发送端字节源：提供文件/Blob 读取句柄与可选 bao outboard 读取器。
pub trait ByteSource: Send + Sync {
    fn open_read(&self, target: &TransferRef) -> Result<SourceHandle>;
}

/// 接收端落点：提供暂存/校验写入句柄，及验证完成后的原子提交动作。
pub trait ByteSink: Send + Sync {
    fn prepare_staging(&self, target: &TransferRef, total_len: u64) -> Result<StagingHandle>;
    fn commit_verified(&self, target: &TransferRef, staging: StagingHandle) -> Result<CommittedLocation>;
}
```

`ClipboardBlobSink` 提交到 Profile CAS；`TaskSink` 提交到 `profile_policy` 解析出的目标目录。引擎不感知 `clipboard_items`/`transfer_tasks`，任务层不感知流、帧与 bao 证明。

## 4. 关键设计决策

### 4.1 数据面保持"接收方拉取"，任务 = 控制面同意 + 逐文件拉取

不改成"发送方推字节"，理由是**拉取方向本身就是续传的前提**：

- 接收方是"我还缺哪些 16 KiB 验证组"的权威（它持有半成品和已验组位图），发送方只需要按请求提供证明与数据；
- 推送模式下发送方要么先收一张位图再推、要么盲目重传，等于把接收方的账本复制一份；
- v4 数据面已经由 `cb/blob/4` 统一承载剪贴板与任务，接收端仍按已验证组写入与收口。

"发送方发起"用控制面表达：`TaskOffer` → `TaskReply` → 接收方按文件请求缺失 `ChunkRange`（`cb/blob/4`，`TransferRef::TaskFile`）。代价是每个任务多一次控制往返；局域网可忽略，WAN 上首字节多约 1 个 RTT。

### 4.2 一个任务 = N 个文件 = N 次传输

- 每次传输一个 `transfer_id`（沿用"传输是独立可重试单元"的语义）；
- 任务行记录每文件的 `state/bytes_done/attempts`；重试/续传生成新的 `transfer_id`；
- 同一文件单飞（`transfer_tasks.current_transfer_id`）；`transfer_id` 由发起拉取的一方生成，仅用于一次尝试与进度关联，双方通过 `task_id/file_index/blake3_hex` 对账。

### 4.3 落点：任务独立暂存 + 目标目录，剪贴板继续走 CAS

- 任务文件不是"可回收缓存"，不进 `blobs`，也不进入 `remote_cache` 的 LRU/GC；
- 任务暂存使用 `staging/tasks/<task_id>/<file_index>.part`，与 CAS 的 `staging/blobs/<blake3_hex>.part` 物理隔离；
- 任务暂存与 `clear_cache` **彻底解耦**：清缓存只清剪贴板缓存/CAS 暂存，不删除 `staging/tasks/`，不把任务标 `Failed`，不影响正在传输的任务；
- 任务在终验后原子 `rename` 到接收方目标目录；`rename` 失败不留下半成品（见 §10.6）；
- 剪贴板路径仍以 CAS 为唯一落点，任务路径仍不写 `clipboard_items`。

### 4.4 续传：BLAKE3 + bao-tree 的已验证组，不存 1 MiB sidecar

- **验证粒度**：`bao-tree` 的 `BlockSize(4)`，即 16 KiB 验证组（16 个 1024 B BLAKE3 叶块）；文件末尾不足 16 KiB 的尾组按实际长度验证。
- **小对象零开销**：≤ 16 KiB 未生成 outboard，仅存 32 字节 Root Hash；
- **大对象边收边验**：接收端按需请求缺失 `ChunkRange` 集合；发送端流式附带 bao 切片证明（额外开销 < 1%）；每收到 16 KiB 立即对照 Root Hash 验真后写入定位偏移；**任何 1 字节篡改在 16 KiB 粒度立即中止**；
- **写完即验真**：finalize 不再整盘重读，彻底消除 v3 大文件落盘后二次计算整文件哈希的 IO 损耗；
- **统一续传**：接收端维护 16 KiB 已验证组位图，缺失区间由位图精确计算；剪贴板 CAS 与定向任务共用同一引擎、同一验证粒度。v3 的 F6 限制（CAS 拒绝非零起点续传）不再适用，因为每个已落盘组均已密码学验真，半成品不可能被误当成完整对象；
- **位图持久化**：任务的已验组位图落在 `state.db`（`transfer_task_files.verified_groups`），检查点与进度一同落库；剪贴板 CAS 半成品的位图按 `architecture-v4.md` §5.1 随 `staging/blobs/<blake3_hex>.part` 管理。二者都不再使用 1 MiB 分块 `.cbpart` sidecar，也不再在每次续传前重读整份暂存文件；
- **恢复安全性**：只有已通过 bao 验证且按 fsync 策略确认持久化的组，才在重启后被直接信任；未及检查点或未确认持久化的组按缺失区间重拉；
- **面向未来的多源下载**：同一 `Blake3Hash` 的不同 `ChunkRange` 天然可派发给多个持有该对象的对端；当前发送源仍是任务创建时的对端，多源调度仅需扩展任务层的数据源选择，不改变状态机。

### 4.5 调度：单队列 + 交互直通（不做优先级车道）

1. 剪贴板 Lazy Fetch **不经过任务调度器**，直接进入传输引擎抢占流配额（[architecture-v4.md](../architecture-v4.md) §4.3），共享同一引擎、校验与续传；
2. 任务单队列：全局最多 2 个文件在传、每 peer 最多 1 个文件；交互占用传输资源时任务退避重试；
3. 单传输默认 1 段，按 RTT/体积自适应开启至多 6 条 `cb/blob/4` bidi 流，沿用 ADR-002 的自适应并发理念；
4. 等真的出现"后台同步/备份"消费者，再加队列排序键；那时不是重构；
5. 不建立任务自有的数据端点/连接池，不实现"单文件跨连接分片"；路网与多路径由 `iroh 1.x` 的 QNT + QUIC Multipath + Relay 承担。

### 4.6 状态：6 个用户可见状态 + 原因码（不做状态爆炸）

| 状态 | 含义 |
|---|---|
| `Queued` | 待调度（含等对端接受、等对端上线、退避重试、等网络恢复、应用重启恢复） |
| `Running` | 有文件在传或在校验 |
| `Paused` | 用户/策略暂停，或宿主系统挂起；保留暂存与已验组位图 |
| `Completed` | 全部文件落盘并校验 |
| `Failed` | 不可重试失败或重试耗尽 |
| `Cancelled` | 任一方取消 |

中间态用**字段**表达，不占状态：`reason`（`offering`/`awaiting_accept`/`hashing`/`verifying`/`retry_backoff`/`waiting_network`/`app_restart`/`user`/`system_suspend`）、`retry_count`、`next_attempt_ts_ms`、`last_error_code`、`current_transfer_id`。BITS 的用户可见 9 态是系统服务（等待时间以小时计）才需要的粒度；应用内任务不需要。

#### 4.6.1 关闭、挂起与重启（修复"关闭落 Paused 后无法自动恢复"的缺口）

- **应用关闭/进程退出不是用户暂停**：调度器停止派发、取消在途流后，非终态任务一律持久化为 `Queued { reason: "app_restart" }`，保留 `staging/tasks/` 与已验组位图；下次启动由恢复流程自动回 `Queued` 并按位图继续。
- **用户暂停**：`Paused { reason: "user" }`，跨重启保持暂停，只有用户 `Resume` 才回 `Queued`。
- **宿主系统挂起**（移动端后台、系统挂起、平台生命周期）：`Paused { reason: "system_suspend" }`；宿主上报恢复/前台后再回 `Queued`，不要求用户重新点继续。
- **启动对账**：`Running` 且无活跃传输 → `Queued { reason: "app_restart" }`；`Paused { reason: "user" }` 保持；`Paused { reason: "system_suspend" }` 按宿主状态决定回 `Queued` 或继续等待。
- 旧进程没有"可 attach 的在途传输"；恢复只做状态对账 + 已验组续传，不假装仍有内存连接。

### 4.7 调度器放在哪里

不放进 `MeshManager` 主循环（承载 accept/心跳，延迟敏感）。新增 `cb_core::domain::tasks` 执行体，作为 `TaskTracker` 监管的结构化任务运行，登记 `CoreTasks`，有界 `TaskCmd`；向网络只发消息，复用 `mesh` 的 Endpoint 路由与信任状态。任务不持连接句柄；网络自愈重建后任务回 `Queued`，不是 `Failed`。迟到的旧会话事件由 `MeshManager` 的 `session_epoch` 丢弃。

### 4.8 安全边界与策略权威（对端输入全部不可信）

- 目标目录由接收方 `profile_policy` 决定；`TaskOffer` 不携带任何路径，只带 `rel_name`、大小与 `blake3_hex`；
- `util::path` 的三个路径闸门（`validate_rel_name`、`safe_join_rel`、`ensure_within_root`）是所有落点的唯一出口；符号链接必须被 `ensure_within_root` 拦住；
- offer 上限：文件数 `MAX_TASK_FILES`、总字节、单文件，均受 `profile_policy`/尺寸限额约束；控制帧 ≤ 256 KiB；
- 接收前磁盘守卫按任务配额检查；
- `trusted_peers.accept_from` 是硬闸门；任务接受策略（手动确认 / 同账号自动接受）在 `profile_policy` 中配置，默认手动确认；
- 任务消息只在 `OPAQUE + EKM` 绑定通过且信任状态为 `Trusted` 后处理；`PendingTrust` 不得接收剪贴板元数据或任务字节；
- 发送端只读"本机发起时登记的文件"，不解析对端给的任何路径（与 F1 `strip_local_paths` 同一原则）；
- 接受策略、目标目录、配额全部由 Core 唯一持久化，壳通过 `task_control` 或策略命令修改，Core 以 `PolicyUpdated` 广播，遵循 `UI Intent → Core Command → Core State/Event → UI Render` 的单向数据流；壳不得维护影子业务开关。

### 4.9 剪贴板共享引擎，但不进任务调度器

剪贴板路径在 M1 就换成 `TransferRef::ClipboardBlob` + `ClipboardBlobSink`，行为对用户保持一致；它**不**经过 `domain::tasks`，因此没有"每个粘贴多一次调度"的延迟风险，也不存在"两套引擎"。由于统一引擎支持 16 KiB 已验证组续传，剪贴板大对象也自动获得安全续传能力；将来若要让大图/大文件走隐式任务获得暂停/重试，只需把直通路径换成 `TaskCmd::ensure`，是接线改动，不是架构改动。

### 4.10 反重复：唯一接缝 + 机械门禁

**复用（任务层禁止重写）**：区间规划/流数自适应、bao 证明编解码、数据源读取与分块、写入器/区间账本/已验证组校验、传输状态机、结束收口、尺寸准入、Endpoint 路由与连接管理、类型化事件。

**新增（只允许出现在任务层）**：任务表与任务状态机、`TaskOffer/TaskReply/TaskFileDone/TaskControl`、调度与文件级重派、目标目录与落点安全、`TaskUpdated`。

门禁对齐 [architecture-v4.md](../architecture-v4.md) §9.1，并另加任务层约束：

1. **依赖方向 DAG**：`L0 ← L1 ← L2 ← L3` 严格单向；`cb_core::transfer` 零业务表/业务模块依赖；`domain::tasks` 不得直接依赖 `iroh` 传输 API、ALPN 名或 bao 证明符号，只能通过 `mesh`/`transfer` 的接口；
2. **能力唯一出处**：哈希唯一出口（`util::hash` / `blake3`）、时间唯一出口（`util::time`）、路径安全唯一出口（`util::path`）；用 `clippy.toml` 的 `disallowed_methods`/`disallowed_types` 与注入测试守住；
3. **执行与背压契约**：禁止裸 `tokio::spawn`（全归结构化 `TaskTracker`）；禁止 `let _ = *.try_send(...)` 静默丢关键命令；`async fn` 禁止直接阻塞写库；`health()` 零 SQL/零通道往返；
4. **数据面零拷贝红线**：`UniFFI` 控制面 DTO 中不得出现大载荷 `Vec<u8>`/Base64 文本字段（仅允许 ≤ 缩略图/摘要上限）；文件路径只走受控路径/句柄通道；
5. **跨端绑定同步**：CI 锁死 `uniffi` 与 `uniffi-bindgen-cs` 版本，生成绑定差异检查，Windows/Android/macOS 编译与冒烟测试全绿；
6. **任务专属**：`TransferState` 迁移只允许在 `cb_core::transfer` 内；任务落点必须经 `util::path` 三个闸门；任务事件只允许类型化 `TaskUpdated`/`TransferProgress`。

### 4.11 已否决的备选（防重新提议）

| 备选 | 否决理由 |
|---|---|
| 发送方推送数据面 | 接收端要重写一套准入/背压/账本；且"缺哪些组"的权威在接收方，推送要复制账本 |
| 三档优先级 + 计费网络 + 抢占 | 没有后台消费者，YAGNI；先单队列 + 交互直通；网络成本由壳判断后调 `task_control` |
| 部分接受（LocalSend 式 `rejected_indices`） | 发送方可以拆任务；先全接受/全拒绝 |
| 任务层自建每块 checksum | v4 的统一校验是引擎内的 bao-tree 16 KiB 验证组，任务层不另造每块校验消息 |
| 用户可见的 TransientError/Verifying/Offering | 用 `reason` 字段表达，避免状态爆炸；校验进度用 `Running{reason:"verifying"}` |
| 跨设备内容去重（按 `blake3_hex` 跳过） | 哈希变成预言机（可探测对端是否持有某文件），隐私代价大于收益 |
| 单 offset 续传 / `-c` 式续传 | 多流并行写入非连续，会拼出"中间是零"的文件（aria2 实测教训）；必须以已验证组位图为准 |
| 剪贴板走任务调度器（M1 就统一入口） | 交互热路径多一次排队；M1 先共享引擎、直通控制面 |
| 保留 v3 的 CAS 禁止续传（F6） | 16 KiB 组已验证，续传安全；统一生效，不保留特殊分支 |
| 应用关闭把任务写成 `Paused` | 重启后无法自动回 `Queued`；改为 `Queued{reason:"app_restart"}`，区分用户暂停与系统挂起 |

## 5. 详细落点

### 5.1 协议与 ALPN（`cb/ctrl/4`、`cb/blob/4`；版本区间 + 能力位）

v4 废弃 v3 的"单版本号严格相等"与 `PROTOCOL_VERSION += 1`。会话建立时 `Hello` 携带：

```rust
Hello {
    min_protocol_version: u32,
    max_protocol_version: u32,
    capabilities: BitFlags,      // TASK_TRANSFER / BAO_MULTI_RANGE / CLIPBOARD_MULTI_MIME ...
    device_name: String,
    nonce: Nonce,
}
```

- 双方在 `min_protocol_version..=max_protocol_version` 内取交集；未知非关键扩展字段平滑忽略；
- 任务消息只有在共同协商出 `Capabilities::TASK_TRANSFER` 能力位后才可发送；`BAO_MULTI_RANGE` 缺失时退化为单流/全量请求，不拒绝任务本身；
- 版本区间与能力位属于 `cb/ctrl/4` 会话握手，与 OPAQUE/EKM 绑定、`PendingTrust` 状态机衔接（[architecture-v4.md](../architecture-v4.md) §2.2、§2.3、§3.3）；
- v4 不与 v3 互通；`cb/ctrl/4`、`cb/blob/4` 线协议全新，v4.x 内通过版本区间 + 能力位平滑兼容。

#### 5.1.1 控制消息（`cb/ctrl/4`）

```rust
TaskOffer {
    task_id: String,
    files: Vec<TaskFileOffer>,       // 上限 MAX_TASK_FILES（初值 512，须保证整帧 ≤ 256 KiB）
    total_bytes: u64,
    created_ts_ms: i64,
}
TaskFileOffer {
    index: u32,
    rel_name: String,                // 仅相对名，不含目录/盘符/URI；过 util::path 校验
    size_bytes: u64,
    blake3_hex: String,              // 32 字节 BLAKE3 Root Hash，十六进制
}

TaskReply {
    task_id: String,
    accepted: bool,
    code: Option<TaskErrorCode>,     // 拒绝时必填，如 TASK_DENIED / TASK_NO_SPACE
    message: Option<String>,
}

TaskFileDone {
    task_id: String,
    file_index: u32,
    blake3_hex: String,              // 接收方已验真并提交后回执
}

TaskControl {
    task_id: String,
    action: TaskControlAction,       // Pause / Resume / Cancel
    reason: Option<String>,
}
```

- **统一命名**：取消不再使用单独的 `TaskCancel`；`TaskControl` 覆盖 pause/resume/cancel，`TaskControlAction` 为强类型枚举。接受/拒绝仍由 `TaskReply` 表达；
- `TaskFileDone` 是接收方在 `commit_verified` 成功后发送的完成回执；发送方据此推进自己一侧的文件状态；
- `TaskControl` 的接受/拒绝通过任务状态和 `TaskErrorCode` 回传；`Retry` 仅作为本地调度动作，不新增线协议消息；
- 错误码（除各平台现有的错误枚举外）：`TASK_DENIED`、`TASK_CONFLICT`、`TASK_NO_SPACE`、`TASK_TOO_LARGE`、`TASK_OFFLINE`、`TASK_SOURCE_CHANGED`、`TASK_VERIFY_FAILED`、`TASK_UNSUPPORTED`；
- 任务消息只在认证、信道绑定与 `Trusted` 判定之后处理；未认证连接发任务消息 → 忽略 + 计数，不断会话。

#### 5.1.2 数据面（`cb/blob/4`）

```rust
TransferTarget {                       // TransferRef 的线协议形式
    ClipboardBlob { item_id: String, blake3_hex: String },
    TaskFile      { task_id: String, file_index: u32, blake3_hex: String },
}

BlobRequest {
    transfer_id: String,               // 一次文件传输尝试；由接收方生成
    target: TransferTarget,
    range: ChunkRange,                 // 16 KiB 验证组对齐；尾组可短
}
ChunkRange { offset: u64, length: u64 }

BaoChunk {                             // 实际分帧名可封装在 cb/blob/4 帧层
    group_index: u64,
    payload_len: u32,
    proof: ByteBuf,                    // bao 证明
    data: ByteBuf,                     // 16 KiB 验证组数据
}
```

- 每条 `cb/blob/4` bidi 流对应一个连续 `ChunkRange`；接收端按 RTT/体积自适应开启 1–6 条并行流，将缺失区间切分后分发；
- 流内顺序：接收端发 `BlobRequest` → 发送端返回连续 `BaoChunk` → FIN。发送端拒绝或中途失败时以流 reset + 控制面错误码表达；不引入旧式 `ContentGet/ContentBegin/ContentEnd/ContentCancel`；
- `transfer_id` 关联同一文件尝试的多个流；任务级对账仍使用 `task_id/file_index/blake3_hex`；
- 取消路径：`TaskControl{Cancel}` + 本地传输引擎取消并 reset 对应 `cb/blob/4` 流；不新增传输层消息；
- 接收端在每个 16 KiB 组到达时即验真、定位写入并更新已验组位图；全部组验真后调用 `ByteSink::commit_verified`，不重读整文件。

### 5.2 传输引擎改造（`cb_core::transfer`）

| 职责 | v4 要求 |
|---|---|
| 接缝 | 只通过 `TransferRef`/`ByteSource`/`ByteSink` 与上层交互；引擎不查任务/剪贴板表 |
| 校验 | 统一 `BLAKE3 + bao-tree` 16 KiB 验证组；小对象 ≤16 KiB 无 outboard；finalize 零二次读盘 |
| 证明 | 发送端按需生成/缓存 bao outboard（≤16 KiB 不需要）；接收端每组即时对照 Root Hash 验真 |
| 续传 | 16 KiB 已验组位图 + `ChunkRange` 缺失请求；剪贴板与任务同路径；不区分 CAS 特殊拒绝分支 |
| 并发 | 单传输 1–6 条 bidi 流自适应；沿用 ADR-002 的探针/回退理念；任务层不覆盖流参数 |
| 落点 | `ByteSink::prepare_staging` / `commit_verified` 分流 CAS 与目标目录；拒绝非验证完成的数据提交 |
| 会话 | 传输不绑定 `session_epoch` 的长期状态；网络重建由上层回 `Queued`，按位图续传 |
| 源校验 | 发送端按 `(size, mtime)` 检查源文件；变化或证明不匹配 → `TASK_SOURCE_CHANGED` / `TASK_VERIFY_FAILED` |

### 5.3 任务层（新增，`cb_core::domain::tasks`）

- `domain::tasks`：命令面、执行体宿主、单队列调度、状态机、启动恢复；
- 任务表 CRUD 与查询（写连接 / 只读池）放在 `state.db` 的存储模块；
- 读取 `profile_policy` 中的接受策略、目标目录、配额；变更后由 Core 发 `PolicyUpdated`；
- 只向 `mesh`/`transfer` 发命令，不直接持有连接、流或 bao 证明。

### 5.4 Profile `state.db` 中的任务表

Profile 物理隔离后，任务表位于 `<data_root>/profiles/<profile_id>/state.db`；`account_uid` 不再需要，对端主键是 Ed25519 `EndpointId`，哈希列为 `blake3_hex`。任务表是 v4 新 Profile 的初始 schema 的一部分，不沿用 v3 的 `SCHEMA_VERSION = 7` 与 `6 -> 7` 迁移；v3 无任务数据，`cb_migrate_v3` 不导入任务。

```sql
CREATE TABLE IF NOT EXISTS transfer_tasks (
  task_id TEXT PRIMARY KEY,
  endpoint_id TEXT NOT NULL,                  -- 对端 Ed25519 EndpointId
  direction TEXT NOT NULL CHECK (direction IN ('outgoing', 'incoming')),
  state TEXT NOT NULL CHECK (state IN ('Queued', 'Running', 'Paused', 'Completed', 'Failed', 'Cancelled')),
  reason TEXT,
  files_total INTEGER NOT NULL,
  files_done INTEGER NOT NULL DEFAULT 0,
  files_failed INTEGER NOT NULL DEFAULT 0,
  bytes_total INTEGER NOT NULL,
  bytes_done INTEGER NOT NULL DEFAULT 0,
  retry_count INTEGER NOT NULL DEFAULT 0,
  current_transfer_id TEXT,
  destination_root TEXT,                      -- incoming：接收时 profile_policy 目标目录快照；outgoing：NULL
  created_ts_ms INTEGER NOT NULL,
  updated_ts_ms INTEGER NOT NULL,
  last_error_code TEXT,
  last_error TEXT
);
CREATE INDEX IF NOT EXISTS idx_tasks_endpoint_created ON transfer_tasks(endpoint_id, created_ts_ms DESC);
CREATE INDEX IF NOT EXISTS idx_tasks_state ON transfer_tasks(state);

CREATE TABLE IF NOT EXISTS transfer_task_files (
  task_id TEXT NOT NULL REFERENCES transfer_tasks(task_id) ON DELETE CASCADE,
  file_index INTEGER NOT NULL,
  rel_name TEXT NOT NULL,
  size_bytes INTEGER NOT NULL,
  blake3_hex TEXT NOT NULL,                   -- 32 字节 Root Hash
  state TEXT NOT NULL,
  bytes_done INTEGER NOT NULL DEFAULT 0,
  attempts INTEGER NOT NULL DEFAULT 0,
  last_error_code TEXT,
  local_path TEXT,                            -- outgoing：本机源文件绝对路径；incoming：NULL
  committed_path TEXT,                        -- incoming：终验后目标绝对路径
  verified_groups BLOB,                       -- incoming：16 KiB 验证组已验位图，供跨重启续传
  PRIMARY KEY (task_id, file_index)
);
```

- `verified_groups` 是任务续传的唯一持久化位图，不再使用 `staging/tasks/<task_id>/<file_index>.cbpart`；
- 暂存布局仅为 `staging/tasks/<task_id>/<file_index>.part`，`clear_cache` 不触碰它；
- 目标目录在接收时从 `profile_policy` 解析并快照到 `destination_root`，之后策略变更不移动在途任务；
- 强校验器是 `(blake3_hex, size_bytes)`；不再出现 `sha256_hex`，不再有 `account_uid` 过滤列。

### 5.5 事件（类型化）

- 新增 `CoreEvent::TaskUpdated`：
  `task_id, endpoint_id, direction, state, reason, files_total, files_done, files_failed,
  bytes_total, bytes_done, retry_count, error_code, current_transfer_id`；
- `CoreEvent::TransferProgress` 增加可选 `task_id` 与 `direction`，并保留 200 ms 节流；
- 发送端也产生进度（本地聚合已发送字节），与接收端在不同设备，不冲突；
- 事件由 `UniFFI` 生成强类型回调/异步流，不再以 JSON 字段名拼装；关键状态事件与可合并进度事件使用不同投递策略；
- 类型化事件回调受 `shutdown()` 的物理静默闸门保护，返回后不再触达宿主内存。

### 5.6 FFI（`crates/cb_core_ffi`）：UniFFI 控制面 + 零拷贝路径通道

**移除**：v3 的 34 函数 JSON C ABI、三份手写 `clipbridge_core.h`、`CB_FFI_ABI_MINOR`、`HEADER_SYMBOL_COUNT`；本规格不再新增 `cb_task_*` 原始导出、三份头文件或 JSON 入口，也不改变任何 C ABI 符号计数。

**新增**（全部由 `UniFFI` 生成 C# / Swift / Kotlin 强类型绑定）：

| 控制面入口 | 语义 |
|---|---|
| `task_create` | 发送方：提交对端 `EndpointId`、文件路径句柄、可选 `rel_names` → `task_id`；校验与入队立即返回，哈希/落库/调度在后台 |
| `task_list` | 类型化查询（`state`/`direction`/`endpoint_id`/keyset 游标/`limit`）→ 任务页；只读连接池，受 store deadline 约束 |
| `task_control` | 接受/拒绝/暂停/继续/取消/重试等类型化动作；幂等；结果通过 `TaskUpdated` 事件推进 |

- 发送侧文件路径由壳通过**零拷贝路径通道**（受控本地路径/句柄）交给 Core；`task_create` 只携带路径句柄与展示元数据，文件字节永不过 FFI；
- 接收侧目标目录来自 Core `profile_policy`，不经 `task_create` 传入；壳只负责配置策略与展示；
- 大文本/大图/剪贴板正文继续走 [architecture-v4.md](../architecture-v4.md) §6.1 的零拷贝数据面；UniFFI DTO 不得出现大 `Vec<u8>`/Base64；
- 事件：`TaskUpdated` 关键通道，`TransferProgress` 可合并通道；外壳只在启动/重连时拉一次列表，之后靠事件增量，不轮询；
- `uniffi` 与 `uniffi-bindgen-cs` 在 CI 中锁版本配对，生成绑定做差异检查与跨端编译/冒烟。

### 5.7 启动恢复与关闭

- **启动对账**：`Running` → `Queued { reason: "app_restart" }`；校验 `staging/tasks/` 与 `state.db` 的已验组位图；已提交目标文件存在且大小正确 → 标完成；暂存存在而目标不在 → 补提交；都不在 → 回 `Queued` 重拉；
- **关闭**：调度器停派发 → 取消在途 `cb/blob/4` 流 → 非终态任务写 `Queued { reason: "app_restart" }`；不写 `Paused`，不删除暂存与位图；
- **用户暂停**：`Paused { reason: "user" }`，重启保持；**系统挂起**：`Paused { reason: "system_suspend" }`，收到宿主恢复信号后可自动回 `Queued`；
- **清缓存**：`clear_cache` 只处理剪贴板 CACHE/CAS，不触及 `staging/tasks/`，不把任务标 `Failed`；
- **清理**：任务终态记录按保留策略（默认 N 条/30 天，待定）回收；暂存仅在任务被删除/取消或成功提交后清理；启动时扫孤儿暂存，但不误删仍需续传的任务。

## 6. 分阶段落地：对齐 architecture-v4 §9 的 M0–M4

| v4 里程碑 | 任务层交付 | 门禁/验收 |
|---|---|---|
| **M0：基础骨架与 FFI 探针** | 新 workspace 中纳入任务 DTO/事件；`task_create`/`task_list`/`task_control` 的最小 UniFFI 签名；零拷贝路径通道与回调静默闸门探针 | 绑定生成与编译；零拷贝 DTO 检查；三端最小 async/回调测试 |
| **M1：安全组网底座 + 剪贴板核心闭环** | 唯一接缝 `TransferRef/ByteSource/ByteSink` 落地（剪贴板先接）；Profile `state.db` 任务表骨架、`profile_policy` 接受策略/目标目录、`domain::tasks` 调度骨架与类型化 `TaskUpdated`；策略热更新 | 依赖 DAG 与执行契约门禁；剪贴板 Lazy Fetch 经统一引擎、行为不退化；任务表/策略单测 |
| **M2：统一 bao-tree 传输引擎与定向文件任务** | 完整 `TaskOffer/TaskReply/TaskFileDone/TaskControl`、单队列调度、16 KiB 已验证组续传、崩溃恢复、跨卷原子落盘、磁盘守卫；Windows 最小传输页/接受弹窗 | §8 验收；2 GB 传输 finalize < 50 ms；16 KiB 篡改即拒；全路径续传 |
| **M3：多端薄壳升级与 v3 迁移** | Windows 壳切 `UniFFI` 传输页/接受弹窗/托盘/通知；macOS/Android 按各自宿主模式接入；`cb_migrate_v3` 只读导入 v3 剪贴板历史与设备规则（不含任务） | 生成绑定编译/壳测试；v3 导入验收；Android [ADR-006](006-android-notification-clipboard-send.md) 宿主模式 |
| **M4：云端 E2EE Sync 与设备分组** | 任务 Blob 继续复用同一 `TransferRef`/`ByteSink`；开启多源下载与云端/Relay 场景的路径选择；不改变任务状态机 | 云端适配器回归；Space 密钥与多源数据源扩展 |

M1 就把接缝做在引擎里，剪贴板与任务共享同一个引擎，不存在"先两套、以后再合并"的返工；M2 的续传依赖 M1 的 16 KiB 验证组与已验组位图，不推翻 M1。

## 7. 需要 owner 拍板的点

v4 架构已经关闭原先多项开放项：

| 原开放项 | v4 结论 |
|---|---|
| 目标目录 | 由 Core `profile_policy` 统一配置；接收时快照为 `destination_root`；对端不能指定路径 |
| 接受策略 | Core `profile_policy`（默认手动确认；同账号自动接受需对端 `Trusted`） |
| 是否允许发给离线设备排队 | 允许；任务即持久队列，`Queued` 等对端上线（mDNS/地址簿/Relay） |
| 续传位图粒度 | 16 KiB bao-tree 验证组；不使用 1 MiB `.cbpart` 或 256 KiB 分块位图 |
| Android 落点 | Core 只写应用私有目录，壳用 SAF 导入 `content://`；目标目录策略仍归 Core |
| Windows 是否先行 | 按 architecture-v4 §9.2：M1/M2 Windows 主力壳，Android/macOS 在 M3 推进 |

仍需拍板：

- [ ] 任务完成记录保留多少条/多久（默认候选：最近 200 条或 30 天）？
- [ ] 是否允许单任务临时覆盖目标目录（当前不做，保持 `profile_policy` 唯一权威）？
- [ ] 保存到目标的默认命名冲突策略（自动后缀 vs 提示覆盖）？

## 8. 验收与测试计划

- **基础回归**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`；剪贴板 Lazy Fetch 既有行为不退化；
- **任务单测**：offer 校验、路径安全（`../`、绝对路径、Windows 保留名、超长名）、状态机非法迁移、单飞、`TaskControl` 幂等；
- **双端集成**：双 Core 经 `iroh 1.x`（ALPN `cb/ctrl/4` + `cb/blob/4`）建连：A 发任务 → B 目标目录出现完整文件 → B 的 `blake3_hex` 与 Root Hash 一致 → A 收到 `TaskFileDone` → 双方终态一致；
- **全路径续传**：多流传输中途 kill 接收端，重启后验证"只请求缺失 16 KiB 组、目标文件 Root Hash 正确、无二次全盘读"；剪贴板 CAS 与大文件任务分别回归；
- **篡改**：在 16 KiB 组内翻转任意字节，接收端在该组立即中止，目标目录不出现半文件；Root Hash 不符时报告 `TASK_VERIFY_FAILED`；
- **恢复与关闭**：崩溃后任务回 `Queued{reason:"app_restart"}`；用户暂停跨重启保持 `Paused{reason:"user"}`；系统挂起在宿主恢复后自动回 `Queued`；无遗留 `Running`；
- **公平性**：1 个大任务 + 连续粘贴，剪贴板 `ensure_content_cached` 的 p95 不劣化；交互优先；
- **传输层**：任务传输期间控制面心跳/查询 p99 不劣化；`cb/ctrl/4` 与 `cb/blob/4` 分离后控制面不被数据阻塞；网络切换（拔网线/关 Wi-Fi/Relay → 直连）由 `iroh` 的 QNT/QUIC Multipath 处理，任务不因路径切换误判失败；旧会话 `session_epoch` 迟到事件不误标；
- **存储层**：跨卷目标目录（复制 + fsync + rename 回退）；磁盘写满（`TASK_NO_SPACE`）；断电/强杀后目标目录只出现完整文件（无半文件、无零填充）；路径穿越/保留名/超长名全部拒绝；`clear_cache` 后任务暂存与在途任务不受影响；
- **FFI 层**：UniFFI 生成的 C#/Swift/Kotlin 绑定编译；`task_create` 路径通道不携带文件字节；控制面 DTO 不含大载荷；`shutdown()` 后回调静默；
- **门禁**：§4.10 的六组机械门禁；现有架构测试全部通过。原 v3 的 `hub_concurrency_probe` 仅作为历史基准，不再作为 v4 任务门禁。

## 9. 与既有文档的关系

- [ADR-012](012-architecture-v4-reset.md) 与 [architecture-v4.md](../architecture-v4.md)：本文的权威上位文档；冲突时以上位文档为准；
- [ADR-002](002-adaptive-large-file-transfer.md)：v3 数据面阶段 A / B1 / B2 / C1 的历史实证；其多流自适应与"控制/数据分离"理念被 v4 承接，但 `quinn` 参数、连接池/多端点与 SHA-256 整文件校验不进入 v4；
- [ADR-001](001-auth-opaque-removal.md)、[ADR-003](003-account-password-entropy.md)：OPAQUE、Argon2id 与 `AccountRootKey` 是任务消息认证与信任判定的前置；任务只在 `Trusted` 后传输；
- [ADR-006](006-android-notification-clipboard-send.md)：Android 的 Mobile 宿主模式与通知栏入口是任务接收/发送的外壳形态；
- `ClipBridge项目核心文档.md` §4.2.2 B / §4.2.5：本文在 v4 目标架构下把定向传输从"v2 非目标"转正；该文档 §4 仍记录 v3 已实现代码，直至 v4 切代完成；
- v3 的 `session/transfer`、`planes/task`、`store/schema` 等模块名只出现在历史对照中；v4 以 `cb_core::transfer`、`domain::tasks`、Profile `state.db` 为准。

## 10. 全栈设计（L4 → L0）

### 10.1 L4 产品与外壳

产品模型：每个设备一个"传输"入口；发送 = 选文件/拖拽 → 选设备 → 建任务；接收 = 弹窗展示设备名/文件数/总大小 → 接受/拒绝；任务列表展示 6 个状态 + 进度 + 暂停/继续/取消/重试；完成后一条通知/Toast，可从列表打开目标目录。剪贴板粘贴路径不变。

平台差异（各自外壳负责，Core 不感知）：

| 平台 | 传输 UI | 后台/生命周期 | 落点 |
|---|---|---|---|
| Windows（v4 M1/M2 先做） | WinUI3 传输页 + 接受弹窗 + 托盘进度 + Toast + 任务栏进度 | 应用退出 = 持久化 `Queued{reason:"app_restart"}`，重启自动续传；无系统级后台服务 | 发送侧文件夹选择器给出普通源路径；接收目标目录由 `profile_policy` 管理，Core 直接 `rename` |
| Android（v4 M3，外壳就绪后） | 通知（进度 + 暂停/取消） + 应用内列表 | Android 14+ 用户发起数据传输作业 / `dataSync` 前台服务；Doze 与 6h 配额是已知限制，超时/后台按 `Paused{reason:"system_suspend"}` 处理，回前台可自动回 `Queued` | **SAF 由壳导入**：Core 写应用私有目录，完成后壳用 `ACTION_OPEN_DOCUMENT_TREE` 持久化权限导入 `content://`；Core 不碰 `content://` |
| macOS（v4 M3，外壳就绪后） | 菜单栏 + 窗口 + `UNUserNotificationCenter` | 应用退出 = `Queued{reason:"app_restart"}`；无后台服务 | 沙盒：`NSOpenPanel` 选目录 + security-scoped bookmark；目标目录策略仍归 Core，Core 写容器、壳按 bookmark 搬运 |

策略归属：是否在计费网络/低电量下继续，是**壳**的判断（Core 不读网络成本）；壳调 `task_control(pause/resume)`。目标目录与接受策略由 Core `profile_policy` 管理，壳只修改、展示和遵循 `PolicyUpdated`。6 个 Core 状态到 UI 的映射固定为：`Queued`（等待/重试中） / `Running`（99% 时显示校验中） / `Paused` / `Completed` / `Failed`（展示 `error_code` + 文件级失败数） / `Cancelled`。

### 10.2 L3 API / FFI

| 入口 | 语义 | 线程/阻塞 |
|---|---|---|
| `task_create` | 只用于**发送方**：`{endpoint_id, sources: Vec<PathHandle>, rel_names?}` → `{task_id}` | 入口只做参数校验 + 入队；BLAKE3/落库在后台，返回后才有进度事件 |
| `task_list` | `{after_cursor?, state?, direction?, endpoint_id?, limit?}` → `{tasks, next_cursor}`，keyset 分页 | 只读池查询，受 store deadline 约束 |
| `task_control` | `accept`/`reject`/`pause`/`resume`/`cancel`/`retry`，幂等 | 入队，结果走 `TaskUpdated` 事件 |

- 错误：同步返回的只有入口错误（`InvalidArgument`/`CoreBusy`/`FileNotFound` 等类型化错误）；业务失败走 `TaskUpdated{state:Failed, error_code}`；
- `task_create` 不接受文件字节或大文本；文件路径只经零拷贝路径通道；
- `Hello.capabilities` 包含 `TASK_TRANSFER`，版本区间协商替代严格相等；
- 事件：`TaskUpdated` 关键通道；`TransferProgress` 带可选 `task_id`/`direction`；
- 外壳**不轮询**：列表只在启动/重连时拉一次，之后靠事件增量；
- 控制面由 `UniFFI` 自动生成 C#/Swift/Kotlin 绑定；移除三份手写头文件与 34 函数 JSON ABI。

### 10.3 L2 任务编排

- 调度循环：单个结构化 async 任务，`select!` 在「`TaskCmd` / 对端信任与在线事件 / 传输结果 / 退避定时器 / `PolicyUpdated`」；
- 派发规则：每 peer 同时 1 个文件在传，全局 2 个；交互占用传输资源时退避（见 §4.5）；
- 哈希流水线：创建任务后先算各文件 BLAKE3（流式，CPU 槽位），任务 `Queued{reason:"hashing"}`；结果写回 `blake3_hex`/`size`；重试时用 `(size, mtime)` 校验，未变则复用，变了报 `TASK_SOURCE_CHANGED`；
- 持久化频率：状态迁移立即写；字节进度**合并**为 1 次/秒或每 8 MiB（避免写放大）；
- 恢复：启动时非终态任务 → 校验暂存 + `verified_groups` → `Queued{reason:"app_restart"}`；见 §10.6 的提交顺序；
- 幂等：`(task_id, file_index, blake3_hex)` 三元组；重复 offer/请求/file-done 全部 no-op；
- 任务不持有到对端的连接；在线状态来自 `MeshManager`，迟到的旧会话事件按 `session_epoch` 丢弃。

### 10.4 L2 会话与协议

- 4 条控制消息：`TaskOffer / TaskReply / TaskFileDone / TaskControl`；数据面用 `BlobRequest` + `BaoChunk`；
- **鉴权闸门**：任务消息只允许在 `OPAQUE + EKM` 绑定通过且信任状态为 `Trusted` 后处理；`PendingTrust` 不接收任务字节；未认证连接发任务消息 → 忽略 + 计数，不断会话；
- 超时：offer 回复 60 s（超时回 `Queued`，可重试）；传输空闲 30 s（沿用传输层）；finalize 30 s；任务整体无进展 30 min → `Failed`；
- 顺序：同一 peer 内**逐文件串行**（一个文件完成再拉下一个）；任务之间由调度器串行/全局 2；
- `TaskControl`：任一方 pause → 双方置 `Paused`；resume → 双方回 `Queued`；cancel → 终态 + 本地取消在途 `cb/blob/4` 流；
- 会话死亡/网络重建 → 任务回 `Queued`（不是 `Failed`）；重连续传靠已验组位图；`iroh` 路径切换由底层处理，不要求任务重开会话；
- 版本/能力协商在 `cb/ctrl/4` 会话建立时完成；`TaskOffer` 跨版本兼容靠能力位，不靠严格相等。

### 10.5 L1 传输 / `iroh 1.x`（"传输层怎么办"的直接回答）

v4 的传输底座是 `iroh 1.x`（底层 `noq` QUIC）：

| 项 | v4 选择 | 依据 |
|---|---|---|
| Endpoint | Core 唯一 `iroh::Endpoint`；`EndpointId` 即 Ed25519 公钥 | [architecture-v4.md](../architecture-v4.md) §2.1、§3.1 |
| ALPN 路由 | `Router` 按 ALPN 分发 `cb/ctrl/4`、`cb/blob/4` | 控制/数据物理分离 |
| 发现与直连 | mDNS 局域网发现；地址簿保存最近可用地址 | 零外网依赖、零中继流量 |
| 跨网 | QNT NAT 穿透 + QUIC Multipath；先 Relay 后直连 | 移动端切网自动兜底 |
| Relay | 自托管 `iroh-relay`；`relay_mode = Disabled/Custom/Default` | 只转发密文，个人可自托管 |
| 信任 | RFC 7250 RPK 双向 TLS 1.3 + EKM/OPAQUE 绑定 + `PendingTrust`/`Trusted` | 消除自签证书与 TOFU |
| 协议演进 | 版本区间 + `Capabilities`（`TASK_TRANSFER` 等） | 平滑 v4.x 兼容 |
| 会话唯一性 | 唯一 `MeshManager` + `session_epoch`；双边建连按 `EndpointId` 字典序裁决 | 消除双轨状态机 |

**任务层不自行改传输参数**，只约束"怎么用"：

1. **连接拓扑**：任务与剪贴板共用唯一 `Endpoint`；数据走 `cb/blob/4`，控制走 `cb/ctrl/4`；不引入数据端点/连接池，不做"单文件跨连接分片"；
2. **流预算**：任务每 peer 同时 1 个文件（1–6 条区间流）；全局 2 个任务文件（不同 peer）；具体流上限与背压由统一传输引擎按架构约束设置；
3. **控制面公平性**：控制与数据位于不同 ALPN，控制面不被数据流队头阻塞；任务传输期间心跳/查询仍应保持低延迟；
4. **0-RTT**：任务层不引入应用层 0-RTT/重放窗口；是否需要底层 0-RTT 由 `iroh` 传输层安全评估，任务不依赖；
5. **连接迁移**：不再由任务层"决定不做"；`iroh`/QUIC Multipath 原生处理 Wi-Fi ↔ 5G、Relay ↔ 直连切换；任务仅在传输或会话真正中断时回 `Queued`，按 16 KiB 已验组续传；
6. **限速/pacing**：不做应用层 pacing；将来加后台车道时在统一传输引擎的写循环加令牌桶（QUIC 无应用级速率 API 时在传输层实现），常量放在 runtime 预算；
7. **发送端哈希**：创建任务时一次流式 BLAKE3 并缓存 Root Hash；重试前用 `(size, mtime)` 校验源文件，变了报 `TASK_SOURCE_CHANGED`；不再在传输中重哈希；
8. **背压**：接收端写入预算 + `iroh`/QUIC 流控；任务不额外加缓冲；任务侧唯一新增背压是调度器的"每 peer 1 文件"；
9. **取消**：`TaskControl{cancel}` → 本地传输引擎取消并 reset 对应 `cb/blob/4` 流；不新增传输层消息；
10. **哈希 CPU**：创建时流式 BLAKE3 走 CPU 槽位，与 Argon2 等共享预算；4 GiB 文件在 BLAKE3 多线程实现下远快于 v3 SHA-256 量级，任务 `Queued{reason:"hashing"}` 可见；
11. **不引入重型上层生态**：只用 `iroh` 的传输/发现/中继；不引入 `iroh-docs` / `iroh-gossip`，业务控制面保持自有轻量协议。

### 10.6 L0 存储与文件系统

- **暂存布局**：`staging/tasks/<task_id>/<file_index>.part`；已验组位图在 `state.db` 的 `transfer_task_files.verified_groups`；无 `.cbpart`；
- **目标目录**：`transfer_tasks.destination_root` 是接收时从 `profile_policy` 解析的绝对路径快照（canonicalize 后存）；`TaskOffer` 不携带路径；
- **提交顺序**（崩溃一致性）：写数据并逐组验真 → 检查点位图 → 按 fsync 策略同步 → DB 写"committing + 目标路径" → `rename` → DB 写完成 → 发 `TaskFileDone`。恢复时：DB 有 intent 且目标文件存在且大小/Root Hash 对 → 标完成；暂存在而目标不在 → 补 `rename`；都不在 → 回 `Queued` 重传；位图缺失的组重拉；
- **跨卷**：`rename` 失败 → 复制到 `目标目录/.cbtmp-<uuid>` → fsync → 同卷 `rename` → 删暂存；
- **预分配**：M2 可选 `set_len`（Unix 稀疏 / Windows 零填充），先不做；
- **路径安全**：`validate_rel_name` + `safe_join_rel` + `ensure_within_root`；重名加后缀；Windows 长路径由 `std::fs` 的 verbatim 处理；符号链接由 `ensure_within_root` 的 canonicalize 拦住；
- **Android**：Core 只写应用私有目录（不碰 `content://`），SAF 导入是壳的职责（见 §10.1）；
- **保留与清理**：完成记录保留 N 条/30 天（可配）；启动扫 orphan 暂存；`clear_cache` 不清理 `staging/tasks/`、不把任务标 `Failed`；删除/取消任务时才清理其暂存；fsync 策略沿用 v4 存储策略（大文件可后台补齐，`durable` 仅在真实 fsync 后置位）；
- **与 CAS 的关系**：`staging/tasks/` 不进入 `blobs`，不受 LRU/GC 影响；CAS 的 `staging/blobs/<blake3_hex>.part` 与 `blobs/` 仍由剪贴板路径管理。

### 10.7 运行时与资源

- `cb_core::domain::tasks` 调度器是 `CoreTasks` 监管的结构化任务（无新线程）；命名的阻塞 IO（哈希/rename/fsync）走 blocking 池 + CPU 槽位；
- 写库全部走 `state.db` 单写者句柄（队列 256、5 s deadline），进度写合并（§10.3）；
- 关闭：阶段 1 停派发 → 阶段 4 取消在途传输 → 阶段 5 持久化 `Queued{reason:"app_restart"}`；**不写 `Paused`**；
- 事件：`TaskUpdated` 走关键通道，进度走可合并通道；不新增第二条日志或轮询通道；
- 回调静默：`shutdown()` 排空并置闸后，任何任务/进度回调不得再触达宿主内存。

### 10.8 横切

| 面 | 设计 |
|---|---|
| 威胁模型新增 | offer 洪水（文件数/总字节/每设备任务额度上限 + 速率限制）；路径穿越/保留名/符号链接（§4.8）；磁盘耗尽（磁盘守卫 + 每任务配额）；哈希预言机（不做跨设备去重）；重放（`task_id` 幂等）；bao 证明滥用（每帧/每组大小上限、非法证明立即断流） |
| 崩溃一致性 | §10.6 的提交顺序 + 恢复优先级；目标目录永不出现半文件（先 `rename` 后上报）；已验组位图与数据持久性顺序 |
| 可观测性 | 结构化日志带 `task_id/file_index`；类型化 `TaskUpdated` 带 `reason/error_code`；诊断查询能回答"排队/在传/失败"与原因；主契约不引入 `logs.db` 查询面 |
| 版本/回滚 | v4 版本区间 + 能力位（不再严格相等）；CI 锁 `uniffi`/`uniffi-bindgen-cs` 版本；Profile `state.db` 新布局；不保留 v3 双轨 |
| 测试矩阵 | 纯函数单测；双 Core 集成（真实 `iroh` ALPN）；WAN 延迟/丢包代理；kill -9 崩溃点；跨卷/磁盘满/权限拒绝；篡改 16 KiB 组；Windows CI + Android/macOS 手工；跨端绑定编译 |

## 11. 传输层决策清单（一页速查）

| # | 问题 | 决定 | 理由 | 何时重新评估 |
|---|---|---|---|---|
| 1 | 任务走哪个传输面 | 控制 `cb/ctrl/4`，数据 `cb/blob/4` | 控制/数据物理分离，v4 架构规定 | 需要跨 ALPN 协调新场景 |
| 2 | 每文件几条流 | 1–6 条 bidi 自适应 | 沿用 ADR-002 的多流理念，由统一引擎控制 | 多源下载上线后按数据源扩展 |
| 3 | 同时几个任务文件 | 每 peer 1，全局 2 | 与交互优先和传输引擎预算兼容 | 出现"多任务并行"明确需求 |
| 4 | 是否自行调 QUIC 窗口 | 否；由 `iroh`/统一传输引擎决定 | 任务层不持有传输参数 | 真实链路出现明确瓶颈 |
| 5 | 是否启用应用层 0-RTT | 否；任务不依赖 | 重放风险 + 认证/信任耦合 | 有安全评审结论 |
| 6 | 是否做连接迁移 | 由 `iroh` 的 QUIC Multipath 自动处理；任务不另写迁移 | 切网平滑由传输层负责 | 移动端实测重连成本显著 |
| 7 | 是否限速/pacing | 不做应用层 pacing | 没有后台消费者 | 加后台车道时 |
| 8 | 是否多端点/C2 | 否；唯一 `Endpoint`；多源下载仅预留接口 | `iroh` 统一组网，单文件分片需求尚未出现 | 多源需求确认时 |
| 9 | 发送端哈希 | 创建时一次 BLAKE3，缓存 `(size,mtime)` | 避免传输中重哈希 | 源文件高频变更场景 |
| 10 | 控制面公平性 | 独立 ALPN + 引擎流预算 | 数据不阻塞控制 | 控制面 p99 恶化时 |
| 11 | 取消 | `TaskControl{cancel}` + reset 流 | 不新增传输层消息 | 不需要 |
| 12 | 背压 | 写入预算 + QUIC 流控 | 引擎已有；任务不新增缓冲 | 大内存设备可调 |
| 13 | Relay/穿透 | Core 的 `relay_mode` + QNT + mDNS | 跨网连通与移动切网 | 自托管 Relay 部署策略变化 |

## 附录 A：外部实践对照（2026-12 调研）

### A.1 系统级传输服务的骨架

| 系统 | 骨架 | 我们采纳 | 不采纳 |
|---|---|---|---|
| [BITS](https://learn.microsoft.com/en-us/windows/win32/api/bits/ne-bits-bg_job_state) | Job 9 态；优先级抢占；重试间隔 + 无进展超时；CostPolicy；重启续传；`Complete/Acknowledge` 两阶段 | 瞬态/永久错误区分（用字段，不占状态）、无进展超时、重启恢复（`Queued{reason:"app_restart"}`）、完成回执 | 系统服务形态、优先级抢占、维护窗口、CostPolicy（壳的职责） |
| [UWP BackgroundTransfer](https://learn.microsoft.com/en-us/uwp/api/windows.networking.backgroundtransfer) | `BackgroundTransferGroup`（串行/并行）；`CostPolicy`；重启后 `AttachAsync` | 任务=组、组内串行、重启对账 | 平台后台任务集成 |
| [Android DownloadManager](https://developer.android.com/reference/android/app/DownloadManager) | 系统服务：enqueue + query + pause/resume/remove；5 个状态；reason 码；metered/roaming；跨重启/网络切换重试 | **最小 API 面**（create/list/control）、状态 + reason、系统级重试语义 | 系统服务形态；metered 判断（壳决定） |
| Chromium downloads | 四层：`DownloadManager`（item 集合/调度）、`DownloadItem`（用户可见状态机）、`DownloadJob`（网络）、`DownloadFile`（目标文件）；历史 DB | 四层对应：任务 / `domain::tasks` / 传输引擎 / `ByteSink` / `state.db` | 浏览器特有（保存页、危险文件判定） |

### A.2 断点续传

| 系统 | 关键事实 | 对我们的影响 |
|---|---|---|
| [Bao / BLAKE3 Verified Streaming](https://raw.githubusercontent.com/PetarKirov/sparkles/refs/heads/main/docs/research/content-addressing/bao-blake3.md) | 以 Root Hash 绑定整文件，16 KiB 组可独立验真；乱序区间可并发验证 | v4 全路径统一校验与续传基础；≤16 KiB 不生成 outboard；不需要落盘后整文件重读 |
| [tus 1.0.0](https://tus.io/protocols/resumable-upload) | `HEAD Upload-Offset`；PATCH 偏移不符 409；`Upload-Expires`；Checksum 扩展；Concatenation | 顺序上传才能用单 offset；我们的多流不是顺序的，**不能照搬**；v4 使用缺失 `ChunkRange` 集合 |
| [aria2 控制文件](https://aria2.org/zh/aria2-file/) | 位图（1 MiB 块 + 未完成块内 16 KiB 子位图）；每 60s 保存；删控制文件后 `-c` 会拼出"中间是零"的文件 | 续传必须以**已验组位图**为准，检查点要周期性原子落库；v3 曾照搬 1 MiB sidecar，v4 改用 bao-tree 16 KiB 验证组与 `verified_groups`，不再使用 `.cbpart`；"单 offset 会拼出中间零"的教训仍成立 |
| [RFC 9110 If-Range](https://www.rfc-editor.org/rfc/rfc9110.html) | 强校验器变了就不能续 | `(blake3_hex, size_bytes)` 作强校验器；变更则丢弃暂存重传（`TASK_SOURCE_CHANGED`） |

### A.3 设备间传输协议

| 系统 | 关键设计 | 采纳 | 不采纳 |
|---|---|---|---|
| [LocalSend v2.2](https://github.com/localsend/protocol) | 元数据 offer → 接受/部分接受/拒绝 → 会话 + 每文件 token → 并行上传 → sha 不符 422 → cancel | offer/reply 两步、接收方 BLAKE3/bao 校验、单会话互斥、整文件哈希不符的拒绝语义（v4 提前到 16 KiB 组） | 部分接受、每文件 token（已有 OPAQUE/EKM + `Trusted` + 准入 facts）、发送方推 |
| [PrivyDrop](https://github.com/david-bai00/PrivyDrop/blob/main/docs/ai-playbook/flows.md) | 接收方 `getPartialFileSize()` 决定 offset；`fileReceiveComplete` 回执；目录两级完成；发送重试 5 次退避 | 完成回执（`TaskFileDone`）、两级完成、重试预算 | 以本地文件大小为续传真值（我们以已验证组位图与强校验器为准） |
| [Quick Share](https://www.androidauthority.com/google-quick-share-resume-internet-connection-3522823/) | 直连断开可切互联网继续 | 路径可替换、任务只回 `Queued`；由 `iroh` 的 QNT/Relay/QUIC Multipath 在传输层承接 | 公网中继由 `mesh`/`iroh` 统一处理，任务层不自行实现 |
| [Syncthing 教训](https://forum.syncthing.net/t/failed-items-blocks-scanning-sending/23788) | 失败项阻塞扫描/发送 | 每文件独立终态、失败不拖死任务 | 双向文件夹同步 |

### A.4 不重复造轮子的原则

[DRY/KISS/YAGNI 的队列设计讨论](https://github.com/gw-dg/distributed-system-docs/blob/e9b7d4f6672d59311eecce147a74a95e3550f69f/04-oop-and-ood/dry-kiss-yagni.md)
把过度设计点得很清楚：重试逻辑复制到十一个 handler、为没人要的三种 broker 加三层接口。
本文据此删掉第一版的优先级车道、失败策略、部分接受、额外每块校验与中间态；v4 的 16 KiB 验证组由统一传输引擎的 bao-tree 提供，不是任务层自建的每块校验消息。

### A.5 参考

- BITS：https://learn.microsoft.com/en-us/windows/win32/bits/background-intelligent-transfer-service-portal
- BITS job 状态：https://learn.microsoft.com/en-us/windows/win32/api/bits/ne-bits-bg_job_state
- UWP 后台传输：https://learn.microsoft.com/en-us/uwp/api/windows.networking.backgroundtransfer
- Android DownloadManager：https://developer.android.com/reference/android/app/DownloadManager
- Chromium 下载实现：https://chromium.googlesource.com/chromium/src/+/main/content/browser/download/
- tus：https://tus.io/protocols/resumable-upload
- aria2 控制文件：https://aria2.org/zh/aria2-file/
- RFC 9110：https://www.rfc-editor.org/rfc/rfc9110.html
- LocalSend 协议：https://github.com/localsend/protocol
- PrivyDrop 流程：https://github.com/david-bai00/PrivyDrop/blob/main/docs/ai-playbook/flows.md
- Quick Share 续传：https://www.androidauthority.com/google-quick-share-resume-internet-connection-3522823/
- Syncthing 失败项：https://forum.syncthing.net/t/failed-items-blocks-scanning-sending/23788
- DRY/KISS/YAGNI：https://github.com/gw-dg/distributed-system-docs/blob/e9b7d4f6672d59311eecce147a74a95e3550f69f/04-oop-and-ood/dry-kiss-yagni.md
- Bao / BLAKE3 Verified Streaming：https://raw.githubusercontent.com/PetarKirov/sparkles/refs/heads/main/docs/research/content-addressing/bao-blake3.md
