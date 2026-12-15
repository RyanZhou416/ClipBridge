# ClipBridge v4 目标架构设计

- 状态：**已定稿（目标架构权威文档，待按路线图分阶段实施）**
- 日期：2026-12-15
- 决策锚点：[ADR-012：ClipBridge v4 架构重置](adr/012-architecture-v4-reset.md)
- 与现有文档关系：
  - 本文档是 **v4 下一代终态架构** 的唯一权威设计文档；
  - `ClipBridge项目核心文档.md` §4 继续作为当前仓库 **v3 已实现代码** 的事实记录，直至 v4 切代完成。

---

## 0. 产品本质、演进全景与克制边界

### 0.1 产品本质

ClipBridge 是一个**个人多设备点对点数据交换节点（Personal P2P Data Exchange Node）**，以同一套加密、组网、传输与存储底座承载两个一等业务场景：

1. **剪贴板实时同步（Clipboard Sync）**：毫秒级元数据同步、多表示格式（纯文本 / 富文本 HTML / 图片 / 文件列表）、交互优先的 Lazy Fetch、快速历史检索与 QuickPaste 呼出粘贴。
2. **定向文件传输（Directed File Transfer）**：主动向目标设备发送单/多文件，提供持久任务队列、暂停/恢复、断点续传、磁盘保护与崩溃恢复（承接 [ADR-011](adr/011-directed-transfer-task.md)）。

### 0.2 长期演进全景（3–5 年不推翻重来）

| 阶段 | 核心形态 | v4 架构如何原生承接 |
|---|---|---|
| **近期（v4.0）** | LAN 直连 + NAT 打洞/自托管 Relay、剪贴板多格式（文本/图片/文件）、定向文件传输、Windows 主力壳 | `iroh 1.x` + `BLAKE3/bao-tree` + `UniFFI` + 零拷贝通道 + 双域内核 |
| **中期（v4.x）** | Android 通知栏手动发送（[ADR-006](adr/006-android-notification-clipboard-send.md)）、macOS / Linux 外壳、QuickPaste 与系统级延迟渲染粘贴 | 原生 Mobile/Desktop 宿主分级 + 多端自动生成绑定 + Multi-Representation 条目模型 |
| **远期（v5+）** | 云端 E2EE 账号与离线同步（官方轻服务 / 自建 / S3 / WebDAV）、同账号设备分组共享（如工作组/个人组） | 统一 E2EE OpLog + 不可变 Blobs + 预留 `space_id` 与 Space 对称密钥体系 |

### 0.3 克制边界（明确不做的过度设计）

- **不强绑中心云服务器**：默认纯 P2P 离线可用；Relay 只转发密文、零明文存储；未来云同步是可选 Sync Adapter，不侵入本地核心状态机。
- **不引入重型 `iroh` 上层生态**：只用 `iroh 1.x` 的传输/发现/中继，**不引入 `iroh-docs` / `iroh-gossip`**，保持业务控制面协议轻量可控。
- **不做通用插件总线 / 动态能力框架**：只有 Clipboard 与 Transfer Task 两个明确领域，静态清晰分层即可，不付抽象税。
- **不做 Transactional Outbox / 分布式共识**：Core 与外壳同进程共生，单写者事务 + 单调变更水位 + 启动对账已完整闭环。
- **不做多级抢占式任务优先级车道**：剪贴板交互直通传输引擎，定向文件走单队列，不造复杂的计费网络抢占调度器。

---

## 1. 全局系统拓扑与分层边界

### 1.1 四层垂直架构

```text
┌────────────────────────────────────────────────────────────────────────────┐
│ L4  Native Platform Shells (WinUI3 / SwiftUI / Android Kotlin / Linux)     │
│     · UI 渲染 / 托盘 / 全局热键 / QuickPaste / 通知 / 前台服务              │
│     · 唯一系统剪贴板适配层（读/写/防回环/未来延迟渲染）                     │
│     · OS 原生密钥库注入（DPAPI / Keychain / Keystore）                     │
│     · 宿主 UI 偏好存储；独立轻量日志落盘与查看层（承载 Windows Monaco）     │
├────────────────────────────────────────────────────────────────────────────┤
│ L3  FFI Boundary (crates/cb_core_ffi)                                      │
│     · 控制面：UniFFI（C# / Swift / Kotlin 自动生成强类型 async 绑定）       │
│     · 数据面：极窄 extern "C" 零拷贝原始字节/路径句柄通道（严禁 JSON+B64）  │
│     · 回调静默闸门（Shutdown 物理保证零回调） + 单一结构化日志流回调        │
├────────────────────────────────────────────────────────────────────────────┤
│ L2  Domain & Orchestration (cb_core::domain / runtime)                     │
│     · [Clipboard 域] 摄入/去重/限额策略/元数据广播/直通 Lazy Fetch          │
│     · [Transfer Task 域] 多文件协商/持久任务队列/单队列调度/恢复            │
│     · [Sync 引擎] E2EE OpLog 合并 / Peer 信任状态机 / 策略权威与热更新      │
├────────────────────────────────────────────────────────────────────────────┤
│ L1  Unified Transfer Engine (cb_core::transfer) — 零业务语义               │
│     · 多流自适应并发 · BLAKE3 + bao-tree 16 KiB 边收边验 · 全路径断点续传  │
│     · 仅通过 TransferRef + ByteSource + ByteSink 三道窄接缝对接上层        │
├────────────────────────────────────────────────────────────────────────────┤
│ L0  Mesh, Identity & Storage Foundation                                    │
│     · Mesh：iroh 1.x (noq QUIC + mDNS + QNT NAT 穿透 + 自托管 Relay + ALPN) │
│     · Identity：Ed25519 EndpointId + OPAQUE/TLS 信道绑定 + 三层密钥         │
│     · Storage：Profile 目录物理隔离 SQLite(WAL+FTS5) + CAS/Outboard/Staging │
└────────────────────────────────────────────────────────────────────────────┘
```

### 1.2 能力唯一归属矩阵

| 能力域 | 唯一归属 | 禁止越界项 |
|---|---|---|
| 设备密钥存储介质 | **Shell**（OS 原生密钥库）经启动注入给 Core | Core 不得把明文私钥/裸口令落入普通配置文件 |
| 身份认证、加密、信任判定 | **Core**（`identity` + `mesh`） | Shell 不得直接删改 `tls/` 或密钥目录，也不得绕过 Core 判定信任 |
| 领域策略（采集/共享开关、软硬限额、设备规则、GC 配额） | **Core** 唯一持久化，支持运行时热更新并广播事件 | Shell 不得保存影子业务开关；UI 仅通过 Command 修改、从 State 渲染 |
| 系统剪贴板读写与自写防回环 | **Shell 唯一 Clipboard Adapter** | 页面/ViewModel 严禁直接调用系统剪贴板 API |
| 字节搬运、分块校验、断点续传 | **Core `transfer` 唯一引擎** | Clipboard 与 Task 域严禁各自实现流读写或校验逻辑 |
| 诊断日志持久化与检索（如 `logs.db`） | **独立轻量日志层 / 宿主侧**（消费 Core 日志流） | 不再进入 Core 业务主模型与 UniFFI 跨端主契约 |
| 宿主 UI 偏好（主题、自启、托盘、快捷键、窗口布局） | **各平台 Shell** | 不进入 Core 数据库与跨设备同步范围 |

### 1.3 Crate 布局（严格单向依赖）

```text
repo-root/
├── crates/
│   ├── cb_core/            # 纯 Rust 核心引擎（rlib，零平台 UI 依赖）
│   ├── cb_core_ffi/        # 唯一跨端导出面：UniFFI 控制面 + 零拷贝 C 数据面
│   ├── cb_log_store/       # 可选独立轻量日志存储 crate（供桌面端日志页复用，不耦合 cb_core）
│   └── cb_migrate_v3/      # 独立一次性 v3 core.db → v4 Profile 导入器（未来可整包删除）
├── platforms/
│   ├── windows/            # WinUI3 C# 壳 + 自动生成的 UniFFI C# 绑定
│   ├── macos/              # SwiftUI/AppKit 壳 + 自动生成的 UniFFI Swift 绑定
│   ├── android/            # Kotlin/Compose 壳 + 自动生成的 UniFFI Kotlin 绑定
│   └── linux/              # 未来预留（GTK4/Wayland 等可直接引用 cb_core rlib）
└── tools/
    └── relay/              # 自托管 iroh-relay 部署模板与配置文档
```

---

## 2. 身份、安全与三层密钥架构

### 2.1 三层密钥体系

为同时满足 **LAN 无服务器零门槛配对**、**强抗 MITM 与防冒充**、以及 **未来云端 E2EE 与设备分组**，全系统采用清晰的三层密钥：

1. **设备身份密钥（`DeviceKey`，Ed25519）**：
   - 每台设备首次初始化时随机生成，私钥托付 OS 原生密钥库（Windows DPAPI/Credential Manager、macOS Keychain、Android Keystore），Core 仅在内存中持有。
   - 公钥直接作为 `iroh::EndpointId` 与全局唯一 **`DeviceId`**（32 字节公钥编码）。设备名（`device_name`）仅为可变展示字段，从密码学上彻底杜绝自报 `device_id` 抢注与冒充。
2. **账号根密钥（`AccountRootKey`，256-bit）**：
   - 由用户输入的高熵口令（壳侧创建时强制 ≥12 字符 + 熵门槛，并提供 160-bit 随机恢复密钥生成器，承接 [ADR-003](adr/003-account-password-entropy.md)）经 `Argon2id` 派生。
   - 兼具两大用途：① 驱动局域网 **OPAQUE** 账号证明；② 作为未来 v2 云端 E2EE 与 Space 密钥包装的密码学根密钥，云端全程零明文。
3. **空间数据密钥（`SpaceKey`，256-bit XChaCha20-Poly1305 / AES-256-GCM）**：
   - 每个共享空间（`space_id`）对应独立对称密钥；默认存在一个全局空间 `default`（由 `AccountRootKey` 确定性派生）。未来支持“工作组 / 个人组”时，新增 Space 仅需生成独立 `SpaceKey` 并分发给组内已信任设备公钥。

### 2.2 传输认证与信道绑定握手（彻底闭合 MITM）

`iroh 1.x` 原生采用 **RFC 7250 Raw Public Key 的双向 TLS 1.3**。因此连接一旦建立，双方的 `EndpointId`（Ed25519 公钥）已在传输层经过密码学证明，不再需要自建 X.509 证书体系与 `BlindVerifier`。

在此之上，控制协议握手在 1 个额外往返内完成账号证明与信道绑定：

```text
1. iroh TLS 1.3 (RFC 7250 RPK) 双向认证完成
   → 双方获得不可伪造的 (local_endpoint_id, remote_endpoint_id) 与 TLS 握手导出材料 tls_ekm
2. Control Stream 交换 Hello { min_ver, max_ver, capabilities, device_name, nonce }
   → 预认证硬上限：单帧 ≤ 64 KiB、硬超时 10 s、所有对端字符串字段按字节白名单截断且不落持久化日志
3. OPAQUE (Ristretto255 + Argon2id KSF) 账号证明
   → 产出共享 session_key（不再丢弃！）
4. 双向 KeyConfirmation：
   MAC = BLAKE3-Keyed(session_key, "cb-v4-bind" || sorted(local_id, remote_id) || tls_ekm || nonces)
   → 任一方校验失败立即断连，彻底切断无口令局域网中继 MITM
5. 进入设备准入状态机判定（见 2.3）
```

### 2.3 设备准入状态机与信任策略

所有对端以不可伪造的 **`EndpointId`（公钥）** 为主键维护状态：

```text
Unknown ──(OPAQUE + 信道绑定通过)──► PendingTrust ──(用户确认 / 自动信任策略)──► Trusted
                                          │                                         │
                                       (拒绝)                                    (撤销)
                                          ▼                                         ▼
                                       Revoked ◄────────────────────────────────────┘
```

- `Trusted` 之前严禁交换任何剪贴板元数据或文件字节。
- 策略可配置：`trust_policy = ManualApprove | AutoTrustSameAccount`：
  - 信道绑定已防住全部无口令外部 MITM；
  - `ManualApprove` 提供最高安全底线（防口令泄露后陌生设备静默接入，两端展示同一 6 位安全短码，每设备仅首次确认一次）；
  - `AutoTrustSameAccount` 提供零打扰体验（认证通过自动入库并下发强通知“新设备已加入”，用户随时可一键撤销）。
- **备份与身份边界**：明确区分两类导出——① **数据备份**（仅含 Profile 数据库与可选对象，恢复到新机视为新 `DeviceKey` 身份）；② **加密身份迁移包**（用户独立口令加密导出 `DeviceKey` + Profile，恢复后无缝延续原 `EndpointId` 信任关系）。

---

## 3. 组网、传输与协议层（`iroh 1.x` 底座）

### 3.1 `Endpoint` + per-ALPN `Router`

整个 Core 维护唯一的 `iroh::Endpoint`（基于 `noq` QUIC），通过 `iroh::protocol::Router` 按 ALPN 将入站连接隔离分发到不同处理器，为未来扩展保留极干净的协议复用边界：

| ALPN | 职责 | 说明 |
|---|---|---|
| `cb/ctrl/4` | 握手、OPAQUE 绑定、心跳、OpLog 元数据同步、策略/删除通知、TaskOffer/Reply/Control | 单条长期可靠 bidi 流，优先级高、帧小（≤ 256 KiB） |
| `cb/blob/4` | 统一 `BLAKE3 + bao-tree` 区间字节流传输（剪贴板 Lazy Fetch + 定向文件任务） | 每区间独立 bidi 流，天然避开控制面队头阻塞 |

### 3.2 发现、穿透与自托管 Relay 拓扑

- **零配置 LAN 直连**：启用 `iroh` mDNS 本地发现，同局域网设备直接交换本机地址并建立直连 QUIC，**零外网依赖、零中继流量**。
- **跨网 NAT 穿透与平滑迁移**：跨子网/公网场景下，借助 `iroh` 的 QUIC 原生 NAT 穿透（QNT）与 QUIC Multipath——先通过 Relay 毫秒级联通，后台完成打洞后无感升级到 P2P 直连；移动端 Wi-Fi ↔ 5G 切换由底层连接迁移自动兜底。
- **自托管无状态 Relay（`iroh-relay`）**：
  - Core 支持配置 `relay_mode = Disabled (纯 LAN) | Custom(urls) | Default`；
  - 中继节点仅转发端到端加密的 QUIC 密文包，不持密钥、不落盘业务数据，个人/团队可几分钟自托管。
- **持久化地址簿**：将已知 `Trusted` 设备的最近可用直连地址与 home relay 持久化到 Profile DB，在 mDNS 被企业/酒店 Wi-Fi 隔离时仍可直接按地址/Relay 重连。

### 3.3 协议演化与唯一会话治理

- **版本区间 + 能力位协商**：废弃 v3 的“严格单版本号相等”闸门。`Hello` 携带 `(min_protocol_version, max_protocol_version, capabilities: BitFlags)`，双方协商取交集版本与共同能力位（如 `CLIPBOARD_MULTI_MIME`、`TASK_TRANSFER`、`BAO_MULTI_RANGE`），未知的非关键扩展字段平滑忽略。
- **唯一会话治理（消除双轨状态机）**：
  - 全局仅有一套 `MeshManager`，按 `EndpointId` 维护唯一会话槽位，每个槽位携带单调递增的 **`session_epoch`**；
  - 双边同时建连按确定性 `EndpointId` 字典序裁决保留唯一控制会话；迟到旧连接的退出事件因 `epoch` 过期被无条件丢弃，永不把已重连在线的对端误标离线；
  - 退避带随机抖动（Jitter）与熔断阈值；关闭信号走独立 `CancellationToken`，严禁经可能被挤满的业务命令队列投递 Shutdown。

---

## 4. 统一字节传输引擎（`BLAKE3 + bao-tree`）

### 4.1 零业务语义的唯一引擎

剪贴板正文拉取（Text / Image / FileList 子文件）与定向文件传输共享**同一套** `cb_core::transfer` 字节搬运引擎。引擎完全不感知剪贴板表或任务表，仅依赖三条窄接口：

```rust
/// 传输对象标识（引擎不解释业务含义，仅透传给 Source/Sink 与进度事件）
pub enum TransferRef {
    ClipboardBlob { item_id: ItemId, blob_hash: Blake3Hash },
    TaskFile      { task_id: TaskId, file_index: u32, blob_hash: Blake3Hash },
}

/// 发送端字节源：提供文件/Blob 读取句柄与可选 bao outboard 读取器
pub trait ByteSource: Send + Sync {
    fn open_read(&self, target: &TransferRef) -> Result<SourceHandle>;
}

/// 接收端落点：提供暂存/校验写入句柄，及验证完成后的原子提交动作
pub trait ByteSink: Send + Sync {
    fn prepare_staging(&self, target: &TransferRef, total_len: u64) -> Result<StagingHandle>;
    fn commit_verified(&self, target: &TransferRef, staging: StagingHandle) -> Result<CommittedLocation>;
}
```

### 4.2 `BLAKE3 + bao-tree` 流式验证与全路径安全续传

- **验证粒度**：采用 `bao-tree` 的 `BlockSize(4)`（即 `16 KiB` 验证组 = 16 个 1024 B BLAKE3 叶块）。
- **小对象零开销规则**：内容大小 **≤ 16 KiB**（绝大多数剪贴板文本）不生成、不存储 `.obao` outboard 文件，直接用单个 32 字节 BLAKE3 哈希校验。
- **大对象边收边验（零二次读盘）**：
  - 接收端按需向发送端请求缺失的 `ChunkRange` 集合（`cb/blob/4` 协议，单传输按 RTT/体积自适应开启 1–6 条并行数据流，沿用 [ADR-002](adr/002-adaptive-large-file-transfer.md) 的自适应并发理念）；
  - 发送端流式附带 `bao-tree` 切片证明（额外开销 < 1%）；接收端每收到 16 KiB 即刻对照 Root Hash 验真后写入定位偏移，**任何 1 字节篡改在 16 KiB 粒度立即中止**；
  - **写完即验真完毕**：彻底消除 v3 大文件落盘后必须整盘重读计算 SHA-256 的双倍 IO 损耗；
  - **全路径统一续传**：由于每个已落盘 16 KiB 组均已经密码学验真，**剪贴板大文件 CAS 与定向文件传输统一支持多流断点续传**（不再因防投毒拒绝 CAS 续传），并由本地已验证块位图精确计算下次缺失区间；
  - **面向未来的多源下载**：只要多个在线对端都持有同一 `Blake3Hash`，接收端天然可将不同 `ChunkRange` 派发给不同对端并行拉取。

### 4.3 调度分层：交互直通 + 任务单队列

- **剪贴板 Lazy Fetch（交互优先直通）**：不经过任务调度器排队，直接进入传输引擎抢占流配额，保证用户点击或 `Ctrl+V` 粘贴时的最低首字节延迟。
- **定向文件传输（单队列调度）**：由 `domain::tasks` 驱动，遵循 [ADR-011](adr/011-directed-transfer-task.md) 的极简状态机（`Queued / Running / Paused / Completed / Failed / Cancelled` + `reason` 字段）、全局最多 2 文件并发 / 每对端 1 文件并发、控制面 `TaskOffer → TaskReply → 拉取缺失区间 → TaskFileDone`，网络中断或应用重启后自动回 `Queued` 按位图无缝续传。

---

## 5. 存储、多表示数据模型与混合同步引擎

### 5.1 Profile 目录物理隔离（一账号一目录）

彻底消除“部分表按 `account_uid`、部分表全局共享”的历史不一致：每个账号独立一个物理根目录，多账号切换、清理、整库备份天然原子隔离：

```text
<data_root>/
├── profiles.json                         # 账号索引与当前活跃 profile_id
└── profiles/<profile_id>/
    ├── .profile.lock                     # OS 级排他文件锁（Core 全生命周期持有，彻底保护 restore）
    ├── state.db (+ -wal/-shm)            # 唯一业务 SQLite（WAL + incremental auto_vacuum + FTS5）
    ├── blobs/<xx>/<blake3_hex>           # 不可变物理内容对象（CAS）
    ├── outboard/<xx>/<blake3_hex>.obao   # 仅 >16 KiB 对象的 bao-tree 校验树（可随时重建）
    ├── previews/<xx>/<blake3_hex>.webp   # 小尺寸缩略图缓存（供列表/QuickPaste 快速加载）
    ├── staging/
    │   ├── blobs/<blake3_hex>.part       # CAS 未完成断点续传半成品 + 已验块位图
    │   └── tasks/<task_id>/<idx>.part    # 定向任务半成品（完成后原子 rename 到用户目标目录）
    └── exports/                          # 剪贴板 FileList 供粘贴物化视图（仅按需生成/硬链接）
```

### 5.2 核心数据模型（逻辑条目与物理对象彻底解耦）

```sql
-- 1. 共享空间（默认仅 'default' 一行；为未来“同账号设备分组共享”零成本留位）
spaces(space_id PK, name, wrapped_space_key, created_ms)

-- 2. 物理内容账本（唯一真相：不管文本/图片/多文件子项，一切物理字节归此处管理）
blobs(
  blake3_hex    TEXT PRIMARY KEY,
  size_bytes    INTEGER NOT NULL,
  origin        TEXT NOT NULL CHECK (origin IN ('local_source', 'remote_cache')),
  state         TEXT NOT NULL CHECK (state IN ('missing', 'partial', 'complete')),
  durable       INTEGER NOT NULL DEFAULT 0,   -- 仅真实 fsync 后置 1
  ref_count     INTEGER NOT NULL DEFAULT 0,   -- 单写者事务内原子维护
  pending_gc    INTEGER NOT NULL DEFAULT 0,   -- 原子标删，清扫器异步物理删盘
  last_access_ms INTEGER NOT NULL,
  created_ms    INTEGER NOT NULL
)

-- 3. 逻辑剪贴板条目（支持富剪贴板多表示 + 轻量预览）
clipboard_items(
  item_id          TEXT PRIMARY KEY,
  space_id         TEXT NOT NULL DEFAULT 'default',
  kind             TEXT NOT NULL CHECK (kind IN ('text', 'rich_text', 'image', 'file_list')),
  origin_device_id TEXT NOT NULL,             -- Ed25519 EndpointId
  sort_ts_ms       INTEGER NOT NULL,
  total_bytes      INTEGER NOT NULL,
  preview_text     TEXT,                      -- 截断 ≤256B，供列表瞬间渲染
  preview_thumb_hash TEXT,                    -- 缩略图 blob 引用（极小）
  pinned           INTEGER NOT NULL DEFAULT 0,
  is_deleted       INTEGER NOT NULL DEFAULT 0,
  search_text      TEXT                       -- 仅可搜索纯文本摘要
)

-- 4. 条目 ↔ 物理对象的一对多映射（统一承载多 MIME 表示与 FileList 子文件）
item_representations(
  item_id       TEXT NOT NULL REFERENCES clipboard_items(item_id) ON DELETE CASCADE,
  rep_index     INTEGER NOT NULL,
  mime          TEXT NOT NULL,                -- 如 text/plain, text/html, image/png, application/octet-stream
  rel_name      TEXT,                         -- FileList 子文件相对名（过 util::path 闸门）
  blake3_hex    TEXT NOT NULL REFERENCES blobs(blake3_hex),
  size_bytes    INTEGER NOT NULL,
  PRIMARY KEY (item_id, rep_index)
)

-- 5. 定向文件传输任务（独立于 CAS，不进入 blobs 的缓存淘汰体系）
transfer_tasks(...)
transfer_task_files(...)

-- 6. 信任与权威策略（Core 唯一真相源）
trusted_peers(endpoint_id PK, device_name, trust_state, share_to, accept_from, last_addrs_json, updated_ms)
profile_policy(key PK, value_json, updated_ms) -- 采集/共享策略、软硬限额、GC 配额、信任模式

-- 7. 统一加密变更日志（支撑增量游标、跨设备重连追平、未来云端 E2EE 同步）
oplog(
  seq              INTEGER PRIMARY KEY AUTOINCREMENT,
  op_id            TEXT UNIQUE NOT NULL,       -- 全局幂等键 (origin_device_id + HLC)
  space_id         TEXT NOT NULL DEFAULT 'default',
  entity_type      TEXT NOT NULL,              -- item_upsert / item_delete / item_pin / ...
  hlc_ts_ms        INTEGER NOT NULL,
  payload_blob     BLOB NOT NULL               -- 同步出站时直接以 SpaceKey 封装密文
)
```

### 5.3 存储生命周期与原子不变量

1. **三类数据严格分治**：
   - **`remote_cache`**：受 `cache_max_bytes` 约束，可按 LRU 安全驱逐，驱逐后可按需向在线对端或未来云端重拉；
   - **`local_source`**：默认受保护，**绝不被缓存容量 GC 误删**，仅随历史保留策略或用户显式删除清理；
   - **`staging/tasks/`**：定向传输半成品独立暂存，终验后原子 `rename` 到用户目标目录（跨卷走同目录临时文件 + `fsync` + `rename`），不进入 `blobs`。
2. **删除原子性**：软删条目、递减 `blobs.ref_count`、在 `ref_count == 0` 时标记 `pending_gc = 1` 必须在**同一个 SQLite 写事务**内完成；后台清扫器删除物理文件前在事务内复核 `pending_gc == 1 && ref_count == 0`，彻底根除“并发复用刚被标删的 blob”竞态。
3. **一致读快照**：`list_history` 首拉/翻页与返回 `sync_seq` 必须在同一个 `BEGIN DEFERRED` 只读事务内读取，防止跳过并发写入。
4. **高并发单写者 + 只读连接池**：写操作全部走有界单写者执行体（区分可靠写 / 可重试 / 可丢维护三类语义）；读查询走独立只读连接池，严禁写阻塞健康检查或 UI 列表读取；`status()/health()` 必须为**纯原子无锁快照**（零 SQL、零跨线程往返）。

### 5.4 高性能本地全文检索（SQLite FTS5 铁律）

为避免剪贴板历史达数万条后搜索卡死（吸取 [Deck SQLite Benchmark](https://newreleases.io/project/github/yuzeguitarist/Deck/release/v1.4.5) 的 278 倍实测教训），检索架构强制两条硬规矩：

1. **选择性更新 FTS5**：`clipboard_items_fts` 仅在 `search_text` 发生真实变化（新建/编辑/删除）时更新；置顶、缓存状态、访问时间变化**严禁触发 FTS 删除与重建**，杜绝 SQLite WAL 写放大。
2. **有界候选集检索**：搜索查询严格采用 **`rowid DESC` 有界候选窗口（如最近 500–2000 命中候选）再回主表做条件过滤与时间排序**，严禁对全表 FTS 结果做无界 `bm25 + timestamp` 临时排序。

### 5.5 混合同步架构（LAN P2P 与未来云端同步零割裂）

- **同一份 OpLog 与不可变 Blobs 驱动两种通道**：
  - **LAN / 直连（v4.0）**：对端在线时，在 `cb/ctrl/4` 上基于 `(space_id, last_known_hlc)` 增量交换 `oplog` 条目，按需在 `cb/blob/4` 上拉取 `blobs`；
  - **云端同步（v5+，可选 `SyncTransport` Adapter）**：将相同的 `oplog` 条目与加密后的 `blobs` 块推送至远端存储（官方轻节点 / 自托管 / S3 / WebDAV），客户端本地加密解密、服务端零明文，离线设备上线即可自动追平历史。

---

## 6. 跨端 FFI 边界、零拷贝数据面与日志剥离

### 6.1 控制面与数据面硬分离

严格避免大剪贴板数据（大图、几十 MB 文本、文件列表）经序列化/Base64 跨语言拷贝（避免 [clustercut](https://github.com/keithvassallomt/clustercut/blob/6f50686b9ae1700396939a3b27a436a5c5aecbcb/docs/superpowers/specs/2026-06-07-history-performance-design.md) 实测的 10–20 s 级卡顿）：

| 通道 | 机制 | 承载内容 | 约束 |
|---|---|---|---|
| **控制面（UniFFI）** | `uniffi` + `NordSecurity/uniffi-bindgen-cs`（CI 严格锁版本配对） | 生命周期、策略热更新、设备信任审批、历史轻量分页/FTS 搜索、定向任务创建/控制、类型化事件流回调、结构化日志流回调 | 原生生成 C# `Task<T>` / Swift `async` / Kotlin `suspend` 与强类型 Error；**单次负载软约束 ≤ 256 KiB** |
| **数据面（零拷贝热路径）** | 极窄 `extern "C"` 字节切片接口 + 受控本地文件路径/句柄 | ① 本机大文本/大图摄入（直接传 `(*const u8, usize)` 指针或临时文件路径，Rust 侧单遍流式 `BLAKE3` + 落盘）；② 粘贴读取（返回只读文件路径或零拷贝映射/单次填充缓冲区） | **严禁任何图片/大文本/文件走 JSON 或 Base64 跨 FFI** |

### 6.2 回调静默闸门与并发规则

- **物理防 UAF 关闭闸门**：`cb_core_ffi` 内部维护一把轻量读写闸门（`RwLock<CallbackState>`）。每次触发回调前获取读锁并检查 `active == true`；`shutdown()` 排空后获取写锁将 `active` 置 `false` 并释放回调引用。**物理保证 `shutdown()` 返回后绝不会再有任何回调触达宿主内存**。
- **无粗锁并发**：Core 对象本身线程安全，允许宿主多线程并发调用查询、摄入与长操作（如导出备份），**禁止宿主用单把全局互斥锁串行化所有 FFI 调用**。

### 6.3 剥离 `logs.db` 出 Core 主契约

- Core 不再暴露任何日志查询/分页/删除/统计 API；仅通过单一的 `LogSinkCallback`（或异步批量日志流）向外输出结构化日志记录（时间戳、级别、模块、trace_id、结构化字段）。
- 桌面端（如 Windows 的 Monaco 实时日志页，[ADR-009](adr/009-windows-log-monaco-host.md) / [ADR-010](adr/010-windows-logs-page-residency.md)）接入独立的轻量日志存储模块（`cb_log_store` 或宿主本地日志组件）消费该流，保留全部日志排查体验的同时，让 Core 跨端主契约保持极致精简。

### 6.4 领域策略权威与单向数据流（UDF）

- 采集开关、全局共享策略、每设备收发权限、软硬大小限额、历史与缓存配额、首连信任策略**全部持久化在 Core `profile_policy` / `trusted_peers`**，支持运行时热更新；
- 任何策略变更后，Core 主动向壳发出强类型 `CoreEvent::PolicyUpdated` / `CoreEvent::PeerUpdated`；
- 外壳 UI（首页、设置页、设备页、QuickPaste）严禁维护独立的业务影子字段，严格遵循 **`UI Intent → Core Command → Core State/Event → UI Render`** 的单向数据流。

---

## 7. 多端宿主契约与架构级性能预算

### 7.1 两类一等宿主模式

吸取跨平台共享代码的实践教训，**OS 特性与生命周期策略不强塞进 Core**，而是通过显式生命周期钩子协作：

| 宿主模式 | 适用平台 | 运行特征 | 壳 → Core 必须上报的宿主信号 |
|---|---|---|---|
| **Desktop 常驻模式** | Windows / macOS / Linux | 托盘/菜单栏常驻、持续监听剪贴板、全局热键（`Ctrl+Shift+V`）呼出 QuickPaste、维持长连接 | `on_network_changed`、`on_system_sleep / wake`、`on_window_visibility` |
| **Mobile 按需模式** | Android（[ADR-006](adr/006-android-notification-clipboard-send.md)）/ 未来 iOS | 受系统后台与剪贴板焦点限制（通知栏透明 Activity 捕获、前台服务传大文件、随时可能被系统杀进程） | `on_foreground / on_background`（后台自动降频保活或暂停非任务连接）、`on_network_changed`、前台传输任务接管信号 |

### 7.2 跨端薄壳四律

1. **唯一 OS 剪贴板适配层**：所有剪贴板读/写与自写回环抑制（写前登记摘要令牌，写失败即回滚）收口在单一平台 Adapter 内，禁止任何页面/ViewModel 直接调系统剪贴板 API。
2. **全异步非阻塞**：UI 线程永不执行阻塞 FFI、大文本哈希或磁盘 IO；桌面端历史列表强制轻量投影（只绑定 `preview_text` / 缩略图路径）+ 有界内存缓存（O(1) 索引更新）。
3. **延迟渲染粘贴预留（Desktop 未来能力）**：由于底层条目采用 Multi-Representation 模型，Windows OLE / macOS NSPasteboard / Wayland 后续可直接向系统宣告格式占位，在目标应用真正执行 `Ctrl+V` 时触发 Core 交互直通拉取，实现“无感跨设备直接粘贴大图与文件”。
4. **可控内存常驻**：桌面常驻页（如 Windows WebView2/Monaco 日志页）保留空闲自动回收与严格可见性代次（`visibilityEpoch`）校验，确保不可见期间零 Core 轮询查询。

### 7.3 架构级性能预算（设计目标，以实测门禁守卫）

| 场景 | 架构目标 | 支撑机制 |
|---|---|---|
| Windows 冷启动 → 窗口可见 / 首页可用 | ≤ 350 ms / ≤ 600 ms | 窗口先于 Core 初始化 + 首屏轻量投影 + 异步加载 |
| 本机小文本（≤ 64 KiB）复制 → 发出网络广播 | p50 ≤ 2 ms，p99 ≤ 8 ms | 零拷贝字节摄入 + BLAKE3 单遍 + 单写者单事务 + ≤16 KiB 零 outboard |
| 30 MB 大图复制 → 首页/历史列表出现条目 | ≤ 50 ms（UI 零卡顿） | 控制面/数据面硬分离 + 异步缩略图 + 绝不经 JSON/IPC 传正文 |
| 2 GB 大文件传输（LAN / WAN） | 写完即校验完成（**finalize < 50 ms**） | `BLAKE3 + bao-tree` 16 KiB 边收边验，彻底消除二次全盘重读 |
| 25,000 条历史多条件全文搜索 | p95 ≤ 150 ms | FTS5 `rowid DESC` 有界候选集 + 选择性索引更新 |
| 桌面托盘后台空闲 | CPU < 0.5% 单核，常驻零轮询 | 纯事件驱动 + 可见性门控 + 无锁 `health()` |

---

## 8. 干净切代策略（v3 → v4）与一次性迁移

### 8.1 Breaking Cutover 边界

- **线协议**：v4 启用全新 `iroh` ALPN（`cb/ctrl/4`、`cb/blob/4`），不与 v3 互通；升级后多台设备需同步升至 v4（此后 v4.x 依赖版本区间 + 能力位实现平滑兼容）。
- **FFI 边界**：彻底移除 v3 的 34 函数手写 JSON C ABI 与三份手写 `clipbridge_core.h`，切换为 `UniFFI` 控制面 + 极窄零拷贝 C 数据面。
- **存储目录**：启用全新的 `<data_root>/profiles/<profile_id>/` 目录布局，不原地魔改 v3 表结构。

### 8.2 一次性 v3 本地历史导入（`crates/cb_migrate_v3`）

- 独立 crate，与 `cb_core` 运行态零耦合，未来不再需要兼容 v3 时可整包删除。
- 首次以 v4 启动若在旧数据根检测到 v3 `core.db` 且未迁移，则以**只读方式**打开旧库，执行一次性单向导入：
  - 导入未删除的文本/图片/文件历史元数据至 v4 `clipboard_items` + `item_representations`；
  - 对本地仍存在的旧 CAS blob 重算 `BLAKE3`（>16 KiB 同步生成 `.obao`），按 `origin = local_source / remote_cache` 写入新 Profile；
  - 迁移用户设备名称备注与软硬限额配置；
  - 迁移完成后写入标记文件，**保留旧目录只读不动**（用户确认无误后可手动清理），确保零数据丢失风险。

### 8.3 v3 退役模块清单

以下历史模块在 v4 切代完成后整体退役删除：
- 自研自签 X.509 证书管理与 `BlindVerifier`（由 `iroh` Ed25519 RFC 7250 取代）；
- `cb_core` 内旧 `quinn` 手动端点重建与两套并行的会话退避/拨号状态机（由 `iroh 1.x` + 唯一 `MeshManager` 取代）；
- 手写 34 函数 JSON C ABI 与三份同步头文件（由 `UniFFI` + 零拷贝通道取代）；
- Core 内置的 `logs.db` 查询与 10 个日志 FFI 接口（由独立轻量日志层取代）。

---

## 9. 架构即代码（机械门禁）与分阶段落地路线

### 9.1 v4 机械门禁（保留并升级原 v3 的“架构即代码”工程纪律）

| 门禁类别 | 强制约束 | 检查手段 |
|---|---|---|
| **依赖方向 DAG** | `L0 ← L1 ← L2 ← L3` 严格单向；`transfer` 零业务表/业务模块依赖；`cb_core` 零 `logs.db` 依赖 | `arch` 测试 + workspace crate 物理隔离 |
| **能力唯一出处** | 哈希唯一出口（`util::hash` / `blake3`）、时间唯一出口（`util::time`）、路径安全唯一出口（`util::path`） | `clippy.toml` `disallowed_methods/types`（含注入有效验证） |
| **执行与背压契约** | 禁止裸 `tokio::spawn`（全归结构化 `TaskTracker`）；禁止 `let _ = *.try_send(...)` 静默丢关键命令；`async fn` 禁止直接阻塞写库；`health()` 零 SQL/零通道往返 | `arch` 测试 + 行为集成测试 |
| **数据面零拷贝红线** | 禁止在 `UniFFI` 控制面 DTO 中出现大载荷 `Vec<u8>`/Base64 文本载荷字段（仅允许 ≤ 缩略图/摘要上限） | Schema/API 静态检查 + 性能基准门禁 |
| **跨端绑定同步** | CI 锁死 `uniffi` + `uniffi-bindgen-cs` 版本，生成绑定差异检查 + Windows/Android/macOS 编译与冒烟测试全绿 | GitHub Actions `ci-config` + 三平台流水线 |

### 9.2 分阶段实施路线（每阶段均可编译、可独立验证）

| 里程碑 | 目标 | 核心交付与验收门禁 |
|---|---|---|
| **M0：基础骨架与 FFI 探针验证** | 跑通新 workspace、锁死工具链、验证跨端 FFI 热/冷路径 | ① `crates/cb_core` + `cb_core_ffi` + `cb_log_store` 骨架；② `UniFFI` + `uniffi-bindgen-cs` 在 .NET 10 WinUI3（含 R2R/Native AOT）与 Swift/Kotlin 下生成并跑通最小 async + 回调静默闸门 + 零拷贝字节通道测试 |
| **M1：安全组网底座 + 剪贴板核心闭环** | `iroh 1.x` + 身份信道绑定 + Profile 存储 + 文本/图片/文件剪贴板同步 | ① `iroh` Endpoint/Router + mDNS + 自托管 Relay 配置 + OPAQUE/EKM 双向绑定 + `PendingTrust` 状态机；② Profile 隔离 SQLite（`blobs`/`clipboard_items`/`item_representations`/`oplog` + FTS5 有界搜索）；③ 双节点端到端文本/图片/文件 Lazy Fetch 与 FTS5 25k 行性能基线达标 |
| **M2：统一 `bao-tree` 传输引擎与定向文件任务** | 落地 `BLAKE3 + bao-tree` 边收边验与 ADR-011 定向文件任务 | ① `TransferRef / ByteSource / ByteSink` 三接缝与 16 KiB 流式校验；② 全路径多流断点续传 + 崩溃恢复 + 跨卷原子落盘；③ 2 GB 传输 finalize < 50 ms 与篡改 16 KiB 即拒测试通过 |
| **M3：多端薄壳升级与 v3 数据迁移** | Windows 壳切换 v4、补齐薄壳规范、上线一次性 v3 导入器 | ① Windows 壳切 `UniFFI` + 零拷贝剪贴板适配器 + 独立 `cb_log_store` 承接 Monaco 日志页 + 消除影子开关与 FFI 粗锁；② `cb_migrate_v3` 只读导入验收；③ 推进 macOS 真实绑定与 Android [ADR-006](adr/006-android-notification-clipboard-send.md) |
| **M4：云端 E2EE Sync 与设备分组（Space）** | 释放远期架构潜力，零内核重构 | ① 实现 `SyncTransport` 云端适配器（复用现有 E2EE OpLog + Blobs，支持自托管/S3）；② 激活多 `space_id` 与 Space 密钥分发 UI |
