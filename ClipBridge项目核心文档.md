# 4) Rust核心

## 4.0 Core 文档权威与约定

**本章（第 4 章）是 ClipBridge Core 的唯一权威规范。** 其它文档中关于 Core 架构的描述若与本章冲突，以本章为准；`ClipBridge项目文档.md` 的第 4 章已改为一页指针，不再承载内容（避免第二处事实源）。

### 文档口径标记

本章小节标题后的标记决定你能否据此写代码：

| 标记 | 含义 |
|---|---|
| `【目标态】` | 本次架构设计定稿的结构。**代码尚未实现**（见 `STATUS.md`）；落地前不得据此宣称已完成 |
| `【现状】` | 与仓库当前实现一致，可直接对照代码 |
| `【已否决】` | 经评估明确不采用的备选，见 4.11.3；不得重新提出而不先推翻记录 |

### 本次（v3 目标架构）改动范围

4.0、4.3（整节）、4.4（整章重写）、4.5.1–4.5.2、4.5.4、4.5.6、4.7.1、4.8.1–4.8.2、4.8.4、4.8.6，以及新增 §4.11。

三条设计轴：**生命周期**、**多线程/执行模型**、**代码文件架构**；外加一条横切轴 **能力单一归属**（§4.11）。

### 已被取代的旧口径（保留于 git 历史，不再作为依据）

- `### 4.8.0 2026-04-25 冻结基线`：handle 以“指针地址整数”交付，已被 4.8.4 的**世代句柄**取代。
- 原 4.4 的 `CoreSupervisor / CommandQueue(1024) / EventQueue(4096) / 6 步 shutdown`：**从未实现**（当时的占位文件 `runtime.rs` 已随拆分被 `runtime/` 目录取代，该文件今已不存在），已被 4.4 的“四类执行体 + 六阶段关闭”取代。
- 原 4.3.1 目录树中不存在的 `transfer/`、`cache/` 模块：并入 `session/transfer/` 与 `runtime/`，见 4.3.1。

### 引用约定

每条硬约束尽量给出工业化出处，写法：约束句后紧跟 `[来源](链接)`。目的：未来有人质疑“为什么不用 XX 方案”时，答案与理由已在文档内，见 4.11.3 与 4.11.5。

---

## 4.1 设计原则

* **共享内核**：所有跨平台逻辑尽量放 Core（发现/会话、协议、缓存、历史、Lazy Fetch）。
* **按需取用**（Lazy Fetch）：复制只广播**元数据**；粘贴/点击时才拉**正文**。
* **事件驱动**：Core 通过回调把设备上下线/新元数据/传输进度推给壳。
* **可演进协议**：带 `protocol_version`；新增字段向后兼容。
* **低耦合**：壳只做系统集成（UI、剪贴板、托盘、热键、系统秘钥存取）。

---

## 4.2 Core v1 范围与里程碑（实现可交付定义）

本节用于把“v1”从愿景变成**可实现、可验收**的交付定义。  
只要 v1 达到本节的验收条件，Core 就已经具备“可写代码并能稳定迭代”的基础。

> 注意：v1 支持 **文本 / 图片 / 文件** 三类内容，但仍遵循 **Lazy Fetch**：默认仅同步元数据，正文在粘贴/点击时按需拉取。

---

### 4.2.1 v1 范围（必须做）

#### A. 网络范围
- **仅 LAN（局域网）**：mDNS 发现 + QUIC（或 TCP fallback）建立连接。
- 不包含：云端账号 / 跨 WAN 打洞 / Relay（这些属于 v2+）。

#### B. 会话与安全
- Session 状态机需完整落地（Connecting → TransportReady → AccountVerified → Online → Backoff/Offline）。
- 账号证明与权限判定必须存在（具体实现细节在后续章节定义，但这里要求“行为上可用”）：
  - 未完成账号证明：不得交换剪贴板数据
  - 未通过 Policy：不得发送/响应内容拉取

#### C. 三类内容（Text / Image / File）
- **Text**：元数据可同步；正文可按需拉取；可缓存；可再次被分享。
- **Image**：元数据可同步；正文按需拉取；以 bytes 流方式传输；缓存为 CAS。
- **File（文件/文件列表）**：
  - v1 的 File 属于“剪贴板语义的文件”（Lazy Fetch 触发拉取），不是“主动点对点传文件任务”。
  - 文件传输必须是**流式**（分块），不能要求一次性把整个文件装入内存。

---

### 4.2.2 v1 非目标（明确不做，避免实现爆炸）

#### A. 可靠性增强（v2 再做）
- 不做断点续传（失败后重传，由上层提示/自动重试策略决定）
- 不做多路径聚合（多网卡同时传输）
- 不做跨网络段漫游的稳定会话保持（地址变化仅作为重连目标更新）

#### B. 产品化功能（v2 再做）
- 不做“定向传输文件任务”（队列、进度、暂停/恢复、后台传输策略等）
- 不做云端历史同步

---

### 4.2.3 默认限制（可调）

本节定义 **v1 的“软限制（soft limit）”**：用于默认行为（是否同步/是否自动预取/是否提示）。  
同时 Core 还需要有 **硬上限（hard cap）** 做 DoS 防护：超过硬上限直接拒绝（无论是否强制）。

> 软限制由外壳（Shell）提供 UI 让用户配置，并在 `cb_init(config_json)` 时传入 Core（见 4.8.8）。

#### 4.2.3.1 默认软限制

软限制适用于尝试拉取时超出限制外壳会弹窗确认

| 类型 |  默认软限制 | 默认传输策略 | 超过软限制时（外壳行为） |
|---|-------:|---|---|
| text |   1 MB | **元数据到达后自动预取**（等价于对该 item 自动触发一次 `ensure_content_cached`） | 弹窗提示“超出同步限制，是否仍同步？”：否→不同步；是→以 **force** 模式继续（但不再自动预取） |
| image |  30 MB | 仅广播元数据；**粘贴/用户显式拉取时** 才传输正文 | 同上 |
| file_list（按总大小） | 300 MB | 仅广播元数据；**粘贴/用户显式拉取时** 才传输文件内容 | 同上 |

说明：
- “自动预取”只针对 **text 且 size ≤ text_auto_prefetch_bytes**；text_auto_prefetch_bytes默认是256KB；图片/文件默认不做预取（避免无意消耗带宽/磁盘）。
- 软限制是“默认策略阈值”，不是绝对禁止；用户可通过 force 同步（仍受硬上限约束）。

#### 4.2.3.2 默认硬上限（Core 防护）

硬限制适用于复制时超出了限制就不广播元数据

建议 v1 默认硬上限：
- hard_text_bytes：16 MB
- hard_image_bytes：256 MB
- hard_file_total_bytes：2 GB

超过硬上限：必须返回 `CONTENT_TOO_LARGE`（`ErrorCode` 的规范码，不得另造名字），不得继续传输/落盘。


---

### 4.2.4 v1 交付里程碑（M0~M3）与验收标准

#### M0：纯本地闭环（不联网）
**目标**：Core 已具备“数据权威 + 存储 + 历史查询”的最小可用能力。
- [验收] Shell 提供 `ClipboardSnapshot`（text/img/file）给 Core 后：
  - Core 能生成 `ItemMeta` 并落库
  - Core 能维护本地历史顺序（sort_ts）
  - Core 能进行去重（同 sha256 不重复写 CAS）
  - Core 能执行最小清理策略（历史上限 / CAS 容量上限）

#### M1：网络闭环（发现 + 会话上线，但不要求传正文）
**目标**：两台设备在同 LAN 能互相看到并稳定进入 Online。
- [验收] mDNS 能发现对端，Core 发出设备上线/离线事件
- [验收] Session 能跑通至 Online，并具备 Backoff 重连
- [验收] PolicyEngine 至少能做“默认拒绝/默认允许”两种策略（细则后续章节定义）

#### M2：元数据同步闭环（只同步 ItemMeta）
**目标**：复制发生在 A，B 端可见历史条目（不拉正文）。
- [验收] A 本机 copy → Core 广播 `ITEM_META` → B 入库并通过回调通知 Shell
- [验收] B 的历史列表中能看到条目：类型、来源设备、时间戳、预览（Text preview / Image thumb placeholder / File list placeholder）

#### M3：Lazy Fetch 正文闭环（Text + Image + File）
**目标**：B 端选择/粘贴条目时，能按需从 A 拉取正文并落地到本地可用形式。
- [验收] Text：
  - B 发起拉取 → A 返回 bytes → B 写入 CAS/DB → Shell 可写入系统剪贴板
- [验收] Image：
  - B 发起拉取 → A 流式返回 bytes → B 写入 CAS → Shell 可写入系统剪贴板（以平台可接受的格式）
- [验收] File：
  - B 发起拉取 → A 流式返回文件内容（分块）→ B 落盘到受控目录（或 CAS 映射目录）
  - Shell 获得可粘贴的本地引用（路径/句柄/URI）
- [验收] 取消与失败：
  - 传输可取消；失败会产生统一错误事件；Session 不因此崩溃

---

### 4.2.5 v1 与 v2“定向传输文件”的边界（避免概念冲突）

- v1 File：属于剪贴板同步的一部分，触发方式是 **Lazy Fetch**（粘贴/点击时拉取），目标是“能粘贴”。
- v2 定向传输文件：属于独立的传输任务（可选目标设备、队列、后台、断点续传、传输策略），目标是“像 AirDrop/SendTo 一样可靠传文件”。

因此：v1 不要求 UI 具备传输队列；只要求 Shell 能在需要时向 Core 请求并接收“文件内容落地结果”。



## 4.3 Core 模块与文件结构

本节固定 **Core（Rust）与 C ABI 层的文件结构与模块边界**，目的有三个：
- 任何人打开仓库就知道“该把代码写到哪”，且**只有一个正确答案**；
- 用**依赖方向**替代“靠自觉不复制”：能力放在叶子层，人人可用，从结构上消灭“重造轮子”的动机；
- 给 4.4（执行模型）、4.5（API）、4.9（存储）、4.11（能力归属）提供落点。

> `【现状】` 的 crate 布局与仓库一致，可直接对照代码；`【目标态】` 的结构尚未实现（见 `STATUS.md`）。

### 4.3.1 crate 布局与 `cb_core/src` 目标结构

**crate 布局 `【现状】`**（与仓库一致，勿再分叉）：

```

repo-root/
├── cb_core/                          # 跨平台内核（唯一真源）crate-type = ["rlib"]
├── crates/
│   └── cb_core_ffi/                  # ★共享 C ABI 实现（rlib；不产 cdylib、不单独发布、不新增边界）
│       └── src/{lib,envelope,handle,marshal,errors,exports}.rs
├── platforms/
│   ├── windows/core-ffi/             # package core-ffi-windows，cdylib；pub use cb_core_ffi::exports::*
│   ├── android/core-ffi/             # package core-ffi-android，cdylib；同上
│   └── macos/core-ffi/               # package core-ffi-macos，cdylib；同上
├── platforms/*/include/clipbridge_core.h   # 三份同源头文件（导出面必须完全一致）
└── platforms/{windows,android,macos}/ClipBridgeShell_*   # 三平台外壳

```

**`cb_core/src` 目标结构 `【目标态】`**：目录 = 执行体所有权 + 能力归属，依赖分层见 4.3.2。

```
cb_core/src/
├── lib.rs  prelude.rs
├── api/            # L3 唯一稳定出口（薄 facade，只做校验+投递，无业务逻辑）
│   ├── mod.rs error.rs commands.rs queries.rs events.rs sink.rs init.rs ingest.rs
│   ├── core/{inner,lifecycle,maintenance,durability,backup,config,diagnostics}.rs
│   └── ingest/{gc,phases}.rs
├── runtime/        # L3 执行体所有权与生命周期（原 runtime.rs 占位空文件已被本目录取代）
│   ├── mod.rs(CoreRuntime) lifecycle.rs shutdown.rs budget.rs health.rs
├── planes/         # L2 四个执行体宿主（各自持有唯一资源）
│   ├── net/  store/  event/  log/        # 每个目录: mod.rs cmd.rs host.rs
├── session/        # L2 会话业务
│   ├── mod.rs actor.rs run_loop.rs control.rs handshake.rs meta.rs admit.rs events.rs
│   ├── dial_policy/ supervisor/          # 拨号策略与双会话防线
│   ├── handshake/{opaque,hello,tofu}.rs  # 认证/Hello/TOFU（原 auth/ 已并入）
│   └── transfer/{mod,state,plan,recv,send,registry,effects}.rs
├── store/          # L1 SQLite（唯一持有写连接）
│   ├── mod.rs schema.rs items.rs history.rs cache.rs peers.rs reader.rs wal.rs gc.rs
│   └── schema/changes.rs   # v6 变更日志 DDL 唯一出处（见 4.11.7 A）
├── content/        # L1 CAS 能力（被调用，不是执行体；并发由信号量+键序列化控制）
│   ├── mod.rs blob.rs fsync.rs sweep.rs safety.rs
├── logs/           # L1 诊断日志库
├── proto/          # L0 线格式 + limits.rs（线上常量唯一出处）
├── transport/      # L2 QUIC/rustls 适配（只给字节流，不做安全结论）
│   └── engine.rs tls.rs tuning.rs cert/{mod,tests}.rs
├── discovery/  policy/  clipboard/     # L1/L0 能力
├── model/          # L0 DTO + hash.rs(Sha256Hex newtype)
├── util/           # L0 叶子能力：hash.rs path.rs time.rs id.rs size.rs
└── testsupport/    # TestCore / FakeTransport / in-memory store(复用同一 DDL) / 事件断言

```

`【现状】` 上表**已全部落地**：原来的单文件巨型模块（`api.rs` 3.4k / `store.rs` 4.3k / `session/actor.rs` 7.9k / `cas.rs` 1.8k / `logs.rs` 1.8k / `net.rs` 1.7k）已按此表拆成目录，`cb_core/src` 内**无 >600 行的文件**，并新增 `api/ingest/phases.rs`、`store/schema/changes.rs`、`transport/cert/`、`session/handshake/` 等拆分产物。落地过程与门禁见 §4.11；后续新增文件受 §4.11.7 E 的能力白名单与 G9 行数预算约束。

### 4.3.2 分层与依赖规则（必须遵守）`【目标态】`

**四层 DAG，只允许向下依赖**：

```
L3  api/  runtime/
L2  planes/  session/  transport/
L1  store/  content/  logs/  policy/  clipboard/  discovery/
L0  util/  model/  proto/          ← 叶子层：零内部依赖，对所有层无条件可见
```

**为什么必须有 L0 且它无依赖**：这是消灭“复制一份上游能力”的**结构性**手段。当“算哈希”这类能力位于所有层都能用的 L0 时，就没人需要因为它“够不着”而重写一遍（现状证据见 4.11.1）。

**禁止项（评审必查）**：

| # | 禁止 | 理由 |
|---|---|---|
| 1 | `L2` 横向依赖 `L2`（`session` → `planes/store` 的具体实现） | 会话只认 `StoreHandle` 命令面，不认实现 |
| 2 | `transport/`、`proto/`、`discovery/` 依赖 `policy`/`session` | 传输与发现只提供**线索与字节流**，不做安全结论；安全结论只在 `session`/`policy` 落地 |
| 3 | `store/`、`logs/` 以外的模块 `use rusqlite` | 连接所有权唯一 |
| 4 | `content/` 依赖 `session/` | CAS 是能力，不是执行体；由 session 调它 |
| 5 | `api/` 出现 `block_on` / 长时间等待 | 见 4.5.1 |
| 6 | 平台 crate 出现业务逻辑，或三平台导出面不一致 | 见 4.8.7 |

**crate 级依赖方向（必须单向）**：

```
platforms/*/core-ffi  →  crates/cb_core_ffi  →  cb_core
```

层级检查用工具而非“靠自觉”：`cargo-bylaw`（ArchUnit 思路，可约束模块/workspace crate/外部 crate 依赖、定义允许的层方向、拒绝依赖环）`[cargo-bylaw](https://github.com/danielgerlag/cargo-bylaw)`；机制细节见 4.11.4。

### 4.3.3 模块可见性与稳定性

| 层 | 可见性策略 |
|---|---|
| `cb_core::api` | **唯一稳定出口**。`pub` 面只放 DTO、命令/查询、事件枚举、错误枚举 |
| `runtime` | `pub(crate)`。外壳不得感知执行体数量/线程/队列 |
| `planes` / `session` / `store` / `content` / `logs` | `pub(crate)`，模块间只暴露 `Handle` + `Cmd` + 结果类型 |
| `util` / `model` / `proto` | `pub`（L0 能力对所有层开放） |
| `testsupport` | `pub`，但只在 `dev-dependencies` 使用 |

硬约束：`Inner` 之类聚合结构**不得 `pub` 字段**（现状 `api.rs` 的 `Inner` 字段全 `pub`，FFI 直接访问 `handle.core.inner.store`，任何改名都是跨 crate 破坏性变更）。跨 crate 只能看到 `api` 的公开项。

### 4.3.4 文件规模预算与“放哪儿”决策表

**规模预算**：单文件 ≤ **600 行**、单目录 ≤ **8 个条目**（超了建子目录）、一个文件一个“主语”、`mod.rs` 只做导出。

> 行数是**烟雾报警器，不是验收标准**：社区共识是“god file 的定义是职责混叠与变更路径缠绕，不是行数；一个内聚的 300 行模块比五个必须一起打开的 60 行文件更健康” `[separate-responsibilities](https://github.com/mcclowes/skills/blob/94ca07aef1bcf2586091d8f588dd082b907d16dd/skills/separate-responsibilities/SKILL.md)`。真正的验收是：**改一个功能只动一个目录**。有项目把 5 个 7k/8k 行的 god object 拆成 56 个聚焦模块、分 10 阶段完成 `[NO-GOD-OBJECTS](https://github.com/chadbyte/clay/blob/59c03244ebc00124dce64bbc1cf4760674191384/docs/guides/NO-GOD-OBJECTS.md)`——规模感与我们相当。

**“放哪儿”决策表**

| 要做的事 | 落点 |
|---|---|
| 新增一条 FFI 命令 | `api/commands.rs` 定 DTO → `api/mod.rs` 投递 → `planes/*/cmd.rs` |
| 新增一个事件 | `api/events.rs` 加枚举变体（禁止在别处拼 JSON） |
| 新增一个上限/超时 | 线上值 → `proto/limits.rs`；本地并发/超时 → `runtime/budget.rs` |
| 新增周期任务 | `runtime/lifecycle.rs` 注册 ticker，实际工作下派 store/content |
| 新增协议消息 | `proto/ctrl.rs` + `PROTOCOL_VERSION` 递增（无兼容包袱，见 4.7.4） |
| 新增持久化字段 | `store/schema.rs`（DDL + migration + 版本 +1） |
| 新增纯计算能力 | `util/`（L0）；若涉及领域类型 → `model/` |
| 新增平台差异 | 只能在 FFI 层用显式开关；**不得**分裂导出面 |

### 4.3.5 命名与组织约定

- 一目录一职责：`session/` 里不得出现 SQL/路径/平台 API；`store/` 里不得出现协议类型。
- **同名不同义必须改名**：连接级退避 → `dial_policy::ConnBackoff`；流级自适应 → `transfer::plan::StreamAdapt`（现状两者共用 “backoff” 一词，会导致审查时误判）。
- 跨边界对象（网络/FFI）必须 `serde` 可序列化且字段向后可忽略。
- 常量集中在 `limits.rs`/`budget.rs`，禁止在业务代码里写字面量上限。
- 错误码、事件类型、能力函数三者各自只有一个出处（见 4.11.2）。

---

## 4.4 运行时与执行模型 `【目标态】`

> **本章是 v3 改动最大的一章**：原 4.4 描述的 `CoreSupervisor / CommandQueue(1024) / EventQueue(4096) / 2s / 6 步 shutdown` 抽象**从未实现**，实际运行时是 `net.rs` 自建的 multi-thread runtime + 三方共享 `Arc<Mutex<Store>>` + `mpsc(32)` 满了丢消息。本章改为可直接落地的目标模型。

### 4.4.1 设计公理与不变量

**四条公理**（所有决策从它们推出，冲突时回到这里）：

1. **每个有状态、需要线性化的资源，只有一个拥有者**（连接、队列、日志库）；
2. **异步执行体上不允许阻塞**；**阻塞执行体上不允许 async**；
3. **对外只有三类入口语义**（命令立即返回 / 查询有界同步 / 纯本地常数）；
4. **回调只有一个线程，且不在任何锁内**。

> 与上一版的关键修正：不再要求“每个 OS 资源都有唯一拥有线程”。**无状态文件 I/O 无线程亲和性要求**，只要求按 key 序列化——否则会把并发压死。

**不变量清单**（评审/测试逐条对照）：

| # | 不变量 |
|---|---|
| I1 | `core.db` 写连接、`logs.db` 连接、事件队列各有唯一拥有者；文件 I/O 只需键序列化 |
| I2 | net runtime 内零阻塞：无 SQLite、无文件 I/O、无 `blocking_send`、无 `block_on` |
| I3 | FFI 三类入口语义固定，命令路径**绝不阻塞调用线程** |
| I4 | 回调只在 `cb-event-pump`，且不在任何锁/队列临界区内；回调内禁止调 `cb_*` |
| I5 | 所有 `tokio::spawn` 归属某个 `TaskTracker`，owner 退出即取消 |
| I6 | 所有传输结束只有一个出口 `finish_transfer` |
| I7 | shutdown 六阶段、每阶段有 deadline、幂等、结束后回调永久静默 |
| I8 | 事件带 `(instance_id, seq)`；关键通道不可丢，进度通道可合并 |
| I9 | 所有并发上限有唯一常量出处（`budget.rs` / `limits.rs`） |
| I10 | 无 `Arc<Mutex<Store>>`；热路径无 `Store::open` |

> **I5 状态：本批已实现（2026-11 终验）**。`cb_core/src` 的裸 `tokio::spawn(` **14 → 0**，全部经 `CoreTasks`（`Arc<TaskTracker>` 薄封装）派生：`Inner.tasks`（Core 级）→ `NetManager.tasks`（控制面/数据端点）→ `SessionActor.tasks`（per-session）。会话退出时 `run_actor` 返回后 `close()` + 有界（3s）`wait()`；关闭编排的阶段 4（DrainNet）显式 `close_and_wait_bounded(...)`，**不再依赖 net runtime teardown 的副作用**。门禁 `arch.rs::i5_no_raw_tokio_spawn_in_src` 是**硬断言、无豁免**；测试 harness 的 5 处（非 detached、有主任务）由 `i5b_probe_harness_spawn_is_pinned` 逐文件锁死不得增长。完整偏差销账见 §4.11.6 D1。

### 4.4.2 执行体清单与所有权

| 执行体 | 数量 | 拥有 | 允许阻塞 | 备注 |
|---|---:|---|---|---|
| `cb-net`（tokio MT runtime） | `min(avail, 8)`，≥2 | QUIC endpoints、mDNS、全部 `SessionActor`、maintenance ticker、durability 队列消费、ingest 管道 | ❌ | worker 数有实测依据（4→8 +19%） |
| `cb-store` | 1 | `core.db` **唯一写连接** | ✅ | 所有持久写经命令队列 |
| `cb-event-pump` | 1 | 事件队列 → C 回调 | ❌ | 唯一回调线程 |
| `cb-log-writer` | 1 | `logs.db` | ✅ | 现有实现保留 |
| 只读池 | `min(4, max(2, avail/2))` 连接 | 展示查询 + 纯验证读 | ✅ | `query_only=ON` |
| tokio blocking 池 | 运行时托管 | fsync、WAL checkpoint（**真阻塞 I/O**） | ✅ | 带信号量 |
| CPU 槽位 | `Semaphore(min(4, avail))` | SHA-256、Argon2id（**重 CPU**） | ✅ | 走 blocking 池 + 信号量，见 4.4.6 |

**关于 `block_on`（t44 / M1）**：`planes/net/host.rs` 的 `cb-net-manager` 线程与 `runtime/mod.rs` 的 `block_on_worker` / `block_on_runtime` 是**驱动入口（driver）**——它们在自己的专用线程上驱动整个 async 主循环，不是在 async worker 内阻塞；§4.4.1 I2 禁的是后者。`cb_core/tests/arch.rs::m1_block_on_only_at_driver_entries` 把这两处列白名单，其余位置出现 `block_on` 即红。

**相对现状的关键变化**

| 现状 | 目标 | 原因 |
|---|---|---|
| `Arc<Mutex<Store>>` 被 api/net/actor 三方共享 | 只有 `cb-store` 持连接 | 消除“持锁回调/重入死锁”整类问题 |
| TOFU 在 `spawn_blocking` 里 `Store::open` 两次 | `StoreCmd::TofuPin` 走写连接 | 消除握手期额外连接与竞态 |
| 双 runtime（net MT + durability CT）+ 隐式 blocking | 1 个 net runtime + 3 个命名线程 | 所有权可数、可 shutdown |
| 每会话 4 个 `Arc<Mutex<..>>` | 1 个 `SessionShared`（`AtomicU8` + `OnceLock`） | 无锁读、单一 owner |
| OPAQUE 无并发上限（64 握手 ≈ 1.2 GiB） | CPU 槽位 4（4×19MiB=76MiB） | KSF 内存是真实 DoS 面 |

### 4.4.3 平面协议（消息即接口）

跨执行体**不共享锁**，只传消息。每个执行体一个 `enum Cmd` + `enum Event`，回复用 `oneshot`。

```rust
// 示例：store 执行体（写路径）
enum StoreCmd {
    Ingest        { plan: IngestPlan, reply: oneshot<IngestOutcome> },
    InsertRemote  { meta, origin, reply },
    TofuPin       { account_uid, device_id, fingerprint, reply: oneshot<TofuOutcome> },
    AdmitServe    { item_id, requester, reply: oneshot<AdmitOutcome> },   // 出站准入
    AdmitRecv     { item_id, sha, total, reply },
    MarkPresentBatch { rows: Vec<(Sha256Hex, bool /*durable*/)>, reply },
    PeerRule      { .. }, DeleteItem { .. }, HistoryPage { .. },
    // 维护（由 ticker 下派）
    Retain        { account_uid, keep_rows, reply },
    Checkpoint    { mode: Passive | Restart | Truncate, db: Core | Logs, reply },
    Health        { reply },
}
```

**投递语义（必须区分，这是“不死锁”的关键）**

| 调用位置 | 允许的投递方式 |
|---|---|
| `select!` 循环内（会话 actor） | **只能 `try_send`**；满 → 该操作以 `STORE_BUSY`（retryable）失败，**绝不阻塞循环** |
| `select!` 循环内等回复 | **不许** `reply.await`；把 `oneshot` 转成 actor 的一个 `select` 分支（见下） |
| API 层的一次性命令 | 允许 `send().await`（无循环依赖，消费者保证前进） |

```rust
// 正确形状：store 回复是 actor 的一个分支，而不是分支内的 await
loop {
    tokio::select! {
        Some(msg)   = reader.next()                => self.on_frame(msg).await?,
        Some(cmd)   = self.cmd_rx.recv()           => self.on_cmd(cmd)?,
        Some(reply) = self.store_reply_rx.recv()   => self.on_store_reply(reply)?,
        _           = ticker.tick()                => self.on_tick().await?,
    }
}
```

> 依据：`.send().await` 出现在事件/接收循环内，一旦接收方慢就**拖死整个循环**；同一团队因此踩过 4~6 次生产死锁（含“接收方从未消费，第 64 条后永久阻塞，导致 100% 请求失败数小时”）`[freenet channel-safety](https://raw.githubusercontent.com/freenet/freenet-core/deba3bc3dc7102ebf010677727534b678ec5ded4/.claude/rules/channel-safety.md)`。

### 4.4.4 阻塞边界与取消安全

**阻塞归属表**

| 工作 | 允许执行的地方 |
|---|---|
| SQLite 任何语句 | `cb-store` 或只读池连接 |
| 文件读/写/rename/fsync | blocking 池（带信号量） |
| 整文件 SHA-256、Argon2id | blocking 池 + **CPU 槽位** |
| DNS/mDNS/QUIC | net runtime |
| 回调 | 仅 `cb-event-pump` |

**取消安全三条规则（`select!` 会立即丢弃输掉的分支）**

1. **进度必须存在 future 之外**：协议读取的已收字节落临时文件（`TempFileGuard`），任何分支被 drop 都不丢数据；
2. **禁止在 `select!` 分支里做“读到一半”的裸 `read_exact`/`write_all`**；统一用自带缓冲的类型（`Framed`）或可续的读循环；
3. **`finish_transfer(id, outcome)` 是唯一的结束出口**——它同时承担“取消时的补偿”（发事件、释放 permit、删 tmp、修 `content_cache`）。

> 依据：`read_exact` 不是取消安全的——“如果输了竞态，可能已有字节被读走”，从而破坏协议状态 `[Cancellation-Safe IO](https://raw.githubusercontent.com/AgriciDaniel/rustacean/refs/heads/main/wiki/patterns/Cancellation-Safe%20IO.md)`；社区为此专门做 `DeferGuard`，因为“暂存中的 DB 写被半途丢弃会留下脏状态” `[tokio-cancel-guard](https://crates.io/crates/tokio-cancel-guard/0.1.0)`。

### 4.4.5 背压三层（现状是“静默丢”，必须改）

| 层 | 策略 | 现状 |
|---|---|---|
| 命令入口（FFI → 执行体） | 队列满 → 同步返回 `CORE_BUSY`/`STORE_BUSY`（retryable），**绝不静默丢** | 无队列上限概念 |
| 会话命令 | 拆两条 lane：`ctrl`（Shutdown/Cancel/Response，容量 8，`send().await` 永不丢）、`meta`（容量 32，`try_send`；满 → `BACKPRESSURE` 事件 + 重试建议） | 单条 `mpsc(32)`，满了 `drop` + 日志 |
| 事件（Core → 外壳） | 关键通道不可丢（满则短暂等待，仍满计 `dropped_critical` 并发 `CORE_ERROR`）；进度通道按 `transfer_id` **合并** | 外壳侧无界队列；Core 侧无分级 |

**为什么必须分级**：丢一条 `ITEM_META_ADDED` 是不可恢复的正确性损失（该条目永远到不了对端）；丢一条 `TRANSFER_PROGRESS` 只是 UI 少刷一帧。业界有项目专门把“静默有界驱逐”改成“关键事件 fail-closed 背压” `[issue #668](https://github.com/Unjuno/agent-interface/issues/668)`。

### 4.4.6 并发预算（唯一出处：`runtime/budget.rs` / `proto/limits.rs`）

| 资源 | 值 | 依据 |
|---|---:|---|
| net runtime workers | `min(avail,8)`，≥2 | 现有实测 |
| 入站控制 / 数据会话 | 64 / 64 | 现有 |
| **CPU 槽位（hash / Argon2id）** | `min(4, avail)` | 4×19MiB KSF = 76MiB |
| 每会话 sender / receiver | 8 / 8 | 现有 |
| 每传输数据流 / 每会话数据流 | 6 / 24 | ADR-002 |
| 单 receiver 在途 / pending | 12MiB / 4MiB | 现有 |
| store 写队列 | 256 | 新增 |
| 只读池 | `min(4,max(2,avail/2))` | 从 2 提升 |
| 事件队列 | 4096 | 新增 |
| 日志 sink | 4096 / 批 256 | 现有 |

> 取舍记录：业界建议“重 CPU → rayon + channel，不要把阻塞池喂满” `[async-rust pitfalls](https://raw.githubusercontent.com/AgriciDaniel/rustacean/refs/heads/main/research/04-async-rust.md)`。我们**先不引入第二个线程池**：tokio 的 blocking 池与 worker 池本就隔离，真正的风险是并发数与内存，用信号量即可封住。**升级触发条件**：哈希吞吐成为瓶颈或阻塞池排队时间可见 → 再换专用 CPU 池（记录于 4.11.3）。

### 4.4.7 故障隔离

| 故障 | 处理 |
|---|---|
| 会话内 panic | tokio 天然隔离；`SessionSlot` 显式迁移到 `Closed`，由 supervisor 决定 backoff |
| `cb-store` / `cb-log-writer` 单条命令 panic | 每条命令包 `catch_unwind` → 回复 `INTERNAL_ERROR` + 执行体 `health = Unhealthy` + `CORE_ERROR{scope: Plane}`，**线程存活** |
| net runtime 整体不可用 | Core 进入 `Degraded`（网络关闭，其余执行体继续），外壳可提示“重启网络”而非重启进程 |
| 连续失败（重连风暴） | 熔断：`ConnBackoff` 连续 N 次失败 → `Offline` + `PEER_REQUIRES_ATTENTION`，停止自动重连 |

> `catch_unwind` 的定位：现代 Rust 中 panic 穿过 `extern "C"` 是 **abort**（不是 UB），所以 `catch_unwind` 的目的不是防 UB，而是**别让用户进程直接死掉** `[catch_unwind](https://doc.rust-lang.org/stable/std/panic/fn.catch_unwind.html)`、`[Nomicon: FFI and panics](https://android.googlesource.com/toolchain/rustc/+/ff3f07ae99a30006dd85b9d73084edd9355c9db6%5E%21/src/doc/nomicon)`。熔断语义参照 OTP supervisor 的 meltdown 阈值 `[ractor-supervisor](https://crates.io/crates/ractor-supervisor/0.1.3)`。

### 4.4.8 Core 生命周期与启动

```
New ──init()──► Running ⇄ Degraded
                  │
                  └──shutdown(deadline)──► ShuttingDown ──► Stopped
New ──init() 失败（路径/DB）──► Failed
```

- **5 态**（不设 `Prepared` 中间态：外壳已用“先出窗口 + 后台线程调用 init”解决，再加一层是重复解决同一问题）。
- **`init()` 内部并发**：`{store open·migrate}` ∥ `{cas init·reconcile·orphan sweep}` ∥ `{bind socket·mDNS}` 三组并发 join，之后启动 maintenance ticker 与事件泵，最后首次 GC。
- **启动进度可见**：每步发 `CORE_PHASE { phase: Initializing, step }`，外壳可显示进度而不是白屏。
- **`Degraded` 是一等状态**：网络失败只降级不崩；`get_status().health` 暴露各执行体状态与队列深度。
- **失败语义**：路径/DB 失败 → `Failed`（返回错误 envelope）；网络/CAS 失败 → `Degraded` 并继续。

### 4.4.9 Shutdown 六阶段（每阶段有 deadline，幂等）

| # | 阶段 | 动作 | deadline |
|---|---|---|---:|
| 1 | **Seal** | `phase = ShuttingDown`；除 `cb_shutdown`/`cb_free_string` 外所有入口返回 `CORE_SHUTTING_DOWN`；发 `CORE_PHASE{ShuttingDown}` | 立即 |
| 2 | **Quiet** | **静默窗口 50–100ms**：让已提交的命令落地，避免“seal 瞬间提交的 ingest 半执行” | 100ms |
| 3 | **Quiesce** | mDNS 反注册；停 accept loop；全量 `CancelTransfer`（尽力发 `ContentCancel`）；停 maintenance ticker | 1s |
| 4 | **Drain net** | 各会话发 `Close` + `conn.close`；`TaskTracker::close + wait`；`rt.shutdown_timeout` | 3s |
| 5 | **Drain store/content** | store 队列排空 → `Checkpoint{Truncate}`（core+logs）；fsync 队列排空（未完成者保持 `durable=0`，下次启动 sweep 兜底） | 5s |
| 6 | **Stop pump & join** | 事件泵发 `CORE_PHASE{Stopped}` 后**永久静默**；join 全部线程；释放句柄槽位 | 2s |

规则：超时即放弃并记录“哪个执行体未按时退出”（`get_status` 可见），**绝不死等**；第二次 `cb_shutdown` 立即返回成功；阶段 6 之后**保证不再有任何回调**。

> 依据：分阶段 draining —— 先翻 readiness 拒新活、**等路由延迟过去**、再关监听、最后收尾落盘；且 drain window 与平台 termination deadline 要分别 sizing `[graceful-shutdown](https://raw.githubusercontent.com/Amey-Thakur/AI-SKILLS/main/skills/backend/graceful-shutdown/SKILL.md)`、`[AISIX](https://docs.api7.ai/ai-gateway/dev/deployment/graceful-shutdown)`。`rt.shutdown_timeout(d)` 会同时给 worker 与 blocking 池设上限 `[tokio Runtime::shutdown_timeout](https://docs.rs/tokio/latest/tokio/runtime/struct.Runtime.html#method.shutdown_timeout)`。

### 4.4.10 会话 / 传输 / 资源生命周期

**会话**（`session/supervisor.rs` + `session/actor.rs`）
- 唯一拨号决策点：`DialPolicy`（合并现状 `pending_dials`/`backoff_map`/`known_peers` 三处散落状态），避免双拨、双会话；
- `SessionSlot { generation, handle, tracker }`：迟到通知与旧句柄操作按 generation 丢弃；
- 预认证预算：`PreAuth` → `Authenticating` 共享同一个 deadline，**PAKE 排队时间计入预算**；
- 关闭原因枚举化：`Normal / PeerClosed / HandshakeTimeout / AuthFailed / PinMismatch / HeartbeatTimeout / ProtocolError / LocalShutdown / PlaneError` → 决定 `Backoff` 还是 `Offline`，并直接映射 `PEER_OFFLINE.reason`；
- 退避：`min(base·2^n, cap) × (1 ± 20% jitter)`，成功一次归零；超熔断阈值转 `Offline`。

**传输**（`session/transfer/*`）：`Planned → Negotiating → Streaming → Finalizing → Committed`（或 `Failed / Cancelled`），**`finish_transfer` 唯一收口**。每个传输持有 4 件随 Drop 回收的东西：`TempFileGuard`、`PermitSet`、`Deadline`、`EventId`。

**资源**：tmp 文件（启动按年龄清理）、blob（GC/孤儿清扫 + 启动对账）、会话（supervisor + `TerminatedGuard`）、传输（`finish_transfer` + 空闲 sweep）、句柄（世代槽位）。

**崩溃恢复不变量**（测试必须断言）：
1. `content_cache.present=1 ⇒ blob 存在`（启动对账修复反向违反）；
2. `durable=0` 的行一定能在下次启动被 sweep 到；
3. `history ∖ items` 为空；
4. `tmp/` 无超龄文件；
5. 任意一次 shutdown 后 `core.db` 可被下一次 `init()` 无迁移地打开。

---

## 4.5 Core 公共 API

本节定义 **Core 对外的“唯一可调用入口”**（Rust API + C ABI FFI 的等价映射）。
目标是：Shell 只要按这章写，就能把 v1 跑通（M1~M3）。

> **口径**：本章混合 `【目标态】` 与 `【现状】`，以各小节标题后的标记为准（规则见 4.0）。

> 约束回顾（必须一致）：
> - Core 事件驱动：通过回调把“设备上线/离线、元数据到达、传输完成/失败”等推给壳
> - Lazy Fetch：默认只同步 ItemMeta，正文/文件在粘贴或点击时拉取
> - Wire=B：网络传输为 “头 JSON（CBFrame）+ raw bytes”，不走 base64 JSON 分块（见 3.3.12.5）

---

### 4.5.1 API 形态（三类入口，语义固定）

Core 对外只有三类入口，**语义边界必须严格遵守**（这是 4.4 执行模型在 API 上的投影）：

| 类 | 语义 | 归属 | 例子 |
|---|---|---|---|
| **命令 Command** | 校验参数 → 投递 → **立即返回** `{request_id}` 或错误码；业务结果**一律走事件** | 异步 | `cb_ingest_local_copy`、`cb_ensure_content_cached`、`cb_cancel_transfer`、`cb_set_peer_policy`、`cb_delete_item_*` |
| **查询 Query** | 允许阻塞**调用方线程**，但必须有上限（`QUERY_DEADLINE`，默认 2s，超时返回 `QUERY_TIMEOUT`） | 有界同步 | `cb_list_history`、`cb_get_item_meta`、`cb_list_peers`、`cb_get_status`、`cb_query_*_stats` |
| **纯本地 Local** | 常数时间，不触达任何执行体 | 同步 | `cb_get_ffi_version`、`cb_free_string` |

两条硬约束：

1. **命令入口禁止阻塞**。尤其 `cb_ingest_local_copy`：`sha256` 计算与落库/落盘都在 Core 的 ingest 管道里做，**不得在调用线程（外壳 UI 线程）上算哈希**。外壳只拿 `request_id`，结果等 `ITEM_META_ADDED` / `INGEST_REJECTED`。
2. **查询禁止在持锁或持队列临界区时等待**；查询只读只读连接池或内存快照，因此“有界同步”不会造成内核内部的优先级反转。

> 依据：阻塞调用必须离开异步执行体 `[tokio spawn_blocking](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html)`；“事件循环内 `.send().await` 拖死整个循环”是被反复踩中的生产事故模式 `[freenet channel-safety](https://raw.githubusercontent.com/freenet/freenet-core/deba3bc3dc7102ebf010677727534b678ec5ded4/.claude/rules/channel-safety.md)`。

### 4.5.2 线程与回调契约（必须遵守）

- **回调只有一个线程**：所有事件由 `cb-event-pump` 线程调用 `on_event`，且**不在任何锁/队列临界区内**（见 4.4.2/4.4.4）。
- **回调内禁止同步调用任何 `cb_*` 命令入口**：会造成事件泵线程重入并可能自锁。需要回流时先入壳侧队列再异步处理。
- 回调必须“快”：禁止在回调内做阻塞 I/O / 长计算；需要重活就转发到壳自己的队列。
- **`cb_shutdown` 返回后，Core 永久停止回调**（幂等 + 无悬挂调用）；外壳此时可安全释放 `user_data`。
- 外壳必须线程安全：不得假设回调线程 == UI 线程，必须自行 marshal（WinUI Dispatcher / SwiftUI MainActor / Android Handler）。

---

### 4.5.3 数据编码契约（v1 统一 JSON）

跨边界（FFI/回调）负载统一为 UTF-8 JSON 字符串，避免结构体对齐、版本兼容问题。

约定：
- 所有 ID：UUID 字符串（`"xxxxxxxx-xxxx-...."`）
- 时间戳：`ts_ms`（Unix epoch 毫秒，i64）
- 未识别字段：必须忽略（向后兼容）
- 必填字段缺失：视为参数错误（返回 `GEN_INVALID_MESSAGE` 或等价错误）

---

### 4.5.4 Rust 侧 API（权威接口，FFI 只是镜像）`【目标态】`

按 4.5.1 三类入口组织。**Rust 侧接口是权威定义，C ABI 只是它的 JSON 投影**（见 4.8）。

**A. 生命周期**

```rust
Core::init(cfg: CoreConfig, sink: Arc<dyn CoreEventSink>) -> Result<Core>  // 内部并发初始化，见 4.4.8
core.phase() -> CorePhase          // Running | Degraded | ShuttingDown | Stopped
core.health() -> CoreHealth        // 各执行体健康 + 队列深度 + 丢弃计数
core.shutdown(deadline: Duration)  // 六阶段，见 4.4.9；幂等
```

**B. 命令（立即返回 `request_id` / `accepted`）**

- `ingest_local_copy(snapshot) -> request_id`
- `ensure_content_cached(item_id, file_id) -> transfer_id`（`transfer_id` 在边界生成，**不再等待 NetManager 回包**）
- `cancel_transfer(transfer_id)`、`delete_item_local/global(item_id)`
- `set_peer_policy(peer_id, share_to, accept_from)`、`clear_peer_fingerprint(peer_id)`、`clear_local_cert()`
- `clear_cache()`、`run_gc(reason)`

**C. 查询（有界同步 + 增量）**

```rust
list_history(query) -> HistoryPage          // 见下：必须支持 after_seq
get_item_meta(item_id) -> Option<ItemMeta>
list_peers(after_seq: Option<u64>) -> PeerPage
get_status() -> CoreStatus                   // 含 instance_id / event_seq / 健康快照
query_cache_stats / query_net_stats / query_activity_stats
```

**增量查询契约（必须实现，见 4.5.6）**：每个可列举对象都提供 `after_seq` 语义——外壳只需拉取“上次 `seq` 之后的变化”，**禁止每收到一个事件就全量 Refresh**。

```rust
pub struct HistoryPage { pub items: Vec<ItemMeta>, pub deleted: Vec<String>, pub next_seq: u64, pub has_more: bool }
pub struct PeerPage    { pub peers: Vec<PeerStatus>,      pub next_seq: u64 }
```

> 依据：不持久化 cursor 的消费者会“从最新边缘重启并静默丢掉停机期间的全部事件”；有界重放 + 水位才能把重启变成无空洞续传 `[CursorStore](https://pub.dev/documentation/bluesky/2.15.6/firehose/CursorStore-class.html)`、`[holon #2648](https://github.com/holon-run/holon/issues/2648)`。

---

### 4.5.5 C ABI（FFI）映射原则（路线 A：C ABI）

C ABI 只做“薄镜像”：
- Rust API 的能力点在 C 层必须有等价入口
- 参数/返回尽量是：`const char* json_in` / `char* json_out`
- 需要异步结果的命令：返回 `transfer_id` 或 `request_id`，并通过事件回调通知完成

#### A) 最小必备函数清单（v1）

- `cb_init(config_json, callbacks, user_data) -> cb_handle`
- `cb_shutdown(handle)`

- `cb_ingest_local_copy(handle, snapshot_json, out_item_id_json?)`
- `cb_list_history(handle, query_json) -> result_json`
- `cb_get_item_meta(handle, item_id_json) -> meta_json`

- `cb_ensure_content_cached(handle, req_json) -> transfer_id_json`
- `cb_cancel_transfer(handle, transfer_id_json)`

- `cb_list_peers(handle) -> peers_json`
- `cb_get_status(handle) -> status_json`

- `cb_set_global_policy(handle, policy_json)`（v1 必须：用于“停止/继续分享”、allowlist 等策略下发）

- `cb_delete_local(handle, delete_req_json) -> ok_json`（v1 必须：本机隐藏/删除元数据）
- `cb_cache_control(handle, cache_req_json) -> ok_json`（v1 必须：清空/修剪缓存）
- `cb_query_cache_stats(handle, stats_query_json) -> stats_json`（v1 必须：主页 Cache 图表）
- `cb_query_net_stats(handle, stats_query_json) -> stats_json`（v1 必须：主页 Network 图表）

- `cb_free(ptr)`（释放 Core 分配的字符串）

> 说明：哪些函数同步/异步，以“不阻塞 UI”为准；
> - `list_history/get_item_meta/list_peers/get_status/query_*` 可同步返回（Shell 建议后台线程调用）
> - `ensure_content_cached` 必须异步（传输 + 落盘 + 进度）
> - `cache_control/delete_local/set_global_policy` 可同步返回，但可能触发后台任务（例如 GC），Shell 应按“触发后轮询 stats 刷新”实现 UI。


---

### 4.5.6 事件（Event）规范（壳必须实现）`【目标态】`

**统一封装（信封）**，替代原先“字段平铺 + 大小写混用”的写法：

```json
{ "instance_id": "uuid", "seq": 1234, "ts_ms": 1730000000000, "type": "ITEM_META_ADDED", "payload": { } }
```

| 字段 | 规则 |
|---|---|
| `instance_id` | 每个 Core 实例唯一：由 Core 在初始化时生成（事件 sink 持有），`cb_init` / `cb_get_status` 只**转发同一个值**，事件信封与之**同源**。**变化即代表 Core 重建（账号切换/重启），外壳必须清空全部 store 并全量对齐** |
| `seq` | 该 instance 内**单调递增**，外壳据此检测缺口 / 做增量拉取 |
| `type` | 来自 `CoreEvent` 枚举（Rust 侧 `#[serde(tag = "type")]`，禁止手写字符串） |
| `payload` | 枚举变体载荷，禁止“三种形状兼容” |

**增量游标契约（t30 + t44 + v6，外壳/外部消费者必读）**：外壳拉增量时，`after_seq` **必须**用**上一次查询返回的 `next_seq`**（= **`change_seq` 变更序水位**，v6 起；早期版本误用 `history.history_id` 插入序，无法发现删除）；事件信封里的 `seq` 只表示“有新数据”的唤醒信号，**不能**当游标用——两者不同源（`seq` 是事件泵计数器，重启后从 0 起）。收到事件 → 用上次的 `next_seq` 拉一次增量 → 用新的 `next_seq` 覆盖本地水位。详见 §4.8.8 的 `cb_list_history` 与本节下方「双游标契约」。

**双游标契约（历史页翻页 + 增量消费，外壳/外部消费者必读）**：`cb_list_history` 有两个**互斥**游标，**跑在两个不同的序列上**——这是 v6 的关键修正，混用会出错：

| 请求 | 序列 | 语义 | 返回排序 | 下一页游标 |
|---|---|---|---|---|
| `after_seq` | **`change_seq`**（变更序） | 增量：返回 `change_seq > after_seq` 的**变更**（插入**与删除**） | **升序** | `next_seq`（本页最大 `change_seq`） |
| `before_seq` | `history_id`（插入序） | 浏览更旧：`history_id < before_seq` | **倒序** | `prev_seq`（本页最小 `history_id`） |
| 都不给 | `history_id` | 首拉（最新一页） | **倒序** | `prev_seq`；`next_seq = MAX(change_seq)` |

- **`after_seq` 能发现删除**：`deleted` 可能包含**已不在 `history` 表里**的 item_id（保留策略硬删后仍有变更记录）。早期用 `history_id` 做水位时做不到这点。
- **`after_seq` 是有界契约**：变更日志按 TTL 裁剪（默认 7 天，`CB_CHANGE_LOG_TTL_MS`），**只保证窗口内的变更可被发现**；滞后超过窗口的消费者必须全量对账。
- 两个游标同时给非 0 → `INVALID_MESSAGE`（`after_seq = 0` 等同未指定，可与 `before_seq` 共存）。
- `prev_seq` 是 **`number|null`、字段恒存在**：`null` 表示该方向没有下一页；**不要用"字段缺失"判断终止**。
- 两个方向都用 keyset，**不用 `OFFSET`**——期间有新条目写入时 OFFSET 会跳条/重复。
- `has_more` 指的是**当前请求方向**是否还有下一页。

**事件目录（替代原 4.5.6 的旧清单）**

| 通道 | 事件 | 说明 |
|---|---|---|
| **关键（不可丢）** | `CORE_PHASE { phase, step? }` | `Initializing/Running/Degraded/ShuttingDown/Stopped`；`step` 用于启动进度 |
| | `PEER_ONLINE { device_id, name?, addr? }` | |
| | `PEER_OFFLINE { device_id, reason }` | `reason` 来自 `SessionCloseReason` 枚举 |
| | `PEER_CHANGED { device_id, share_to_peer, accept_from_peer }` | 命名统一大写 |
| | `PEER_REQUIRES_ATTENTION { device_id, reason }` | 熔断：连续失败超阈值，已停止自动重连，等用户处置 |
| | `ITEM_META_ADDED { meta, origin, policy? }` | `origin = local \| remote` |
| | `ITEM_DELETED { item_id, origin }` | |
| | `INGEST_REJECTED { request_id, code, message? }` | ingest 全异步后的失败出口 |
| | `CONTENT_CACHED { request_id, transfer_id, local_ref }` | |
| | `TRANSFER_FAILED { transfer_id, code, message? }` | |
| | `TRANSFER_CANCELLED { transfer_id }` | |
| | `CORE_ERROR { code, scope, retryable, affects_session, message? }` | 同时包含执行体降级（`scope = Plane`） |
| | `BACKPRESSURE { target, dropped, reason }` | 背压显式上报，见 4.4.5 |
| **进度（可合并/可丢）** | `TRANSFER_PROGRESS { transfer_id, bytes_done, bytes_total }` | **采样产生**（200ms），不在数据面 push |

**三条约束**

1. **不再有 `LOG_WRITTEN` 事件**：日志走 `cb_logs_*` 查询接口。当前外壳伪造该事件的实现必须删除（否则 Core 事件流里混入非 Core 产生的事件，`seq` 语义被破坏）。
2. **关键通道不可丢**：队列满时允许短暂等待，仍满则计 `dropped_critical` 并发 `CORE_ERROR`，绝不静默驱逐。业界为此专门从“静默有界驱逐”改为“critical 事件 fail-closed 背压”：naive latest-only 丢掉了 7/7 条关键事件 `[issue #668](https://github.com/Unjuno/agent-interface/issues/668)`。
3. **进度通道可合并**：同一 `transfer_id` 只保留最新一条（状态可替换 ≠ 事件可丢，两者缓冲语义必须分开）。

---

### 4.5.7 v1 验收对应关系（把 API 对齐到 M1~M3）

- M1（网络闭环）：
  - 依赖：`cb_init` + `PEER_ONLINE/OFFLINE` + `set_global_policy`
- M2（元数据同步）：
  - 依赖：`ingest_local_copy` 触发对端 `ITEM_META_ADDED`
- M3（Lazy Fetch 正文闭环）：
  - 依赖：`ensure_content_cached` + `CONTENT_CACHED/FAILED/PROGRESS` + 本地落盘引用（local_ref）


## 4.6 数据模型（Core DTO / Domain / DbRow）

本节把 Core 的数据模型写成“字段级规格”，用于：
- Rust 内部实现（Domain / DbRow）
- 跨边界（FFI JSON / 协议 JSON）的 DTO 一致性
- DB schema、CAS 落盘、Lazy Fetch 传输都能对齐

命名分层原则沿用你文档里已有口径（避免 DTO/Entity 混乱）：
- `AccountProfile` / `PeerRule` / `TemporaryGrant`：**领域模型（Domain）**
- `DbAccountRow` / `DbPeerRuleRow`：**数据库行（DB Row）**
- `AccountDto` / `PeerDto`：**跨 FFI 的 DTO**（serde + JSON）

---

### 4.6.1 通用约定（所有模型通用）

- `*_id`：UUID 字符串
- `ts_ms`：Unix epoch 毫秒（i64）
- `sha256`：hex 字符串（小写，64 字符）
- `mime`：IANA MIME（例如 `text/plain`、`image/png`）
- JSON 兼容：
  - 未识别字段必须忽略（向后兼容）
  - 必填字段缺失 → 参数错误（`GEN_INVALID_MESSAGE` 或等价）

---

### 4.6.2 ClipboardSnapshot（壳 → Core：本机复制输入）

> 这是壳监听系统剪贴板后，送入 Core 的“原始快照”。Core 负责生成 item_id、写库、广播元数据。

```json
{
  "type": "ClipboardSnapshot",
  "ts_ms": 0,
  "source_app": "optional-string",
  "kind": "text|image|file_list",

  "share_mode": "default|local_only|force",

  "text": {
    "mime": "text/plain",
    "utf8": "..."
  },
  "image": {
    "mime": "image/png",
    "bytes_b64": "..."
  },
  "files": [
    {
      "rel_name": "Photos/a.png",
      "size_bytes": 123,
      "sha256": "hex-optional",
      "abs_path": "C:\\Users\\...\\report.pdf"
    }
  ]
}
````

规则：

* `kind=text`：必须有 `text.utf8`
* `kind=image`：v1 允许壳直接传 `bytes_b64`（本机），Core 落 CAS；网络传输不走 b64（见 3.3.12）
* `kind=file_list`：
  * `files[]` 必须非空
  * `rel_name` 必须为“相对路径/展示名提示”，不得为绝对路径；不得包含 `..`
  * 分隔符允许为 `/` 或 `\`（Core 会归一化）；不允许控制字符
  * `sha256` 在 v1 可选（可后算）；但若壳已能拿到哈希则建议填写（利于去重与校验）
* v1 限制（默认值见 4.2.3）：
  * `share_mode=default`：遵循软限制；若超限 Core 返回 `ITEM_TOO_LARGE` 语义的拒绝（规范码为 `CONTENT_TOO_LARGE`，建议在错误 context 里带上 soft_limit_bytes/actual_bytes），外壳弹窗决定是否重试
  * `share_mode=local_only`：只写本机历史，不广播元数据
  * `share_mode=force`：无视软限制继续同步，但仍必须遵守硬上限；且 text 超限时不做自动预取
* role ↔ Client/Server
* record_version
* cipher_alg（固定也行，比如 xchacha20poly1305）
* kek_id / key_id（本地 keystore 的 key 标识）
* nonce
* ciphertext
* created_at_ms/rotated_at_ms
---

### 4.6.3 ItemMeta（网络广播/本地历史的“权威元数据”）

> Lazy Fetch 的核心：复制时只同步 meta；正文/文件按需拉取。

```json
{
  "type": "ItemMeta",
  "item_id": "uuid",
  "kind": "text|image|file_list",
  "created_ts_ms": 0,
  "source_device_id": "uuid",
  "source_device_name": "optional",
  "size_bytes": 0,

  "preview": {
    "text": "optional-short",
    "image_hint": { "w": 0, "h": 0 },
    "file_count": 0
  },

  "content": {
    "mime": "text/plain|image/png|application/octet-stream",
    "sha256": "hex",
    "total_bytes": 0
  },

  "files": [
    {
      "file_id": "uuid",
      "rel_name": "Photos/a.png",
      "size_bytes": 123,
      "sha256": "hex-optional"
    }
  ],

  "expires_ts_ms": 0
}
```

字段规则：

* `item_id`：由源设备生成（全局唯一）
* `source_device_id`：源设备在本账号下的 device_id
* `preview.text`：

  * 文本：建议截断到 200~500 字符
  * 图片/文件：可不填
* `content.sha256` / `content.total_bytes`：

  * text/image：必须有（用于 CAS 与校验）
  * file_list：`content` 可用于“列表 JSON 本身”的哈希（可选），真正文件哈希在 `files[]`
* `expires_ts_ms`：v1 可默认 `created + 7d`（或配置），用于清理策略

---

### 4.6.4 LocalContentRef（Core → Shell：本地可用引用）

> `ensure_content_cached` 成功后，Core 给 Shell 的结果必须是“平台可消费”的引用。

```json
{
  "type": "LocalContentRef",
  "kind": "text|image|file",
  "item_id": "uuid",
  "mime": "text/plain|image/png",
  "text_utf8": "optional",
  "local_path": "optional",
  "uri": "optional",
  "sha256": "hex",
  "total_bytes": 0
}
```

**规则：**

* `kind=text`：优先返回 `text_utf8`（Shell 直接写系统剪贴板）。
* `kind=image`：
  * 返回 `local_path`（指向 Core 管理目录中的图片文件）。
  * Shell 职责：读取该路径图片数据，转换为平台剪贴板支持的格式（如 Windows `CF_DIB` / `CF_BITMAP`）写入。
  * 约束说明：
    * image 类型对应的 local_path 必须指向 Core 管理的 CAS（或等价受管存储）中的文件；
    * Core 不得将外部路径、临时下载路径或源应用路径直接暴露给 Shell；
    * image 正文与 file 正文在存储一致性上遵循相同的 CAS 规则。

* `kind=file`：
  * 返回 `local_path`（落盘结果）。
  * 若是文件列表：Core 对每个 file_id 分别拉取，Shell 最终拿到多个 path。
  * **Shell 职责（Windows）**：Shell 必须将这些 `local_path` 封装为 **`CF_HDROP` (DROPFILES 结构)** 写入系统剪贴板，以支持文件粘贴到资源管理器。

---

### 4.6.5 Peer / Session（状态快照模型）

```json
{
  "type": "PeerDto",
  "device_id": "uuid",
  "device_name": "optional",
  "account_tag": "hex",
  "capabilities": ["text","image","file"],
  "state": "Offline|Connecting|TransportReady|AccountVerified|Online|Backoff",
  "last_seen_ts_ms": 0,
  "addrs": ["ip:port", "ip:port"]
}
```

说明：

* `addrs` 来源于 discovery（仅线索，不作安全结论）
* `state` 与你 Session 状态机一致（2.2.6/2.2.7）

---

### 4.6.6 Transfer（Lazy Fetch 传输任务模型）

```json
{
  "type": "TransferDto",
  "transfer_id": "uuid",
  "kind": "content|file",
  "item_id": "uuid",
  "file_id": "optional-uuid",
  "device_id": "uuid",
  "state": "Init|Begin|Streaming|Done|Failed|Cancelled",
  "bytes_done": 0,
  "bytes_total": 0,
  "started_ts_ms": 0
}
```

规则：

* `transfer_id` 必须与 3.3.12 的 `transfer_id` 一致（用于 stream 关联）
* `bytes_total` 来自 `CONTENT_BEGIN/FILE_BEGIN.total_bytes`

---

### 4.6.7 Policy（v1 最小可实现）

```json
{
  "type": "PolicyDto",
  "default": "allow|deny",
  "peer_rules": [
    { "device_id": "uuid", "action": "allow|deny" }
  ],
  "share_ttl_ms": 604800000
}
```

规则：

* v1 允许最小策略：默认 allow/deny + 单 peer 覆盖
* `share_ttl_ms` 影响 `expires_ts_ms` 的默认生成与清理

---

### 4.6.8 DbRow（数据库行镜像：与 schema 一一对应）

> 这里定义“字段级”Row，目的是让 migrations 与代码映射稳定。

建议最小表集合（与 v1 能力对齐）：

* `peers`
* `items`
* `files`（用于 file_list 的条目）
* `history`
* `content_cache`（CAS 索引）
* `transfers`（可选：用于崩溃后诊断；v1 可不持久化）

DbRow 示例（结构示意）：

* `DbPeerRow`：`device_id` `device_name` `account_tag` `last_seen_ts_ms` `capabilities_json`
* `DbItemRow`：`item_id` `kind` `created_ts_ms` `source_device_id` `size_bytes` `mime` `sha256` `total_bytes` `expires_ts_ms` `preview_json`
* `DbFileRow`：`file_id` `item_id` `rel_name` `size_bytes` `sha256`
* `DbHistoryRow`：`row_id`(auto) `item_id` `sort_ts_ms` `source_device_id`
* `DbContentCacheRow`：`sha256` `path` `size_bytes` `present` `last_access_ts_ms`

约束：

* `items.sha256` 必须可作为 CAS key（text/image）
* `content_cache` 以 sha256 为主键，支持去重与存在性检查
* `history` 只负责排序与过滤，不重复存大字段（大字段在 items/preview_json）

---

### 4.6.9 DTO 与协议字段对齐清单（防止“同名不同义”）

* `item_id`：协议（3.3.11）/Wire（3.3.12）/DB（items）/FFI（DTO）必须一致
* `transfer_id`：仅用于 Content/File stream 的传输任务（3.3.12.4/5）
* `sha256 + total_bytes + mime`：

  * 对端响应头（CONTENT_BEGIN/FILE_BEGIN）与本地 CAS/DB 必须一致
* `capabilities`：

  * discovery TXT `cap=...`（线索）
  * HELLO `capabilities`（权威声明）
  * PeerDto.capabilities（本地合并结果）





## 4.7 错误模型与版本策略

本节定义：
- Core 内部统一错误对象（含：错误码、是否可重试、影响范围）
- 错误如何在：协议 / Core API / FFI / Event 中传播
- 协议版本与存储版本如何做兼容与升级

协议错误码“枚举与含义”以 3.3.11.4 为准（GEN/CONN/TLS/AUTH/POLICY/CONTENT）；
错误使用原则与“是否影响 Session”以 3.3.11.5~3.3.11.6 为准。

> **口径**：本章混合 `【目标态】` 与 `【现状】`，以各小节标题后的标记为准（规则见 4.0）。

---

### 4.7.1 统一错误对象（CoreError）`【目标态】`

结构保持不变，但 **`code` 从字符串升级为枚举**（`api/error.rs::ErrorCode`，`#[non_exhaustive]`）：

```rust
#[derive(Serialize, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    // GEN
    InvalidMessage, ProtocolMismatch, InternalError,
    // 生命周期与执行体
    CoreBusy, CoreShuttingDown, StoreBusy, QueryTimeout, PlaneDegraded, EventBackpressure,
    // CONN / TLS / AUTH
    ConnTimeout, ConnClosed, TlsHandshakeFailed, TlsPinMismatch,
    AuthAccountMismatch, OpaqueFailed,
    // POLICY
    PermissionDenied, ContentTooLarge, RateLimited,
    // CONTENT
    ItemNotFound, ItemExpired, ContentUnavailable, TransferCancelled, IoError,
}
```

```json
{
  "type": "CoreError",
  "code": "ITEM_NOT_FOUND",
  "message": "human readable, optional",
  "scope": "Core|Session|Transfer|Store|Cas|Ffi|Plane",
  "retryable": false,
  "affects_session": false,
  "device_id": "optional-uuid",
  "transfer_id": "optional-uuid",
  "request_id": "optional-uuid",
  "detail": { }
}
```

规则：
- `code` 只能来自该枚举；**禁止字符串字面量**。现状：envelope 的 `error.code` 已全部经 `ErrorCode` 映射（`FfiCode::from_core_code` 收敛），**该偏差已销账**。仍可见的两处 `"ITEM_TOO_LARGE"` 字面量在 `session/transfer/recv/{admit,begin}.rs`，它们是 `emit_transfer_failed` 的**传输失败 reason**（另一套码族，不进 envelope 的 `error.code`），不受本条约束。
- `message` 仅供人类阅读，程序逻辑只看 `code`。
- `retryable` / `affects_session` 由 4.7.2 的表格决定，不允许随手填。
- 枚举需可被代码生成导出到外壳侧强类型（C# enum / Swift enum），使外壳的 `switch` 能被编译器查穷尽。

---

### 4.7.2 错误分层与行为规则（必须写死）

本节把 3.3.11.5/3.3.11.6 的原则落到 Core 行为上：哪些错误会让 Session 退避、哪些只影响单个请求/单个 Stream。

#### A) Handshake / Auth 类（TLS / AUTH / OPAQUE）

* 典型码：`TLS_HANDSHAKE_FAILED`、`TLS_PIN_MISMATCH`、`AUTH_ACCOUNT_TAG_MISMATCH`、`OPAQUE_FAILED`、`AUTH_REVOKED`
* 规则：

  * `affects_session = true`
  * SessionActor 必须进入 Backoff（Connecting → Backoff），并按退避策略重连或等待人工处理（符合 3.3.11.5 第 3 条）
  * `retryable`：

    * 握手失败/超时（TLS/CONN）可能可重试：true（但受 Backoff 控制）
    * 账号撤销/OPAQUE 失败：默认 false（除非用户重新配对/刷新凭据）

#### B) Permission / Policy 类（POLICY）

* 典型码：`PERMISSION_DENIED`、`SHARE_EXPIRED`、`CONTENT_TOO_LARGE`、`RATE_LIMITED`
* 规则（必须符合 3.3.11.6）：

  * `affects_session = false`（不影响在线状态）
  * `retryable = false`（权限错误不得自动重试，避免无意义请求）
  * 对应动作：

    * 直接让该请求失败（TransferFailed / CoreError 事件），但 Session 保持 Online

#### C) Content / Resource 类（CONTENT）

* 典型码：`ITEM_NOT_FOUND`、`ITEM_EXPIRED`、`CONTENT_UNAVAILABLE`、`TRANSFER_CANCELLED`
* 规则（必须符合 3.3.11.6）：

  * `affects_session = false`（只影响单个 Stream/Transfer）
  * `retryable`：

    * `TRANSFER_CANCELLED`：false
    * `CONTENT_UNAVAILABLE`：可按产品策略为 true/false（v1 建议 false，交给用户再次触发）

#### D) Generic / Internal（GEN）

* 典型码：`GEN_INVALID_MESSAGE`、`GEN_PROTOCOL_MISMATCH`、`GEN_INTERNAL_ERROR`
* 规则：

  * `GEN_INVALID_MESSAGE`：

    * `affects_session` 视发生位置：如果是握手/Control 关键帧 → true（可视为协议不一致/对端异常）；如果是某个请求体 → false
  * `GEN_PROTOCOL_MISMATCH`：`affects_session=true`，直接断开并进入 Backoff（版本不兼容）
  * `GEN_INTERNAL_ERROR`：默认 `affects_session=false`，但必须发 `CORE_ERROR` 事件；若连续发生可触发自我保护（可选）

---

### 4.7.3 错误传播路径（协议 / API / FFI / Event）

#### A) 协议层（Control 通道）

* 当某个 Control 请求失败：

  * 返回 `ERROR` 消息（或等价结构），包含：`reply_to`、`code`、`message?`、`scope?`
* 当 Content/File 传输失败（Wire=B）：

  * 可在该 stream 上返回 `ERROR` 头帧后关闭；或在 Control 通道发 `ERROR`（推荐做二者其一，v1 建议：Control 通道统一报错更好排查）

#### B) Core API 同步返回

* 对于 Query 类 API（list_history/get_item_meta/list_peers 等），允许同步返回：

  * `{"ok":true,"data":...}` 或 `{"ok":false,"error":CoreError}`
* 对于 Command 类 API（ensure_content_cached/ingest_local_copy 等），同步阶段只返回：

  * “参数/队列是否接受”的错误（例如：`CORE_BUSY`、`GEN_INVALID_MESSAGE`、`CONTENT_TOO_LARGE`）
  * 真正执行阶段的错误必须通过 Event 返回（见 4.5 事件规范）

#### C) FFI（C ABI）返回与事件

* FFI 同步返回值只表达两类失败：

  1. 入参 JSON 不合法 / 缺字段 → `GEN_INVALID_MESSAGE`
  2. Core 当前不可用（队列满/已 shutdown）→ `CORE_BUSY` / `CORE_SHUTTING_DOWN`
* 网络/传输/权限/内容类失败统一走事件：

  * `TRANSFER_FAILED { transfer_id, code, message? }`
  * `CORE_ERROR { code, message?, context? }`
    （这些事件类型你已在 4.5 的事件规范里定义过，保持一致即可）

---

### 4.7.4 版本策略（v1）

v1 至少需要管理 3 类版本：

1. **协议语义版本**（proto）
2. **Wire 编码版本**（wire：CBFrame + bytes 流规则）
3. **存储 schema 版本**（sqlite migrations + cas layout）

#### A) proto 版本（语义层）

* 采用 `proto_major.proto_minor`（例如 1.0）
* 兼容规则：

  * major 不同：不兼容 → `GEN_PROTOCOL_MISMATCH`，断开会话
  * major 相同 minor 不同：兼容

    * 未识别字段忽略（向后兼容）
    * 新增 message type：旧端收到应忽略并不崩溃（仍保持 Online）

#### B) wire 版本（编码层）

* v1 wire 固定为：`CBFrame(u32be_len + json)` + `CONTENT_BEGIN/FILE_BEGIN + raw bytes`（3.3.12）
* wire 变更（例如压缩、分块校验）必须通过：

  * Control 握手阶段声明 `wire_rev`
  * 若不支持 → `GEN_PROTOCOL_MISMATCH`

#### C) 存储 schema 版本（sqlite）

* schema 采用单调递增 `schema_version`（整数）
* 启动时：

  * 若 db 版本 < 当前版本：自动 migrations（WAL 模式）
  * 若 db 版本 > 当前版本：拒绝启动或只读模式（v1 建议：拒绝启动并报 `GEN_PROTOCOL_MISMATCH` 或专用 `STORE_SCHEMA_TOO_NEW`）

> 你说的“4.6 数据库与缓存”会在 Step 9 写 4.9 时合并进去，届时 schema_version、migrations、CAS layout 会在 4.9 作为权威来源。

---

### 4.7.5 可观测性（必须能定位问题）

* 所有 CoreError 必须写入日志（至少：code/scope/device_id/transfer_id）
* 建议对外提供：

  * `get_status()` 返回最近错误计数/最后错误摘要（你在 4.5 里已经列了诊断接口）
* 发生影响 Session 的错误（affects_session=true）时必须同时：

  * 触发 SessionStateChanged（Online→Backoff）
  * 发出一个可见错误事件（CORE_ERROR 或 PEER_OFFLINE 附 reason）



## 4.8 FFI（C ABI）合约与头文件

本节定义 Windows Shell（C#）调用 Rust Core 的 **C ABI 边界**：
- 采用“全 JSON 入参/出参 + 单一事件回调”的薄封装（路线 A）
- 明确：字符串所有权、回调线程、错误返回、版本兼容、资源释放
- 头文件路径为：`platforms/windows/include/clipbridge_core.h`（另两份在 `platforms/{android,macos}/include/`，三份必须逐字相同）

> 设计原则：FFI 只做封送，不写业务逻辑；业务逻辑必须留在 `cb_core`（见 4.3）。
>
> **口径**：本章混合 `【目标态】` 与 `【现状】`，以各小节标题后的标记为准（规则见 4.0）。

---

### 4.8.1 ABI 版本与实例标识 `【目标态】`

- `CB_FFI_ABI_MAJOR` / `CB_FFI_ABI_MINOR`：ABI 版本；major 不同即不兼容（`cb_init` 失败并返回 `PROTOCOL_MISMATCH`），minor 不同向后兼容。
- `cb_get_ffi_version()`：诊断用。
- **新增 `instance_id`**：`cb_init` 成功后返回 `{"ok":true,"data":{"instance_id":"uuid","event_seq":0,"handle":"..."}}`。
  - `instance_id` 标识“这一次 Core 实例”：由 Core 初始化时的 `EventSink` 生成，`cb_init` 只转发该值——**FFI 不得另造第二个 id**，否则外壳会把每条事件都判成“Core 重建”并丢弃（§4.11.9 A 记的就是这个缺陷）；
  - 外壳持久化上次的 `instance_id`；**不一致就丢弃本地投影、全量重查**。这替代当前 Windows 外壳手写的 `_coreLifecycleEpoch`，把生命周期语义从外壳搬回契约。
- 预 v1 阶段不承诺跨版本互通：协议与 ABI 均以“同版本才握手”为前提（见 4.7.4）。

---

### 4.8.2 线程模型（Shell 必须适配）`【目标态】`

| 入口类 | 调用线程要求 | Core 行为 |
|---|---|---|
| 命令 | 任意线程 | 只做校验 + 投递，**立即返回**；绝不阻塞调用线程 |
| 查询 | 任意线程，**但不得是 UI 线程** | 允许阻塞至 `QUERY_DEADLINE`（默认 2s），只读只读池或内存快照 |
| 纯本地 | 任意线程 | 常数时间 |
| 事件回调 | **固定 `cb-event-pump` 线程** | 不在任何锁内；外壳必须 marshal 到自己的 UI 线程 |

- 同一句柄的调用**允许来自多线程**（句柄表内部并发安全，见 4.8.4）；但外壳仍应避免在回调线程内发起命令（重入禁令，见 4.5.2）。
- 回调线程不承诺与任何外壳线程相同；跨平台外壳不得依赖线程标识做逻辑判断。

---

### 4.8.3 字符串与内存所有权（必须严格遵守）

FFI 所有字符串都用 UTF-8 `char*`。

**入参：**
- 由调用方（Shell）分配与管理，Core 只读，不缓存指针
- 入参为 JSON 字符串（UTF-8）

**出参：**
- 由 Core 分配返回 `char*`（UTF-8）
- 调用方必须使用 `cb_free_string(ptr)` 释放
- 除事件回调参数外，任何 `cb_*` 返回的 `const char*` 在调用 `cb_free_string` 前保持有效。

**事件回调参数（cb_on_event_fn 的 json）**
- `json` 是临时指针，仅在回调期间有效；壳侧必须立刻拷贝后再异步处理。

**禁止：**
- 用 `free()` / `CoTaskMemFree()` 释放 Core 字符串
- Shell 把入参指针长期保存给 Core（Core 绝不依赖调用方指针的生命周期）

---

### 4.8.4 句柄（handle）与生命周期 `【目标态】`

**用世代句柄表替代“导出指针地址”。**

```rust
// crates/cb_core_ffi/src/handle.rs
pub type Handle = u64;                       // (index << 32) | generation
struct HandleTable { slots: RwLock<Slab<Arc<CoreHandle>>> }  // 或 Vec<Option<(u32, Arc<_>)>>
```

规则：
1. `cb_init` 成功返回的 `handle` 是**不透明整数**，外壳不得解引用、不得持久化、不得跨进程传递；
2. 每次释放槽位 `generation += 1`，于是**所有旧句柄自动失效**（ABA/use-after-free/double-free 在类型层不可能）；
3. 句柄失效后任何入口返回 `CORE_SHUTTING_DOWN`，**不 panic、不解引用已释放内存**；
4. `cb_shutdown` 幂等：第一次真正关闭并释放槽位，之后返回成功空 envelope；
5. 允许同一句柄被多线程并发调用（内部 `RwLock` + `Arc` 保证共享只读）。

> 依据：世代索引是跨 FFI 边界管理对象生命周期的标准做法，用 generation 解决 ABA 且 `#[repr(C)]` 跨语言稳定 `[goud-engine handle](https://docs.rs/goud-engine-core/0.0.828/goud_engine/core/handle/)`；同类方案见 `OpaqueTracker/Handle<T>` `[safer_cffi](https://docs.rs/safer_cffi/0.2.0/src/safer_cffi/lib.rs.html)`。安全目标是 uniffi 的立身原则：“即使外部语言以极其错误或恶意的方式调用，也绝不可能触发 Rust 的 UB” `[uniffi design principles](https://github.com/mozilla/uniffi-rs/blob/39baae76c21fc47603f890d702072254592f7dd8/docs/manual/src/internals/design_principles.md)`。

---

### 4.8.5 回调接口（事件驱动：单入口）

v1 使用 **单一事件回调**：
- `on_event(const char* event_json, void* user_data)`

事件 JSON 的字段与类型以 4.5.6 为准（`type/ts_ms/payload/...`）。

---

### 4.8.6 错误返回规则（同步返回 vs 异步事件）`【目标态】`

#### A) 同步返回（仅表达“入口层”失败）

| 场景 | 码 |
|---|---|
| JSON 语法错 / 缺字段 / 参数非法 | `INVALID_MESSAGE` |
| 命令队列满、执行体忙 | `CORE_BUSY` / `STORE_BUSY`（**可重试**） |
| 已进入 `ShuttingDown` / 句柄失效 | `CORE_SHUTTING_DOWN` |
| 查询超时 | `QUERY_TIMEOUT` |
| 本机 snapshot 超硬上限 | `CONTENT_TOO_LARGE` |

```json
{ "ok": false, "error": { "code": "STORE_BUSY", "message": "…", "scope": "Ffi", "retryable": true } }
```

#### B) 异步错误（执行过程中失败）

- 一律走事件：`INGEST_REJECTED` / `TRANSFER_FAILED` / `CORE_ERROR`；
- 错误码、`retryable`、`affects_session` 必须符合 4.7.2 的分层表；
- **`affects_session = true` 时必须同时产生会话状态迁移**（进入 `Backoff` 或 `Offline`），不允许只报错不改状态。

#### C) `cb_shutdown` 属“有界同步”（t44）

`cb_shutdown` 在返回前同步串完六阶段关闭（每阶段有 deadline）并等事件泵 `Quiet`；最坏耗时小于 `sum(阶段 deadline) + Quiet`（典型 < 2 s）。它**不保证“立即返回”**，但**保证“一定返回”**；返回后不再有任何回调，之后所有入口返回 `CORE_SHUTTING_DOWN`。外壳若不想阻塞自己的线程，请在后台线程调用；本批不改为投递式关闭（投递式需要 `accepted` 语义与 `CORE_PHASE{STOPPED}` 收尾，属于后续演进）。

---

### 4.8.7 头文件规范：clipbridge_core.h `【目标态】`

> 规范级头文件。**三平台共用同一份内容**（导出面必须完全一致，见 4.3.2 禁止项 6）；
> 物理路径为 `platforms/windows/include/clipbridge_core.h`，另两份在 `platforms/{android,macos}/include/`；
> CI 断言三份文件逐字相同，且 `crates/cb_core_ffi/src/exports.rs` 的导出集与本头文件一致。
>
> 本节与 4.8.1（ABI/实例标识）、4.8.4（世代句柄）、4.8.6（同步/异步错误）、4.5.1（三类入口）保持一致。
> `【目标态】` = 尚未实现；`现状` 差异见每条注释。

**导出面：共 35 个符号（33 个在用 + 2 个废弃保留）**

| 类 | 数量 | 说明 |
|---|---:|---|
| 生命周期 | 4 | 版本、init、shutdown、释放字符串 |
| 命令 | 10 | 立即返回 `request_id`/`transfer_id`/`accepted`，结果走事件 |
| 查询 | 7 | 有界同步（`QUERY_DEADLINE`，默认 2s），支持 `after_seq` 增量 |
| 日志 | 9 | 唯一使用 `int` 返回 + 出参的风格，理由见注释 |
| 维护/导出 | 3 | 备份、清库 |
| 废弃保留 | 2 | 符号保留、语义为空操作，避免旧外壳链接失败 |

```c
#pragma once
#include <stdint.h>

#ifdef _WIN32
  #define CB_CALL __cdecl
  #ifdef CLIPBRIDGE_CORE_EXPORTS
    #define CB_API __declspec(dllexport)
  #else
    #define CB_API __declspec(dllimport)
  #endif
#else
  #define CB_CALL
  #define CB_API
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* ==================== ABI 版本（4.8.1） ==================== */
#define CB_FFI_ABI_MAJOR 1
#define CB_FFI_ABI_MINOR 0

/* ==================== 句柄（4.8.4） ====================
 * 世代索引，不是指针：(index << 32) | generation。
 * - 0 恒非法；任何入口收到 0 返回 CORE_SHUTTING_DOWN 的 envelope，绝不解引用。
 * - 槽位释放时 generation+1，所有旧句柄自动失效（UAF / double-free / ABA 不可能）。
 * - 不得持久化、不得跨进程或跨机器传递。
 * - 允许同一句柄被多线程并发调用（内部 RwLock + Arc，只共享只读）。
 */
typedef uint64_t cb_handle;
#define CB_HANDLE_INVALID ((cb_handle)0)

/* ==================== 事件回调（4.8.5） ====================
 * - 恒定在 cb-event-pump 单一线程上调用；外壳必须自行 marshal 到 UI 线程。
 * - event_json_utf8 只在回调期间有效，外壳必须立即拷贝。
 * - 回调内禁止同步调用任何 cb_* 入口（重入禁令，见 4.5.2），否则事件泵可能自锁。
 * - 回调必须快：禁止阻塞 I/O 或长计算；重活转发到外壳自己的队列。
 */
typedef void (CB_CALL *cb_on_event_fn)(const char* event_json_utf8, void* user_data);

/* ==================== 统一 envelope（4.7.1 / 4.8.6） ====================
 * 成功: {"ok":true,"data":...}
 * 失败: {"ok":false,"error":{"code":"...","message":"...","scope":"Ffi","retryable":true|false}}
 * 所有返回 const char* 的入口，结果必须由 cb_free_string 释放；不得用 free()/CoTaskMemFree()。
 * code 取自 ErrorCode 枚举（4.7.1），外壳应生成强类型 enum 以查穷尽。
 */

/* ---------------- 生命周期 ---------------- */
CB_API void        CB_CALL cb_get_ffi_version(uint32_t* out_major, uint32_t* out_minor);
/* cfg 内含 data_dir/cache_dir/device_id/account_uid/limits 等（见 4.8.8.1）。
 * 成功: {"ok":true,"data":{"handle":"<u64 十进制字符串>","instance_id":"uuid","event_seq":0}}
 * 失败: Failed 语义（路径/DB 不可用）。
 * 注意：init 内部并发完成 store/cas/net 初始化，并逐阶段发 CORE_PHASE；网络或 CAS 失败降级为
 *      Degraded 而不是失败。外壳可先出窗口再在后台线程调用本函数。 */
CB_API const char* CB_CALL cb_init(const char* cfg_json, cb_on_event_fn on_event, void* user_data);
/* 幂等。六阶段关闭（4.4.9），超时即放弃但保证返回后不再有任何回调。
 * 之后所有入口（除 cb_free_string）返回 CORE_SHUTTING_DOWN。 */
CB_API const char* CB_CALL cb_shutdown(cb_handle h);
CB_API void        CB_CALL cb_free_string(const char* s);

/* ---------------- 命令（立即返回；业务结果走事件；4.5.1） ----------------
 * data 形态: {"request_id":"uuid"} | {"transfer_id":"uuid"} | {"accepted":true}
 * 同步失败仅限入口层: INVALID_MESSAGE / CORE_BUSY / STORE_BUSY / CORE_SHUTTING_DOWN / CONTENT_TOO_LARGE
 */

/* 本机复制。sha256 与落库/落盘都在 Core 的 ingest 管道内完成，绝不在调用线程算哈希。
 * 结果事件: ITEM_META_ADDED{origin:local} 或 INGEST_REJECTED{request_id,code} */
CB_API const char* CB_CALL cb_ingest_local_copy(cb_handle h, const char* snapshot_json);

/* 请求正文落地。transfer_id 在边界生成并立即返回，不再等待 NetManager 回包。
 * 结果事件: CONTENT_CACHED / TRANSFER_FAILED / TRANSFER_CANCELLED */
CB_API const char* CB_CALL cb_ensure_content_cached(cb_handle h, const char* req_json);

CB_API const char* CB_CALL cb_cancel_transfer(cb_handle h, const char* transfer_id_json);
CB_API const char* CB_CALL cb_delete_item_local(cb_handle h, const char* item_id_json);
CB_API const char* CB_CALL cb_delete_item_global(cb_handle h, const char* item_id_json);
/* policy_json: {"peer_id":"...","share_to_peer":true,"accept_from_peer":false}；成功后发 PEER_CHANGED */
CB_API const char* CB_CALL cb_set_peer_policy(cb_handle h, const char* policy_json);
CB_API const char* CB_CALL cb_clear_peer_fingerprint(cb_handle h, const char* peer_id_json);
CB_API const char* CB_CALL cb_clear_local_cert(cb_handle h);
CB_API const char* CB_CALL cb_clear_cache(cb_handle h);
/* 目标态新增：主动触发一次 GC。reason_json: "Manual"|"CacheLimit"|"HistoryLimit" */
CB_API const char* CB_CALL cb_run_gc(cb_handle h, const char* reason_json);

/* ---------------- 查询（有界同步，≤ QUERY_DEADLINE；4.5.4） ----------------
 * 必须在非 UI 线程调用。超时返回 QUERY_TIMEOUT 且命令仍在 Core 内继续。
 * 每个可列举对象都支持 after_seq 增量：外壳只需拉“上次 seq 之后的变化”，
 * 禁止每收到一个事件就全量 Refresh（见 4.5.6 / 4.11）。
 */
/* query_json: {after_seq?:u64, before_seq?:u64, limit:u32, kind?, device_id?, from_ms?, to_ms?}
 * 两个游标互斥（同时给非 0 → INVALID_MESSAGE）；after_seq:0 等同未指定。
 * data: {items:[ItemMeta], deleted:[item_id], next_seq:u64, prev_seq:u64|null, has_more:bool} */
CB_API const char* CB_CALL cb_list_history(cb_handle h, const char* query_json);
CB_API const char* CB_CALL cb_get_item_meta(cb_handle h, const char* item_id_json);
/* query_json: {after_seq?:u64}；data: {peers:[PeerStatus], next_seq:u64}
 * 与旧签名 cb_list_peers(h) 相比增加 query_json 参数（预 v1，无兼容包袱） */
CB_API const char* CB_CALL cb_list_peers(cb_handle h, const char* query_json);
/* data: {instance_id, event_seq, phase, health:{...}, counts:{...}} */
CB_API const char* CB_CALL cb_get_status(cb_handle h);
/* query_json: {start_ts_ms?, end_ts_ms?, bucket_sec?}；0/0 表示 Core 选默认窗口 */
CB_API const char* CB_CALL cb_query_cache_stats(cb_handle h, const char* query_json);
CB_API const char* CB_CALL cb_query_net_stats(cb_handle h, const char* query_json);
CB_API const char* CB_CALL cb_query_activity_stats(cb_handle h, const char* query_json);

/* ---------------- 日志（int 返回 + 出参） ----------------
 * 这是全库唯一的非 const char* 风格，保留原因：需同时返回受影响行数/新 ID。
 * 约定：返回 0 = 成功（out_* 为结果），非 0 = 失败（out_json 为 error envelope）。
 * 日志**不走事件**：删除 LOG_WRITTEN 的设计（4.5.6 约束 1）。
 */
CB_API int CB_CALL cb_logs_write(cb_handle h, int level, const char* component, const char* category,
                                 const char* message_en, const char* message_zh_cn,
                                 const char* exception, const char* props_json,
                                 int64_t ts_utc, int64_t* out_id);
CB_API int CB_CALL cb_logs_query_latest(cb_handle h, int level_min, const char* like, int limit,
                                        const char* lang, const char** out_json);
CB_API int CB_CALL cb_logs_query_after_id(cb_handle h, int64_t after_id, int level_min, const char* like,
                                          int limit, const char* lang, const char** out_json);
CB_API int CB_CALL cb_logs_query_before_id(cb_handle h, int64_t before_id, int level_min, const char* like,
                                           int limit, const char* lang, const char** out_json);
CB_API int CB_CALL cb_logs_query_range(cb_handle h, int64_t start_ms, int64_t end_ms, int level_min,
                                       const char* like, int limit, int offset, const char* lang,
                                       const char** out_json);
CB_API int CB_CALL cb_logs_stats(cb_handle h, const char** out_json);
CB_API int CB_CALL cb_logs_source_stats(cb_handle h, const char** out_json);
CB_API int CB_CALL cb_logs_delete_before(cb_handle h, int64_t cutoff_ms, int64_t* out_deleted);
CB_API int CB_CALL cb_logs_delete_by_ids(cb_handle h, const char* ids_json, int64_t* out_deleted);

/* ---------------- 维护 / 导出 ---------------- */
/* 单向导出备份；目标必须为空目录或不存在。data: BackupInfo（见 4.9.10） */
CB_API const char* CB_CALL cb_export_backup(cb_handle h, const char* req_json);
CB_API const char* CB_CALL cb_clear_core_db(cb_handle h);
CB_API const char* CB_CALL cb_clear_logs_db(cb_handle h);

/* ---------------- 废弃保留（符号仍在，语义为空操作） ----------------
 * 预 v1 阶段可随时删除；保留是为了避免旧外壳链接失败。
 * 实现必须返回 {"ok":true,"data":{"deprecated":true}}，不得报错，不得执行任何副作用。
 */
/* 废弃：ingest 已全异步，plan 阶段内化为 ingest 管道的第一步（4.5.1） */
CB_API const char* CB_CALL cb_plan_local_ingest(cb_handle h, const char* snapshot_json);
/* 废弃：stats.db 子系统已删除，统计改由 query_*_stats 从 core.db/CAS/history 实时计算 */
CB_API const char* CB_CALL cb_clear_stats_db(cb_handle h);

#ifdef __cplusplus
}
#endif
```

**三条使用约束（写给外壳实现者）**

1. `cb_init` 的 `handle` 是十进制字符串（`u64` 超出 JSON 安全整数范围），外壳必须按无符号 64 位解析，**不能**用双精度浮点。
2. 查询入口返回的是**分页 + 增量**结构，外壳应按 `next_seq` 维护自己的水位；`instance_id` 变化时清空全部本地投影（4.8.1）。
3. 事件里出现的 `request_id`/`transfer_id` 与命令返回值一一对应；外壳不应用“事件顺序”推断因果关系（ORDER 由 `seq` 决定）。

---

### 4.8.8 FFI JSON 负载约定（v1 最小集）

> **增量查询的游标（t30 + t44 + v6）**：`cb_list_history` / `cb_list_peers` 的 `after_seq` 取**上一次查询返回的 `next_seq`**（`cb_list_history` 的水位是 **`change_seq` 变更序**，能发现插入与删除；`cb_list_peers` 仍是内存快照水位）；事件 `seq` 只作“有新数据”的唤醒，不能当游标（两者不同源）。`deleted` 可能包含已不在 `history` 表中的 item_id（保留策略硬删后仍有变更记录）。变更日志按 TTL（默认 7 天）裁剪，**只保证窗口内可发现**，滞后超窗需全量对账。头文件 `cb_list_history` 的注释里写了同一条契约。

#### 4.8.8.1 cb_init(config_json)

建议字段（缺省可由 Core 填默认值）：

```json
{
  "type": "CoreConfig",
  "data_dir": "C:/Users/.../AppData/Local/ClipBridge",
  "cache_dir": "C:/Users/.../AppData/Local/ClipBridge/cache",
  "log_dir": "C:/Users/.../AppData/Local/ClipBridge/logs",
  "device_name": "Ryan-PC",
  "log_level": "info",
  "limits": {
    "soft_text_bytes": 1048576,
    "soft_image_bytes": 31457280,
    "soft_file_total_bytes": 209715200,

    "text_auto_prefetch_bytes": 262144,

    "hard_text_bytes": 16777216,
    "hard_image_bytes": 268435456,
    "hard_file_total_bytes": 2147483648
  },
  "active_account_uid": "",
  "keystore_mode": "shell",
  "account_keys": [
    { "account_uid": "", "key_id": "", "key_version": "", "data_key_b64": "" }
  ]
}

```
规则：
- `text_auto_prefetch_bytes` 仅用于 text；图片/文件默认不预取
- `hard_*` 是 Core 安全底线：无论 `share_mode` 如何都不能突破

#### 4.8.8.2 返回 JSON（统一 envelope）

所有返回字符串统一为：

* 成功：`{ "ok": true, "data": ... }`
* 失败：`{ "ok": false, "error": CoreError }`（CoreError 结构见 4.7.1）

例如 `cb_ensure_content_cached` 成功返回：

```json
{ "ok": true, "data": { "transfer_id": "uuid" } }
```

#### 4.8.8.3 GlobalPolicy（v1：停止/继续分享 + allowlist 下发）

`cb_set_global_policy(handle, policy_json) -> ok_json`

入参（示例）：
```json
{
  "sharing": {
    "enabled": true,
    "inbound_enabled": true,
    "outbound_enabled": true,

    "inbound_allow_peers": ["peer_id_A", "peer_id_B"],
    "outbound_allow_peers": ["peer_id_A", "peer_id_C"],

    "mode": "peer_allowlist",
    "circles": [] 
  }
}
````

语义（v1 必须实现）：

* `sharing.enabled=false`：等价于 inbound/outbound 全关（不接收、不广播）
* `inbound_enabled=false`：Core 忽略/丢弃来自对端的元数据（不落库、不产生事件）
* `outbound_enabled=false`：Core 不向外广播本机元数据（但本机仍可 ingest）
* allowlist 用于过滤目标：

  * inbound：仅 allow 的 peer 才能进入系统（其余直接丢弃）
  * outbound：仅 allow 的 peer 作为广播目标（其余不发送）

vNext 伏笔（不实现，仅定义）：

* `mode="circles"` 与 `circles` 字段用于未来 Sharing Circles；v1 固定为 `peer_allowlist`。

返回（示例）：

```json
{ "ok": true }
```

---

#### 4.8.8.4 DeleteLocal（v1：本机隐藏/删除元数据）

`cb_delete_local(handle, delete_req_json) -> ok_json`

入参（示例）：

```json
{
  "item_id": "it_..."
}
```

语义：

* v1 仅做本机删除（不广播），建议实现为 DB 软删/隐藏标记，以保证 list_history 默认不返回已删除条目。
* 若该 item 正在 transfer：允许继续完成落盘，但 UI 侧不可见（可选：实现时可取消）。

返回：

```json
{ "ok": true }
```

---

#### 4.8.8.5 CacheControl（v1：清空/修剪缓存）

`cb_cache_control(handle, cache_req_json) -> ok_json`

入参（示例）：

```json
{
  "action": "CLEAR_ALL"
}
```

或：

```json
{
  "action": "PRUNE_TO_LIMITS"
}
```

语义：

* `CLEAR_ALL`：清空本机 CAS/content_cache（不影响历史元数据）
* `PRUNE_TO_LIMITS`：按 4.9.7 的 LRU/容量策略执行一次 GC

返回：

```json
{ "ok": true }
```

---

#### 4.8.8.6 StatsQuery：Cache / Network（v1：主页图表）

`cb_query_cache_stats(handle, stats_query_json) -> stats_json`
`cb_query_net_stats(handle, stats_query_json) -> stats_json`

统一入参（示例）：

```json
{
  "start_ts_ms": 0,
  "end_ts_ms": 0,
  "bucket_sec": 10
}
```

约定：

* `start_ts_ms=0,end_ts_ms=0` 表示 Core 选择默认窗口（建议：最近 60 分钟）
* `bucket_sec` 为时间桶大小（建议支持 5/10/30/60）

Cache 返回（示例）：

```json
{
  "window": { "start_ts_ms": 123, "end_ts_ms": 456, "bucket_sec": 10 },
  "series": [
    { "ts_ms": 123, "cache_bytes": 1048576 },
    { "ts_ms": 133, "cache_bytes": 2097152 }
  ],
  "current_cache_bytes": 2097152
}
```

Network 返回（示例）：

```json
{
  "window": { "start_ts_ms": 123, "end_ts_ms": 456, "bucket_sec": 10 },
  "series": [
    { "ts_ms": 123, "bytes_sent": 12000, "bytes_recv": 8000 },
    { "ts_ms": 133, "bytes_sent": 0, "bytes_recv": 64000 }
  ]
}
```



---

### 4.8.9 Shell 侧最小使用流程（按这个写就能跑通）

> 本节是“可落地的实现级流程”。关键口径：
> - Core 负责：入库、去重、CAS、网络会话与传输、以及“缓存是否已就绪”的权威判断
> - Shell 负责：UI/交互触发点、系统剪贴板写入、以及在合适时机调用 Core 拉取正文

1. 调 `cb_init`（传 config + on_event 回调）
- 注意：回调可能不在 UI 线程；Shell 必须自行 marshal 到 UI 线程（见 4.5.2/并发模型）。

2. on_event 收到：
- `PEER_ONLINE/OFFLINE`：更新 UI
- `ITEM_META_ADDED`：把 meta 插入历史列表/主页 feed（本机与远端都统一处理）

3. 本机复制变化（系统剪贴板 → Core）：
- Shell 组 `ClipboardSnapshot` JSON（4.6.2）
- 根据 UI/设置决定 `share_mode=default|local_only|force`
- 调 `cb_ingest_local_copy`

4. 远端元数据到达（对端 `ITEM_META_ADDED`）时的 Shell 行为：
- **只更新 UI，不自动写系统剪贴板**
- 如需“收件箱式体验”（可选能力），由 Shell 决定是否对“文本且较小”的条目立即发起拉取：
  - 条件建议：`kind=text` 且 `size_bytes <= text_auto_prefetch_bytes`
  - 行为：Shell 调 `cb_ensure_content_cached(item_id)`，等待 `CONTENT_CACHED`
- 若不启用该体验：保持纯 Lazy Fetch，直到用户选中/粘贴时才拉取

5. 用户在 UI 上“选中某条元数据并准备粘贴/复制到系统剪贴板”（核心触发点）：
- 触发来源：主页条目点击、历史页条目点击、QuickPaste 小窗条目点击、或快捷键“粘贴上一条/选中条目”等
- Shell 调用 `cb_ensure_content_cached(item_id, ...) -> transfer_id`
- Shell 等待事件：
  - 成功：`CONTENT_CACHED { transfer_id, local_ref: LocalContentRef }`
  - 失败：`TRANSFER_FAILED { transfer_id, error }`（或等价错误事件）
- Shell 拿到 `LocalContentRef` 后写入系统剪贴板（规则见 4.6.4 与 §5.4）

6. 写入系统剪贴板成功后（可选）：
- Shell 可将该 item 标为“最近使用/置顶候选”
- v1 不要求自动模拟 Ctrl+V（未来能力可在 5.4/5.5 扩展）


---

### 4.8.10 约束（为了 v1 可控）

* v1 不要求把二进制跨 FFI 直接回传给 Shell：图片/文件都以 `local_path` 交付（更稳）
* v1 不做“跨语言 async await”：一律事件回调驱动（避免 C# 等待 Rust task）
* v1 不暴露内部锁/线程：Shell 不允许假设 Core 的线程数量与调度策略




## 4.9 存储与缓存（SQLite + CAS）

本章定义 Core 的**本地持久化与缓存**：SQLite（权威元数据 / 历史 / 策略）+ CAS（正文/文件内容）。
目标：做到 M0/M2 能闭环——写库、查历史、Lazy Fetch 命中/回源、并且可清理、可迁移、可并发。

> 口径继承自 4.6：
> - SQLite 使用 WAL；正文缓存为文件 CAS：`<cache>/blobs/sha256/xx/sha256`，DB 只记录 sha256、大小、present、last_access；清理由容量/TTL/历史上限触发
> - 约束：`items.sha256` 必须可作为 CAS key；`content_cache` 以 sha256 为主键；`history` 不存大字段
> - `UNIQUE(account_uid, item_id) ON CONFLICT IGNORE`
    > 语义：同一账号下，同一个 `item_id` 重复到达时只保留一条 history 记录（避免重放/重连导致历史膨胀）。
    > 如需“同 item 多次出现于历史”这种 UX，应该由 **生成新 item_id**（代表新的复制事件）实现，而不是复用老 item_id。
---

### 4.9.1 存储分层与“权威性”边界

- **SQLite = 权威层（Source of Truth）**
  - ItemMeta / 历史排序 / 设备资料 / 账号与认证记录 / 权限与策略。
  - “是否存在某条历史 / 某条 meta / 某条规则”以 DB 为准。
- **CAS = 缓存层（可丢弃、可重建）**
  - 仅存“可由 sha256 定位”的正文 bytes（text/image/file payload）。
  - CAS 丢了不影响历史列表；只会导致 Lazy Fetch 时需要回源拉取。

---

### 4.9.2 磁盘目录布局（跨平台统一口径）

Core 只需要 2 个根目录：`data_dir`（持久）与 `cache_dir`（可清空）。

推荐（实现上用 `directories` crate 获取）：
- `data_dir/`
  - `core.db`（SQLite 主库，WAL）
  - `core.db-wal` / `core.db-shm`（WAL 运行时文件）
- `cache_dir/`
  - `blobs/sha256/xx/<sha256>`（CAS：正文/文件内容）
  - `tmp/`（下载/写入 CAS 的临时文件，成功后 rename）
  - `download/`（可选：对“文件列表”提供落地目录，给 shell 选择最终保存位置前的暂存）

约定：
- CAS 写入必须“先写 tmp，再原子 rename”以保证 crash-safe。
- 任何时候都允许用户清空 cache_dir；Core 需要自愈（DB 仍可用，present=0 触发回源）。

---

### 4.9.3 SQLite 全局约定

- PRAGMA：
  - `journal_mode=WAL`
  - `synchronous=NORMAL`（v1 默认；后续可配置）
  - `foreign_keys=ON`
- 版本与迁移：
  - 使用 `PRAGMA user_version = <schema_version>` 管理迁移。
  - 迁移以“递增脚本”形式执行：`v1 -> v2 -> v3 ...`，每步必须幂等或可检测已执行。
- 时间戳：
  - 所有 `*_ts_ms` 为 Unix epoch 毫秒（i64）。
- ID：
  - `item_id / peer_device_id / account_uid`：v1 统一用 UUID 字符串（或 BLOB(16) 也行，但必须全库一致；不要混用）。

---

### 4.9.4 最小表结构（v1 可落地）

> 这里给出“实现 M0/M2/M3 必须”的最小字段集合。后续字段扩展必须向后兼容（新增列可为空/有默认）。

#### A) devices（设备资料）
- `peer_device_id` TEXT PRIMARY KEY
- `display_name` TEXT
- `last_seen_ts_ms` INTEGER NOT NULL

索引：
- `idx_devices_last_seen` on (`last_seen_ts_ms`)

#### B) items（权威元数据：ItemMeta 的落库）
- `item_id` TEXT PRIMARY KEY
- `kind` TEXT NOT NULL            -- text|image|file_list
- `owner_device_id` TEXT NOT NULL -- 来源设备（peer_device_id）
- `created_ts_ms` INTEGER NOT NULL
- `size_bytes` INTEGER NOT NULL
- `mime` TEXT NOT NULL
- `sha256_hex` TEXT NOT NULL      -- 64 hex lower
- `preview_json` TEXT             -- 小预览（可选；严禁放大字段）
- `expires_ts_ms` INTEGER         -- 可选：TTL

索引：
- `idx_items_created` on (`created_ts_ms`)
- `idx_items_sha256` on (`sha256_hex`)
- `idx_items_owner_created` on (`owner_device_id`, `created_ts_ms`)

约束建议：
- `sha256_hex` 必须可作为 CAS key

#### C) history（历史排序 + 过滤，不存大字段）
- `history_id` INTEGER PRIMARY KEY AUTOINCREMENT
- `account_uid` TEXT NOT NULL
- `item_id` TEXT NOT NULL
- `sort_ts_ms` INTEGER NOT NULL   -- v1 固定：用于 UI 排序，一律取 ItemMeta.created_ts_ms（本机复制则取 snapshot.ts_ms；若极端缺失才 fallback=接收时刻）
- `source_device_id` TEXT           -- 可选：来源 peer（用于显示“来自谁”）
- `is_deleted` INTEGER NOT NULL DEFAULT 0  -- 软删除（清理/隐藏）

索引：
- `idx_history_account_sort` on (`account_uid`, `sort_ts_ms` DESC)
- `idx_history_item` on (`item_id`)

排序规则（v1 固定）：
- UI 查询历史时排序：`ORDER BY sort_ts_ms DESC, history_id DESC`
  - `history_id` 仅用于同一毫秒内的稳定 tie-break（不参与跨设备一致性）
    约束建议：
- `history` 只负责排序与过滤，不重复存大字段

#### D) content_cache（CAS 存在性 + 访问时间）
- `sha256_hex` TEXT PRIMARY KEY
- `total_bytes` INTEGER NOT NULL
- `present` INTEGER NOT NULL      -- 0/1：CAS 文件是否“应当存在且已验证”
- `last_access_ts_ms` INTEGER NOT NULL
- `created_ts_ms` INTEGER NOT NULL

索引：
- `idx_cache_lru` on (`present`, `last_access_ts_ms`)
- `idx_cache_size` on (`present`, `total_bytes`)

约束建议：
- `content_cache` 以 sha256 为主键，支持去重与存在性检查

#### E) （v1 若要做账号/策略闭环）accounts / opaque_records / peer_rules / temporary_grants
这些表字段以“4.6.2 SQLite ↔ Core 结构对照表”为准（不在此重复写 SQL），本章主要约束它们的：
- 主键与作用域必须稳定（account_uid / peer_device_id / grant_id）
- 更新必须在事务内完成（尤其是 rule/grant 的增删改）

* aad = "cb:opaque:v1" + account_uid + role + record_version（不落库，按规则生成）
* Seal(kek_id, nonce=random, aad, plaintext=opaque_record_bytes) -> ciphertext
* 解密失败统一报 KEYSTORE_CRYPTO_FAIL / STORE_CORRUPTED（你已有错误模型的话就对齐到你那套）

---

### 4.9.5 关键写入流程（必须按事务实现）

#### 4.9.5.1 本机复制写入（Shell -> Core：ClipboardSnapshot）
目标：生成 item_id、落 items、落 history、落 content_cache、落 CAS（如需要），并对“重复内容”去重。

事务边界（建议：一个写事务）：
1. 解析 ClipboardSnapshot，生成 `item_id`、`created_ts_ms`。
2. 计算 sha256（text/image/file chunk）。
3. `INSERT OR IGNORE content_cache(sha256_hex, total_bytes, present, last_access_ts_ms, created_ts_ms)`
4. items：
- 若允许“同 sha256 多条不同 item_id”（推荐允许）：直接插入新 item。
5. history：
- 插入一条 history（sort_ts_ms = created_ts_ms 或 now）。
6. CAS：
- 若 `content_cache.present=0` 或本地文件不存在：写入 `cache_dir/tmp/<uuid>`，完成后 rename 到 `blobs/sha256/xx/<sha256>`，再把 present=1。

失败回滚：
- DB 事务回滚即可；CAS 写 tmp 不 rename 就不会污染。
- 若 CAS rename 成功但 DB 失败：启动时做一次 “CAS 扫描修复/或 present 校验”。

#### 4.9.5.2 收到远端 ItemMeta（网络 -> Core：ITEM_META）
目标：入库 items + history，但**不要求有正文**（Lazy Fetch）。

步骤：
1. upsert items（以 item_id 为主键；若已存在则忽略/更新非破坏字段）
2. 写 history（account_uid + sort_ts_ms）
3. upsert content_cache（present=0，last_access=now）——表示“我知道这个 sha256，但本地未必有 CAS”

---

### 4.9.6 Lazy Fetch：命中逻辑（读路径）

当 Shell 针对某条 ItemMeta 显式请求正文内容时：
1. 查 items 得到 `sha256_hex + mime + total_bytes`
2. 查 content_cache：
- `present=1` 且 CAS 文件存在：直接读本地 bytes（命中）
- 否则：走网络 `GET_ITEM_CONTENT / GET_FILE` 拉取（回源）
3. 回源成功后：
- 写入 CAS（tmp -> rename）
- `UPDATE content_cache SET present=1, last_access_ts_ms=now`
-
#### Lazy Fetch 的结果交付约束

Lazy Fetch 的执行结果，Core 仅通过事件形式向 Shell 交付 `LocalContentRef`。

* Core 不通过同步返回值直接暴露正文数据；
* Shell 必须等待对应的 `CONTENT_CACHED`（或等价）事件；
* Shell 后续所有剪贴板写入、文件导出行为，均以 `LocalContentRef` 为输入。

---

### 4.9.7 清理策略（v1 最小实现）

触发条件（任一满足即可触发一次清理任务）：
- 历史条数超过上限（M0 必须）
- cache_dir 下 CAS 总大小超过上限（M0 必须）
- items/history TTL 到期（可选，v1 可以先不做 expires_ts_ms）

#### 4.9.7.1 历史清理（History GC）
策略：
- 按 `history.account_uid + sort_ts_ms` 从旧到新删除（或软删除 is_deleted=1）
- 删除 history 不一定删除 items（因为 items 可能被多个 history 引用；v1 可简单：history 删除后，如果没有任何 history 引用该 item_id，则删除 items）

#### 4.9.7.2 CAS 清理（Cache GC）
策略（LRU）：
- 从 `content_cache` 中挑选 `present=1` 且 `last_access_ts_ms` 最旧的条目开始删文件，直到低于容量上限。
- 每删除一个 CAS 文件：`UPDATE content_cache SET present=0`
- 注意：即使 items/history 仍引用该 sha256，也允许删（因为 CAS 是缓存层，可回源）。

> 约束：`cb_cache_control(PRUNE_TO_LIMITS/CLEAR_ALL)` 必须复用本节清理实现；`cb_query_cache_stats` 的 `current_cache_bytes` 与时间序列必须与实际 CAS/content_cache 一致，作为 Shell 主页展示的权威数据源。

---

### 4.9.8 并发模型（Rust 实现建议）

- SQLite 连接：
  - 1 个“写连接”（串行写入，所有写操作通过队列发送给存储线程）
  - N 个“读连接”（只读查询可并发）
- 好处：
  - 避免多线程争用写锁导致抖动
  - 事务边界清晰（上面的写入流程不会被拆散）
- CAS I/O：
  - 允许在 async task 中写 tmp 文件
  - rename + DB 更新仍回到“写线程事务”保证一致性

---

### 4.9.9 与 DTO/协议的一致性检查点（防止同名不同义）

（本节与 4.6.9 保持一致，作为实现自检清单）
- `item_id`：协议 / Wire / DB(items) / FFI(DTO) 必须一致
- `sha256 + total_bytes + mime`：回源响应头与本地 CAS/DB 必须一致

### 4.9.10 存储与缓存内部接口契约（Repo / CAS / GC）

本节定义 Core 内部的“存储与缓存接口边界”，用于：
- 让 `clipboard/`、`transfer/`、`session/` 只依赖接口，不直接写 SQL/文件路径
- 限制耦合：DB schema 改动时，影响集中在 `store/` 与 `cas/`
- 为测试提供可替换实现（内存 store / 临时目录 cas）

> 本节是内部契约（非对外 API）。对外 API 仍以 4.5 为准。

---

#### 4.9.10.1 依赖方向（必须遵守）

- `clipboard/`、`transfer/`、`session/` → 只能依赖：
  - `store::repos::*`（Repo trait）
  - `cas::Cas`（CAS trait）
  - `policy::PolicyEngine`
- `store/` 可以依赖 `model::DbRow` 与 SQLite driver
- `cas/` 只能依赖文件系统与 `model` 中的轻量 DTO（sha256/size）

禁止：
- 业务模块（clipboard/transfer）直接引用 SQLite 连接/SQL 字符串
- FFI 直接访问 store/cas（FFI 只能调 4.5 的 api 入口）

---

#### 4.9.10.2 Repo trait（SQLite 的抽象）

> 下面是 v1 最小集合。实现可以拆分为多个 repo，也可以一个 struct 实现多个 trait，但接口必须覆盖这些语义。

##### A) ItemRepo（items 表）
- `upsert_item(meta: ItemMeta) -> ()`
- `get_item(item_id) -> Option<ItemMeta>`
- `get_item_by_sha(sha256) -> Option<ItemMeta>`（可选：用于去重/诊断）

##### B) HistoryRepo（history 表）
- `append_history(account_uid, item_id, sort_ts_ms, source_device_id?) -> ()`
- `list_history(account_uid, cursor?, limit, filters?) -> HistoryPage`
- `soft_delete_history(account_uid, item_id) -> ()`（可选）
- `prune_history(account_uid, keep_latest_n) -> PruneResult`

##### C) CacheIndexRepo（content_cache 表）
- `touch_cache(sha256, now_ms) -> ()`
- `get_cache_entry(sha256) -> Option<CacheEntry>`
- `mark_present(sha256, total_bytes, now_ms) -> ()`
- `mark_missing(sha256, now_ms) -> ()`
- `select_lru_candidates(bytes_to_free) -> Vec<CacheEntry>`

##### D) PeerRepo（devices 表等）
- `upsert_peer(peer: PeerDto) -> ()`
- `list_peers() -> Vec<PeerDto>`
- `update_last_seen(device_id, ts_ms) -> ()`

##### E) PolicyRepo（可选：若策略要持久化）
- `load_policy(account_uid) -> PolicyDto`
- `save_policy(account_uid, policy) -> ()`

---

#### 4.9.10.3 CAS trait（文件缓存的抽象）

CAS 以 sha256 为 key，提供“存在性、读取、写入、删除”的最小能力。

- `cas_path(sha256) -> PathBuf`（用于诊断/返回给 shell 的 local_path）
- `exists(sha256) -> bool`
- `open_read(sha256) -> ReadHandle`（可选：流式读取）
- `put_stream(sha256, total_bytes, reader) -> PutResult`
  - 必须实现：写入 tmp -> fsync（可选）-> rename 原子落地
- `remove(sha256) -> ()`
- `verify(sha256, expected_size?) -> bool`（可选：启动时/命中时校验）

约束：
- `put_stream` 不得把全部内容读入内存（尤其是 file）
- 失败必须不污染最终路径（只留 tmp）

---

#### 4.9.10.4 事务边界与一致性约定（实现者必须遵守）

v1 要求做到以下“足够一致”，避免历史和缓存状态对不上：

##### A) ingest_local_copy 的一致性
- DB：items/history/content_cache 的写入必须在同一个“写序列”中完成（建议一个事务）
- CAS：允许先写 CAS 再落 DB，但最终必须保证：
  - DB 若记录 present=1，则 CAS 文件必须存在
  - 若 CAS 写成功但 DB 事务失败：启动时应能自愈（present 校验/重建索引）

##### B) Lazy Fetch 的一致性
- 回源成功后必须按顺序：
  1) CAS 落地成功
  2) DB `mark_present` + `touch_cache`
  3) 才能发 `CONTENT_CACHED` 事件给 shell
- 回源失败不得写 present=1

---

#### 4.9.10.5 GC（清理）接口（可定时或按触发调用）

定义一个统一的清理入口，避免多个地方各写各的清理：

- `run_gc(reason: "HistoryLimit"|"CacheLimit"|"Startup"|"Manual") -> GcReport`

GcReport 建议包含：
- 释放的 bytes
- 删除的 history 条数
- 置 missing 的 sha256 数
- 耗时 ms

触发点（v1 最小）：
- ingest_local_copy 之后（若超过上限）
- Lazy Fetch 成功之后（若超过上限）
- Core 启动后（可选：轻量校验 present 与文件存在性）

---

#### 4.9.10.6 测试替身（为了 4.10 验收用例）

为了让 4.10 的用例可以“无网络/无真实磁盘”跑通，建议提供：
- `InMemoryStore`（实现上述 Repo trait，但用 HashMap）
- `TempDirCas`（写到临时目录）
- 这样 M0 的测试可以完全在 CI 里跑，不依赖真实环境


## 4.10 测试与验收用例（v1）

本章把 v1 的 M0~M3 里程碑转成“可验证的测试与验收用例”，用于：
- Core 开发期间作为回归标准（CI 可跑）
- Shell 集成时作为黑盒验收（只看事件与返回 JSON）
- 防止协议/Wire/存储演进导致功能悄悄退化

测试分三层：
1) 单元测试（proto 编解码、CAS 路径、错误码映射）
2) 组件测试（store/cas repo、GC、history 查询）
3) 集成测试（inproc peers：两端 Core + fake transport + 事件序列断言）

> 建议：所有测试都以“事件序列”作为核心断言（见 4.5.6），并且对 DB/CAS 做额外断言。

---

### 4.10.1 通用测试夹具（Test Harness）

建议提供统一的测试工具（位于 `cb_core/testsupport`）：
- `TestCore`：包一层 CoreHandle + 事件收集器（收集 on_event JSON）
- `FakeTransport`：inproc 连接（可模拟断线、延迟、丢包）
- `TempDirCas`：临时目录 CAS
- `InMemoryStore` 或 `TempDbStore`：内存/临时 SQLite

通用断言工具：
- `assert_event(type, predicate)`：按顺序匹配事件类型与 payload
- `assert_no_event(type, within_ms)`：用于“不应该发生”的场景
- `assert_db(query, expected)`：用于 schema 断言
- `assert_cas_present(sha256)` / `assert_cas_missing(sha256)`

---

### 4.10.2 M0：纯本地闭环（不联网）

#### 用例 M0-1：Text 快照写入 + 历史可查
**输入**
- 调 `ingest_local_copy(ClipboardSnapshot kind=text)`（4.6.2）

**期望**
- 返回 ok，得到 `item_id`
- 事件：`ITEM_META_ADDED`（本机也可以发，便于 UI 统一）
- DB 断言：
  - `items` 存在 `item_id`
  - `history` 新增一条（sort_ts_ms 合理）
  - `content_cache` 对应 sha256 present=1
- CAS 断言：
  - `<cache>/blobs/.../<sha256>` 文件存在，大小符合

#### 用例 M0-2：Image 快照写入 + CAS 去重
**输入**
- 连续两次注入同一张图片（bytes 相同）

**期望**
- DB：
  - `items` 有两条 item（item_id 不同）或允许你实现“去重到同 item”（二选一，但必须在文档中固定；v1 推荐：item_id 不同但 sha256 相同）
  - `content_cache` 只有 1 条 sha256（主键去重）
- CAS：
  - blob 文件只有 1 份（同 sha256）

#### 用例 M0-3：GC（缓存容量触发）
**输入**
- 设置极小 cache 上限（例如 1MB）
- 写入多条大内容，触发 `run_gc`

**期望**
- CAS：最旧 blob 被删除（LRU）
- DB：对应 `content_cache.present=0`
- 历史仍可列出（meta 不丢）

---

### 4.10.3 M1：网络闭环（发现 + 会话上线）

#### 用例 M1-1：Peer 上线/下线事件
**输入**
- 启动 CoreA/CoreB（同 account_tag）
- FakeTransport 让双方可连接

**期望**
- A 收到：`PEER_ONLINE(B)`
- B 收到：`PEER_ONLINE(A)`
- 断开 transport 后：
  - 双方收到 `PEER_OFFLINE` 或 `SessionStateChanged Online->Backoff`
- 断言：不会因为一次断线导致 Core 崩溃；会进入 backoff 并可重连（2.2.7 策略）

#### 用例 M1-2：账号不匹配（AUTH_ACCOUNT_TAG_MISMATCH）
**输入**
- CoreA 与 CoreB 使用不同 account_tag

**期望**
- 会话失败，返回/事件错误码：`AUTH_ACCOUNT_TAG_MISMATCH`
- `affects_session=true`：进入 Backoff
- 不得进入 Online，不得交换 meta

---

### 4.10.4 M2：元数据同步闭环（ITEM_META）

#### 用例 M2-1：A 复制 text，B 收到 ItemMeta 并入库
**输入**
- A：ingest_local_copy(text)
- A 在线广播 meta（内部自动做或显式触发）

**期望**
- B 收到事件：`ITEM_META_ADDED`（payload 包含 item_id/kind/sha256/preview）
- B 的 DB：
  - `items` 存在该 item_id（present=0 合理）
  - `history` 有记录
  - `content_cache` 存在该 sha256 且 present=0

#### 用例 M2-2：重复 meta 不应导致历史爆炸
**输入**
- 重放同一条 ITEM_META（相同 item_id）

**期望**
- DB：
  - items 不重复（主键约束）
  - history 行为必须固定：
    - 方案 A：允许再次 append（会导致重复历史）【不推荐】
    - 方案 B：按 (account_uid,item_id) 去重（推荐）
- v1 推荐在文档固定为：方案 B（避免 UI 重复）

---

### 4.10.5 M3：Lazy Fetch 正文闭环（Wire=B）

#### 用例 M3-1：Text Lazy Fetch 命中/回源
**准备**
- A/B 在线
- A 已有 text item，B 仅有 meta（present=0）

**输入**
- B：`ensure_content_cached(item_id, part=content)`

**期望事件序列（B）**
1) `TRANSFER_PROGRESS`（可选）
2) `CONTENT_CACHED { local_ref }`（必须）
- local_ref.kind=text 且 text_utf8 存在（或 local_path 指向文本文件，二选一但要固定）
3) DB/CAS 断言：
- `content_cache.present=1`
- blob 文件存在且 sha256 匹配

#### 用例 M3-2：Image Lazy Fetch（raw bytes）
**输入**
- B：ensure_content_cached(image item)

**期望**
- transfer 以 raw bytes 写入 CAS（不走 base64）
- local_ref.kind=image 且 local_path 指向图片文件
- 校验 total_bytes + sha256 一致（不一致必须失败）

#### 用例 M3-3：File Lazy Fetch（单文件一个 transfer）
**准备**
- A 发布 file_list meta（包含 files[]）

**输入**
- B 对其中一个 file_id 发起 `ensure_file_cached(item_id, file_id)`

**期望**
- B 接收 FILE_BEGIN + raw bytes，落盘到受控目录
- local_ref.kind=file 且 local_path 可被 shell 读取
- 取消/失败不会污染最终路径（只留 tmp）

#### 用例 M3-4：取消传输（CANCEL）
**输入**
- B 发起下载大文件，进行中调用 `cancel_transfer(transfer_id)`

**期望**
- 事件：`TRANSFER_CANCELLED`
- DB：content_cache.present 仍为 0（或保持原值）
- FS：最终路径不存在；tmp 可被清理

---

### 4.10.6 错误与鲁棒性用例（必须覆盖）

#### 用例 E-1：权限拒绝不影响在线（PERMISSION_DENIED）
**输入**
- 配置 policy 让 B 请求 A 的内容被拒绝

**期望**
- B 收到 `TRANSFER_FAILED code=PERMISSION_DENIED`
- Session 仍保持 Online（affects_session=false）

#### 用例 E-2：内容不存在（ITEM_NOT_FOUND）
**输入**
- B 请求一个不存在的 item_id

**期望**
- `TRANSFER_FAILED code=ITEM_NOT_FOUND`
- 不影响 Session

#### 用例 E-3：协议/版本不兼容（GEN_PROTOCOL_MISMATCH）
**输入**
- 让对端声明不支持 wire_rev / proto_major

**期望**
- 断开并进入 Backoff
- 报错可见（CORE_ERROR 或 reason）

---

### 4.10.7 CI 运行建议（非强制）

- 单元/组件测试：每次 push 必跑
- 集成测试（inproc peers）：至少在 PR 必跑
- Windows 平台：可加一个最小 smoke test（加载 DLL，cb_init/cb_shutdown 能跑通）



---

## 4.11 能力单一归属与架构门禁 `【目标态】`

本节解决一类不写在代码里的架构债：**同一个能力在多个地方各造一遍轮子**。这不是洁癖问题——每次复制都可能让两处实现慢慢分叉，而分叉在安全相关的判定上就是漏洞。

### 4.11.1 现状审计：同一能力有几份实现

以“算 SHA-256”为例（`grep` 实测）：

| # | 实现 | 位置 | 使用者 |
|---|---|---|---|
| 1 | `util::sha256_hex(&[u8])` | `util.rs:9` | `clipboard.rs`（ingest，3 处）、`session/actor.rs:2848`（证书指纹） |
| 2 | **私有** `fn sha256_file_hex(path)` | `session/actor.rs:2568` | finalize 校验（`actor.rs:4347`）、测试 |
| 3 | 内联 `Sha256::new()` 流式 | `cas.rs:1102` | CAS 自校验 |

三个问题叠加：②是“**私有 fn 承担公共能力**”，埋在全仓最大的 7.9k 行文件里，别的模块想用只能再抄；①与③**没有共享字节驱动序列**，是“同一文件两个实现算出不同 hash”这类 bug 的温床；`SHA256_HEX_LEN` 与 `validate_hash` 住在 `cas.rs`，但校验是**通用**需求（远端 `ItemMeta` 里的 sha 同样是不可信输入）。

**同类问题（同一审计方法的产出）**

| 能力 | 现状 | 证据 |
|---|---|---|
| 事件构造 | 26 处 `serde_json::json!`、20 处手写 `"type":"..."` 字面量，散在 `api.rs` / `session/actor.rs` / 测试 | `api.rs:1367/1635/1656/1695/1779/1856`、`actor.rs:658/2465/3208/…` |
| 错误码 | `"ITEM_TOO_LARGE"` **5 次**、`"AUTH_ACCOUNT_UID_MISMATCH"` **3 次** | `policy.rs:110/172`、`actor.rs:1472/4079/6357/3492/3497`、`fake_transport.rs:45` |
| 路径安全 | `validate_hash` 在 cas、`file_name()` 白名单在 cas、备份路径在 `api.rs:1057`、`canonicalize` 在 `cas.rs:471` | 三处各写一半，无统一入口 |
| 会话共享态 | 一个会话 **4 个** `Arc<Mutex<..>>`：`state`/`peer_id`/`peer_data_ports`/`load` | `session.rs:106/108/121`、`actor.rs:2651/2652/2697` |
| 退避 | 连接级在 `net.rs`、流级在 `actor.rs`，**共用同一个词** | 审查时无法区分语义 |
| 上限常量 | 散落 6 个文件，无单一出处 | 见 4.4.6 |

**造轮子的三个真实动因**（设计要消灭动因，而不只是禁止行为）：
1. 需要的能力在**下游**（依赖方向不允许反向引用）→ 只能复制；
2. 能力被写成**私有 fn** 或埋在 god-file 里 → 看不见，只能重写；
3. 没有“唯一出处”的约定 → 不知道该调谁。

### 4.11.2 能力分类与归属清单（唯一出处）

| 类 | 定义 | 实现形式 | 例子 |
|---|---|---|---|
| **A 纯计算** | 确定性、无状态、无 I/O、可任意并行 | 一个 `pub fn`（**不抽 trait**） | hash、hex、时间、路径安全、限额判定 |
| **B 资源** | 拥有句柄/连接/队列 | 唯一拥有执行体 + 命令面 | store、logs、事件队列、net |
| **C 决策** | 纯函数但**分叉即安全漏洞** | 唯一实现 + 枚举化输出 | 准入、限额、错误码、退避公式 |

| # | 能力 | 唯一归属 | 类 | 现状份数 |
|---|---|---|---:|
| 1 | SHA-256（内存/流式/文件） | `util/hash.rs` | A | **3** |
| 2 | hex 编解码 | `util/hash.rs` | A | 散落 |
| 3 | sha256 hex 校验 | `model/hash.rs::Sha256Hex`（newtype，构造即校验） | A | 1（在 cas） |
| 4 | SHA-512 / HMAC（OPAQUE 专属） | `session/handshake/opaque.rs` | A | 1（不外借） |
| 5 | 时间源 | `util/time.rs::now_ms()` | A | 基本 1 |
| 6 | 路径安全（join/穿越/白名单） | `util/path.rs` | A | **3 处各一半** |
| 7 | 上限/超时常量 | `proto/limits.rs` + `runtime/budget.rs` | A | 6 文件 |
| 8 | 限额判定 | `policy::decide()` | C | 1（外壳另有一份，应删） |
| 9 | 准入判定（出站/入站） | `session/admit.rs` | C | 2（散落 actor） |
| 10 | 连接退避 | `session/dial_policy.rs::ConnBackoff` | C | 1（须改名） |
| 11 | 流级自适应 | `session/transfer/plan.rs::StreamAdapt` | C | 1（须改名） |
| 12 | 错误码 | `api/error.rs::ErrorCode`（枚举） | C | **5+** |
| 13 | 事件构造 | `api/events.rs::CoreEvent`（枚举） | C | **20+** |
| 14 | SQLite 访问 | `store/` + `planes/store/` | B | 1（但 3 处共享 Mutex） |

**`util/hash.rs` 的接口形状（作为 A 类能力的模板）**

```rust
pub const SHA256_HEX_LEN: usize = 64;
pub fn sha256_hex(bytes: &[u8]) -> String;                          // 一次性
pub fn sha256_reader<R: std::io::Read>(r: &mut R) -> io::Result<(String, u64)>;  // 流式（唯一分块驱动）
pub fn sha256_file(p: &Path) -> io::Result<(String, u64)>;          // 内部只调 sha256_reader
pub fn is_sha256_hex(s: &str) -> bool;                              // 唯一校验入口
```

五条实现约束：①一次性与流式**共用同一段驱动**；②`hex::encode` **只允许出现在本文件**；③文件版返回 `(hex, bytes_read)`，让 finalize **一次遍历**同时得到 hash 与大小；④hash 模块**不做 I/O 策略**（进度/取消由调用方用 reader 包装注入），保持纯、可并行、可单测；⑤触发者白名单只有 3 个——ingest 管道、transfer finalize、cert fingerprint，**出现第 4 处即缺陷**。

**注意：单一归属 ≠ 抽 trait。** 对 A 类能力抽 trait 只增加间接层（与 4.11.3 否决 `Repo` trait 同一逻辑）；正确做法是“一个 `pub fn` + 机械门禁禁止第二份”。

### 4.11.3 已否决的架构备选（不得重新提出而不先推翻记录）

| 备选 | 业界做法 | 否决理由 |
|---|---|---|
| **Transactional Outbox** | DB 提交与事件发布必须原子，否则“DB 成功但通知失败 → 下游不知道” `[AWS](https://docs.aws.amazon.com/prescriptive-guidance/latest/cloud-design-patterns/transactional-outbox.html)` | Core 是**进程内库**，与外壳同生共死；崩溃窗口对两侧同时生效，重启后由 `instance_id` + 启动全量对齐兜底。加 outbox 表 + 发布游标 = 多一表多一循环，换不来可用性。只取其两个便宜果实：`instance_id` 与 `seq` 水位 |
| **uniffi 替换手写 C ABI** | uniffi 有原生 async 与生产级 Swift/Kotlin 生成 `[对比](https://github.com/weavefoundry/weaveffi/blob/5731932f1162a5876fdf1079f4b5fef9ae679ba2/docs/src/comparison.md)` | 我们要的正是“**一种 ABI + JSON envelope**”：三平台共享一份实现、契约可单测、外壳不必学 Rust 类型系统。uniffi 会把契约绑到它的类型系统并引入 build 复杂度，与“薄壳”目标相反。**但采纳 uniffi 的 Safety-First 验收标准**（见 4.8.4） |
| **插件/能力注册框架**（KDE Connect 的 plugin 模型） | 电池/通知/剪贴板各自是 plugin `[KDE Connect](https://github.com/kde/kdeconnect-kde)` | 当前只有一个域（剪贴板）。加 seam 属过度设计；扩域时再引入 |
| **`Repo` trait 抽象层** | 无文献支持“单一后端抽 trait” | 只有 SQLite 一个实现；`Transaction<'_>` 难以对象化。改为**物理拆分**：`impl Store` 分散到 `store/*.rs` 多个 `impl` 块 |
| **两段式启动 `cb_prepare`/`cb_start`** | 无 | 外壳已用“先出窗口 + 后台线程 init”解决；再拆一层是重复解决同一问题 |
| **第二个 CPU 线程池（rayon）** | 重 CPU 用 rayon 是主流 `[async-rust](https://raw.githubusercontent.com/AgriciDaniel/rustacean/refs/heads/main/research/04-async-rust.md)` | 先用信号量封并发。**升级触发条件**：哈希吞吐成瓶颈或阻塞池排队可见 |
| **句柄“泄漏 Box 换安全”** | — | 世代句柄表已能同时做到安全与不泄漏（4.8.4） |
| **`Plane` trait + `Box<dyn>` 注册表** | — | 只有 4 个实现、顺序固定；用具体字段 + 固定顺序函数即可，保留编译期检查 |
| **手写 `InMemoryStore`** | — | 用 SQLite `:memory:` + 同一份 DDL，零新代码且语义一致 |

### 4.11.4 机械门禁（架构即代码，不靠自觉）

“能力只有一个出处”这类约束必须有机器检查，否则会被逐步侵蚀——有团队 grep 了自己仓库里 10 条“这是唯一写入点”的声明，**9 条是假的** `[one-source-of-truth](https://raw.githubusercontent.com/margince/margince/f581ef30ce17272a70a21f1a475fea49930d55d5/docs/principles/one-source-of-truth.md)`。

**G1–G7：能力唯一性（`clippy.toml`）**

```toml
# 路径级禁用，豁免处必须自带 reason，编译期生效，零自定义脚本
disallowed-methods = [
  { path = "sha2::Sha256::new",          reason = "哈希只有 util/hash.rs 一个实现（4.11.2）" },
  { path = "std::time::SystemTime::now", reason = "时间只有 util/time.rs 一个来源" },
  { path = "serde_json::json",           reason = "事件只能由 api/events.rs 构造（4.5.6）" },
]
```

配套：`cb_core` 顶层 `#![deny(clippy::disallowed_methods, clippy::disallowed_types)]`，只在白名单位置 `#![allow(..., reason)]`。该机制在工业项目中已被用来强制“core 除 `src/native/` 外不许碰时钟/文件系统/环境变量/线程/网络” `[clippy.toml 实例](https://raw.githubusercontent.com/intigraph/seeds/main/clippy.toml)`。

**G8：分层与循环依赖**：用 `cargo-bylaw` 表达 4.3.2 的 L0–L3 方向与禁止项（ArchUnit 思路，支持模块/crate/外部 crate 约束与环检测）`[cargo-bylaw](https://github.com/danielgerlag/cargo-bylaw)`。

**G9：文件规模**：单文件 ≤600 行、单目录 ≤8 条目（烟雾报警，见 4.3.4）。
**本批已收敛为纯硬预算**：SIZE-cleanup 把 15 个超 600 行的文件全部拆到 ≤600（最大 `session/transfer/plan.rs` 596），并**删除 `arch.rs` 里的全部 file-line 豁免**。注入实验证明：把任一文件改到 601 行 → `cargo test -p cb_core --test arch` 立刻红（报“G9 是纯硬预算，没有登记豁免的通道”），恢复后逐字节一致。⇒ 现在**没有任何文件规模豁免可依赖**。

**G10：字面量残留**：事件类型串只许出现在 `api/events.rs`；错误码串只许出现在 `api/error.rs`；路径校验调用只许出现在 `util/path.rs` 的调用者白名单内（G1–G7 未覆盖的部分用同一 `clippy.toml` 补齐）。

**落地顺序**：G1–G8 属于同一个 CI 变更（`ci-config` 作业内联调用），不得拆成多轮——否则中间状态会长期红。

### 4.11.5 外部依据索引

写 ADR/评审时直接引用，不必再论证一遍。

| 主题 | 出处 |
|---|---|
| SQLite 单写者 actor | [ADR-0013 Single-Write-Owner Actor](https://github.com/Dicklesworthstone/eidetic_engine_cli/blob/b9c283a11fc9cc3b896dec5ede4848f93394b4a3/docs/adr/0013-single-write-owner-actor.md) |
| WAL + 单写连接 + busy_timeout | [SQLite 锁冲突设计记录](https://raw.githubusercontent.com/langoai/lango/refs/heads/main/openspec/changes/archive/2026-02-18-fix-sqlite-db-locking/design.md) |
| 事件分级背压（关键事件 fail-closed） | [issue #668](https://github.com/Unjuno/agent-interface/issues/668)、[ADR-0007 丢弃策略](https://raw.githubusercontent.com/hollis-labs/tether/refs/tags/v0.6.0/docs/adr/0007-event-bus-drop-policy.md) |
| 有界通道死锁（禁止循环内 `.send().await`） | [freenet channel-safety](https://raw.githubusercontent.com/freenet/freenet-core/deba3bc3dc7102ebf010677727534b678ec5ded4/.claude/rules/channel-safety.md) |
| 取消安全 I/O | [Cancellation-Safe IO](https://raw.githubusercontent.com/AgriciDaniel/rustacean/refs/heads/main/wiki/patterns/Cancellation-Safe%20IO.md)、[tokio-cancel-guard](https://crates.io/crates/tokio-cancel-guard/0.1.0) |
| 结构化并发与关闭 | [TaskTracker](https://docs.rs/async-task-tracker/latest/async_task_tracker/struct.TaskTracker.html)、[Supervisor 示例](https://docs.rs/rustrade-supervisor/latest/rustrade_supervisor/supervisor/struct.Supervisor.html) |
| 分阶段 graceful shutdown | [graceful-shutdown skill](https://raw.githubusercontent.com/Amey-Thakur/AI-SKILLS/main/skills/backend/graceful-shutdown/SKILL.md)、[AISIX](https://docs.api7.ai/ai-gateway/dev/deployment/graceful-shutdown) |
| `shutdown_timeout` 与阻塞池 | [tokio Runtime](https://docs.rs/tokio/latest/tokio/runtime/struct.Runtime.html#method.shutdown_timeout) |
| 阻塞 I/O 与重 CPU 的归置 | [async-rust pitfalls](https://raw.githubusercontent.com/AgriciDaniel/rustacean/refs/heads/main/research/04-async-rust.md)、[spawn_blocking](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html) |
| FFI panic 边界 | [catch_unwind](https://doc.rust-lang.org/std/panic/fn.catch_unwind.html)、[Nomicon: FFI and panics](https://android.googlesource.com/toolchain/rustc/+/ff3f07ae99a30006dd85b9d73084edd9355c9db6%5E%21/src/doc/nomicon) |
| 世代句柄 / FFI 安全 | [generational handles](https://docs.rs/goud-engine-core/0.0.828/goud_engine/core/handle/)、[safer_cffi](https://docs.rs/safer_cffi/0.2.0/src/safer_cffi/lib.rs.html)、[uniffi Safety First](https://github.com/mozilla/uniffi-rs/blob/39baae76c21fc47603f890d702072254592f7dd8/docs/manual/src/internals/design_principles.md) |
| FFI 绑定层选型 | [weaveffi 对比](https://github.com/weavefoundry/weaveffi/blob/5731932f1162a5876fdf1079f4b5fef9ae679ba2/docs/src/comparison.md) |
| 回调线程与 marshal | [LiveKit EventThreadingModel](https://github.com/livekit/client-sdk-unity/blob/5740a5b0e37ebef207580d6bb622aae6e70c7c46/EventThreadingModel.md) |
| 事件游标 / 有界重放 | [CursorStore](https://pub.dev/documentation/bluesky/2.15.6/firehose/CursorStore-class.html)、[holon #2648](https://github.com/holon-run/holon/issues/2648) |
| epoch/水位单调性 | [agentmux SPEC](https://raw.githubusercontent.com/agentmuxai/agentmux/f12d2e650f3c3c555c3fd01da79f9df29b8de980/docs/specs/SPEC_TAB_WINDOW_RENDER_ARCHITECTURE_2026_08_31.md) |
| 退避抖动与熔断 | [RATIS-2408](https://issues.apache.org/jira/browse/RATIS-2408)、[ractor-supervisor](https://crates.io/crates/ractor-supervisor/0.1.3)、[asupersync supervision](https://docs.rs/asupersync/0.2.9/src/asupersync/supervision.rs.html) |
| 单一真源与边界 | [one-source-of-truth](https://raw.githubusercontent.com/margince/margince/f581ef30ce17272a70a21f1a475fea49930d55d5/docs/principles/one-source-of-truth.md) |
| god object 与拆分 | [NO-GOD-OBJECTS](https://github.com/chadbyte/clay/blob/59c03244ebc00124dce64bbc1cf4760674191384/docs/guides/NO-GOD-OBJECTS.md)、[separate-responsibilities](https://github.com/mcclowes/skills/blob/94ca07aef1bcf2586091d8f588dd082b907d16dd/skills/separate-responsibilities/SKILL.md) |
| 架构规则机器化 | [clippy.toml disallowed-*](https://raw.githubusercontent.com/intigraph/seeds/main/clippy.toml)、[cargo-bylaw](https://github.com/danielgerlag/cargo-bylaw) |
| 域内先例 | [KDE Connect 核心架构](https://github.com/kde/kdeconnect-kde)、[LocalSend/SyncClipboard/ClipCascade 对比](https://www.pistack.xyz/posts/2026-10-18-clipboard-sync-clipcascade-syncclipboard-localsend/) |

### 4.11.6 实现状态与验证证据（目标态首批落地）

> 本节记录 §4.0–§4.11 的**首批落地**实测证据与剩余偏差。标 **✔** 的均可用给出的命令复现；标 **偏差** 的必须写 owner 与销账条件，不允许停留在口头。

#### A. 硬门禁（全绿，可复现）

| 命令 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | EXIT 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | EXIT 0 |
| `cargo test --workspace --locked` | **22 个测试二进制，0 失败**（**583 passed / 0 failed / 23 ignored**）；`cb_core` lib 454 passed / 0 failed / 14 ignored（另 9 条 ignored 在各集成测试二进制里） |
| `cargo test -p cb_core --test arch` | **23 断言**通过（加固轮后：G1–G11 + H5 三连） |
| `pwsh -NoProfile -File scripts/verify-headers.ps1` | 三份头文件 **12748 B / SHA256 `0545E86D…`** 逐字一致；声明集 == 导出集 == **35 符号** |
| Windows 外壳 `dotnet build`（Core + 主应用） | 0 警告 0 错误 |

#### B. 门禁自身的有效性（防止"规则写了但不生效"）

- **注入实验**：临时移除 `cb_core/src/util/hash.rs` 顶部白名单 `#![allow(clippy::disallowed_methods, clippy::disallowed_types)]` → `cargo clippy -p cb_core -- -D clippy::disallowed_methods` 立即报 `use of a disallowed type 'sha2::Sha256'`；恢复后文件 SHA256 一致、退出码 0。⇒ §4.11.2 #1「哈希唯一实现」的门禁**真的会红**，不是装饰。
- 结论：**架构规则必须可被违反时才可被信任**；后续任何新增 lint 条目都应附一次这样的注入记录。

#### C. 实现期对目标态的三处修正（以本节为准）

1. **增量游标（v6 修正）**：`after_seq` 的水位是**变更序号 `change_seq`**（append-only `history_changes` 表，`AUTOINCREMENT` 单调不复用），**不是** `history.history_id`。早期版本用 `history_id`（插入序）时，**删除不会给行分配新序号**，所以旧条目的删除（无论软删还是保留策略硬删）对增量消费者永久不可见——现已修正。首拉（`after_seq = None / Some(0)`）的 `next_seq` 取该账号 `MAX(change_seq)`。详见 §4.5.6「双游标契约」。
   - **这不是被否决的 Transactional Outbox**（§4.11.3）：该表**没有发布者、没有投递游标/ack/重试状态**，只是查询侧 `pull` 的变更日志；被否决的是"事件发布原子性"那套 outbox，二者不同。
   - **有界契约**：变更日志按 TTL 裁剪（默认 7 天，`CB_CHANGE_LOG_TTL_MS` 可覆盖），**只保证窗口内的变更可被发现**；滞后超过窗口的消费者必须全量对账。
2. **事件 `seq` 与查询水位不同源**：事件 `seq` 是 `EventSink` 计数器，**只作"有新数据"的唤醒信号**；外壳必须用查询返回的 `next_seq` 作为下一次 `after_seq`。拿 `event_seq` 当游标会漏/重数据。理由：同源意味着事件泵要读 DB 自增，违反 §4.3.2 分层。
3. ~~硬删除不可被增量发现~~ **已修正（v6）**：插入、用户软删、`keep_latest` 软删、保留策略硬删**都在同一事务内**追加 `history_changes` 记录，因此 `deleted` 能报出**已不在 `history` 里**的 item_id。增量方向返回的 `deleted` 允许包含 `history` 中已消失的条目——这正是变更日志存在的目的。**唯一限制是上面的 TTL 窗口**。

#### D. 已知偏差（必须销账）

| # | 偏差 | 现状 | 销账条件 |
|---|---|---|---|
| D1 | ~~I5 `TaskTracker` 统一托管~~ **已销账** | `cb_core/src` 的裸 `tokio::spawn(` **14 → 0**；`CoreTasks` 三级传递（`Inner` → `NetManager` → `SessionActor`）；会话退出 `close` + 有界 3s `wait`；关闭阶段 4 显式 `close_and_wait_bounded`（5ms 粒度轮询 `len()` 归零，超时不 panic 不死等） | 已完成：`arch.rs::i5_no_raw_tokio_spawn_in_src` **硬断言无豁免**（17 → 19 断言）。测试 harness 的 5 处非 detached 任务由 `i5b_probe_harness_spawn_is_pinned` 锁死不得增长 |
| D2 | **Android 外壳未编译验证** | 代码完成 + 4 条静态门禁绿；构建需 JDK 21 与 Gradle 依赖联网下载，本批未执行 | 下批在具备网络与 JDK 21 的环境跑 `:app:compileDebugJavaWithJavac` |
| D3 | ~~ring 版哈希第二实现~~ **已销账** | `recv.rs` 的 ring 版 `sha256_file_hex` 已删除（33 行），2 个调用点改调 `util::hash::sha256_file`（返回 `(hex, bytes_read)`，调用点适配 `bytes_read`）；`clippy.toml` 新增 `ring::digest::Context::new` 条目堵住同类漏网（`sha2::` 条目跨 crate 抓不到） | 已完成：`grep -rn 'ring::digest' cb_core/src` = **0**；`clippy.toml` 现 4 条 disallow |
| D4 | ~~`api` 直连 rusqlite~~ **已销账** | `sqlite_vacuum_into`/`sqlite_count` 下沉到 `store/wal.rs`（`Store::vacuum_into` / `Store::count_table_rows` + 连接级版本供 logs.db 复用）；`api` 侧改经 `run_write` 与连接级 helper，两个自由函数删除 | 已完成：生产 `api/**` 代码行 `rusqlite` = **0**。**注意**：`arch.rs` 的 2 条 rusqlite 豁免是**测试代码**豁免（`api/tests`、`testsupport`），不可删 |
| D5 | ~~3 条回归测试 `#[ignore]`~~ **已销账** | ①`STORE_BUSY` 快速失败恢复（`StoreError::Busy` + `try_call_blocking` + `probe_store_try_write` 钩子），队列满返回可重试 `STORE_BUSY` 而非阻塞；②关闭阶段 deadline 用 `t41` 的 `__test_block_shutdown_phase` 钩子启用，隔离到独立二进制 `shutdown_timeout.rs`（进程级静态钩子不能同进程并行）；③传输中取消用最小钩子 `Core::__test_transfer_finish` 启用 | 已完成：`cb_core/tests` 的 `#[ignore]` **9 → 6**；三条断言**未放宽**（`overrun_ms >= 1` 那条改为 `overrun_ms < 60_000` + `detail` 非空，因为 0 是毫秒取整的合法值，原断言把时钟粒度当契约） |
| D6 | **测试钩子在公开面** | 钩子面 5 → **7**（`probe_store_write` / `probe_store_try_write` / `probe_cas` / `probe_event_sink` / `__test_transfer_finish` / `__test_block_shutdown_phase` / `is_shutdown`），全部 `#[doc(hidden)]`、不进 FFI | `arch.rs::l3_test_hook_surface_only_shrinks` 锁成只减（基准已随用途上调并注明），到期 2027-03-31；终态应改 `cfg(test)` 或 feature gate |

#### E. 实现期验证过的三条工程纪律（写进流程，不靠记性）

1. **任务粒度必须匹配单个执行者的上下文预算**：跨 6 文件 / 20+ 处的改造必须拆成"每步可独立编译"的多步。本项目有 4 个任务因粒度过大而接力 3–4 次。
2. **任务契约的 `inScope` 必须覆盖全部产物**：目录化拆分（`net.rs → net/`、`cas.rs → content/`、`session.rs → session/`）会把产物放到原声明之外，导致完成时被判 `undeclared`。派单前用符号 grep（如 `grep -rn 'fn outbound_share_allowed' cb_core/src`）校准真实位置。
3. **"完成"必须包含编译验证**：`rustfmt --check` 不能替代 `cargo check`。曾有一次交付"格式全绿但编译不过"，由后续任务兜底才发现；`t33` 的最终验收证据来自 `t19` 的 `cargo check --workspace --all-targets`。

### 4.11.7 加固轮：修掉"门禁看不见"的五类洞

> §4.11.4 的门禁能抓的是**结构**（分层、行长、能力唯一出处、spawn 归属）。本节记录另一类问题：**门禁结构上看不见、但会真实咬人**的五处，以及修它们的方式。核心原则不变——**改 API 形状优先于加守卫，外部工具优先于改代码，门禁驱动优先于一次性大改**。

#### A. 单写者不再是"无超时的全局串行点"

- **问题**：`cb-store` 命令面原为 `blocking_send` + `blocking_recv`，**无任何 deadline**；全仓 54 处 `run_write`，任一闭包卡住 → 256 深队列填满 → 所有写者无限阻塞（FFI 同步命令会冻住外壳）。
- **做法**：`planes/store/port.rs` 引入 **三类过载策略**（参照 actor 框架的 Block / TryBusy / Drop 与 SQLite 的 `busy_timeout` + 单写者队列）：
  | 类别 | 发送 | 满/超时 | 典型调用 |
  |---|---|---|---|
  | 可靠写 | 有界等容量 | `Timeout`（`QUERY_TIMEOUT`，可重试） | ingest 落库、policy、删除 |
  | 可重试/观察 | `try_send` | `Busy`（`STORE_BUSY`，可重试） | reconcile、列表、health |
  | 可丢/维护 | 满即丢 + 计数 | — | 幂等对账（下一轮重做） |
- `run_write` **签名不变**（54 处调用点零改动），deadline 常量放 `runtime/budget.rs`（`CB_STORE_CALL_DEADLINE_MS`，0 = 排障无界）。
- **注意**：tokio 的 `Sender::blocking_send` **没有超时入口**，故可靠写用有界 `try_send` 等待实现；`blocking_send` 仅留给 Shutdown/排障（理由写在 `port.rs` 模块文档）。

#### B. init 失败不再泄漏执行体线程

- **问题**：`Core::init` 在 log-writer / store 线程已启动后 `panic!`，panic 被 FFI `catch_unwind` 接住，**但线程仍活着**；用户修好权限重试会再泄漏一轮。
- **做法**：`Core::try_init -> Result<Core, InitError>`，每成功一步登记一个回滚动作，失败时**逆序执行**——**直接复用 §4.4.9 的 `ShutdownAction` 引擎**（抽出 `run_one` / 新增 `run_rollback`），一套机制两个用途。`cb_init` 失败映射为既有 `INTERNAL_ERROR`（`message` 含失败步骤与回滚摘要），**不新增错误码**。
- 测试（此前 0 覆盖）：不可写 `data_dir` → `Err` 而非 panic；连续失败 3 次后第 4 次成功且 `remove_dir_all` 可用（Windows 上证明无残留句柄）；失败后事件泵不再回调。

#### C. async/阻塞边界从"约定"变成"门禁"

- **问题**：`run_write` 是阻塞 API，在 async 任务里调用**不会报错**，只是静默阻塞一个 tokio worker。类型令牌方案（`BlockingCtx`）被判定为过度设计（54 处签名全改）。
- **做法**：①**改 API 形状**——`run_write_async`（`send().await` + `timeout`，与阻塞版共用一份 deadline 预算），6 处真实 async 调用点迁移；②**G11 启发式门禁**——扫 `src` 的 `async fn` 直接函数体，命中 `run_write(` / `run_write_retryable(` / `run_write_droppable(` / `call_blocking(` / `blocking_send(` 即红；注释明确"文本启发式，不是类型证明"；豁免须带 reason + owner，且**登记未命中也失败**（防豁免腐烂）。注入验证：把 `sync_pending_entry` 改回同步 `run_write` → G11 红，恢复后绿。
- **后续**：`cargo-perf`（内置 `async-block-in-async` 规则、认语法树）可在 CI 允许安装第三方子命令时替换/并行 G11。

#### D. 主链路第一次有了端到端证据

- **问题**：整轮重构后，"A 复制 → B 出现"**从未被自动化验证**；所有证据是结构正确与单元正确。
- **做法**：`cb_core/tests/two_peer_sync.rs` —— 两个 `TestCore` + `FakeTransport::connect_pair`，**控制面字节走生产编解码器** `CBFrameCodec`（不是 JSON 假帧）。覆盖：双向同步、同帧重放幂等、`PEER_OFFLINE` → 断线期 `Disconnected` → 重连重传、半帧重组。
- `cb_core/tests/transfer_state_model.rs` + `cb_core/src/session/transfer/tests/state_model.rs`：7×7 全矩阵（12 允许 / 37 拒绝）、6 线程撞车只一条生效、7^4=2401 序列 walk。
- **已知接缝**：`Core::__test_transfer_finish` 恒按 `Planned` 登记，故 `committed` 在该钩子上不可达（§4.4.10 只允许 `Finalizing → Committed`）；成功路径由单元层满覆盖，并用 `committed_cannot_win_through_the_public_hook` 把边界钉住。**不给钩子加"跳过状态机"的捷径**。

#### E. `Inner` 的耦合从"无人管"变成"门禁管"

- **问题**：`api/mod.rs` 从 3050 行拆到 379 行，但 `Inner` 仍是 **23 个 `pub(crate)` 字段**、**143 处**字段直访——文件拆了，耦合没拆。
- **做法（顺序不可颠倒）**：①**字段全部私有**（`pub struct Inner` 体内 `pub(crate)` 归零），143 处直访改为 **19 个窄访问器**；**8 个零外部访问的字段私有且不给访问器**（"没有全字段 getter"的硬证据）；②**门禁**：能力白名单扩到 **`api/**`**，用 **能力组集合**（不是计数——计数会被"删 store 换 net"绕过）做 freeze 基线（只许收紧），未登记文件从 **0 组**起算；`impl Inner` 只许出现在 `inner.rs` + `diagnostics.rs`（否则"把方法搬出去"是暗道）；`InnerInit` 组装 DTO 只许在 `inner.rs` + `lifecycle.rs`；字段数基线 23（只减不增）。③注入实验：`queries.rs` 多碰一组 → 红；`maintenance.rs` 碰 `net` → 红。
- **本轮不拆**：`api/mod.rs`(7 组) / `ingest.rs`(6) / `commands.rs`(6) / `queries.rs`(5) —— 已作为下一轮候选写入白名单注释。

#### F. 本轮后的门禁总数与仍存的已知项

- **架构断言：19 → 23**（新增 G11 async/阻塞启发式、能力白名单、`impl Inner` 位置、`InnerInit` 位置等）。
- **已闭环项**（本轮收尾时补掉）：
  1. ~~FFI 的 `after_seq` 未接线（非 0 返回 `PROTOCOL_MISMATCH`）~~ **已闭环**：`cb_list_history` / `cb_list_peers` 直接走 `Core::list_history_page` / `list_peers_page`；`reject_after_seq` 占位删除。
  2. ~~`health` 的 `queues.store_cmd` / `dropped.store` 投影延后~~ **已闭环**：`Inner::health()` 现填 `Some(store.queue_depth())` 与 `dropped_commands()`（真执行体 + 生产容量 256 的满队列测试断言 `dropped.store > 0`、排空后 `store_cmd == 0` 而非 null）。
  3. ~~历史页只能看最新一页（`after_seq` 只能向前）~~ **已闭环**：改为**双向 keyset**（`before_seq`/`prev_seq`），见 §4.5.6「双游标契约」；外壳 3 条分页 MSTest 覆盖连续翻页无重复。

- 仍存的已知项（都不影响当前行为，但需后续批次处理）：
  1. **8 处** async fn 仍在 `spawn_blocking` 内调具名阻塞命令（`tofu_pin` / `get_peer_rule` / `get_item_mime` / `mark_cache_missing`）与只读池查询——彻底消除需给这些命令补 `_async`（不在 G11 needle 集内）。
  2. `cargo-perf` 未接入 CI（需允许网络安装）。
  3. `Inner` 仍有 `test_transfer_registry` 一个测试专用字段（不可 `cfg(test)`，因集成测试经公开钩子访问；已私有+具名方法）。
  4. `cb_list_history` 的过滤字段（`kind` / `device_id` / `from_ms` / `to_ms`）头文件已声明但 **FFI 尚未实现**（A1 之前即如此，非本轮引入）。
  5. **网络端点死亡后不自动重建 Transport**：driver 丢失时本轮是 fail-fast + 可见降级（`EndpointLiveness` → 退出并记原因），恢复网络需重启 Core；自动重绑定/重发现/重连会话属单独特性（见 §4.11.9 D）。

### 4.11.8 性能基线与三处优化（v6 实测）

> 全部数据来自 `--release` 探针，**同一机器、同一会话、交错 A/B**。判据优先 **p50**——`mean` 会被离群值带偏（本会话见过单次 217ms）。

#### A. 基线（优化前）

| 场景 | n | p50 | p95 | p99 |
|---|---:|---:|---:|---:|
| `Core::init`（空目录，网络关） | 3 | 50.8 ms | 64.7 | 64.7 |
| `list_history_metas` limit=100 @100 行（内部探针，非 FFI 路径） | 100 | 267 µs | 346 | 371 |
| `list_history_metas` limit=100 @**1000 行** | 100 | 286 µs | 376 | 416 |
| **`list_history_page` @100 行（FFI 实际走的路径）** | 100 | **890 µs** | — | — |
| **`list_history_page` @1000 行** | 100 | **858 µs** | — | — |
| **ingest 文本 120 B**（用户可见路径） | 200 | **3.01 ms** | 3.62 | 4.12 |
| ingest 文本 64 KiB | 50 | 4.56 ms | 16.1 | 34.0 |
| `run_gc`（1000 行 / 288 blob） | 50 | 1000 µs | 1051 | 1114 |
| CAS 写 1 MiB（含 sha256） | 10 | 1.93 ms | 2.20 | 2.20 |
| CAS 读 1 MiB | 10 | 4.45 ms | 6.58 | 6.58 |
| 空闲 CPU（网络关 / 网络开，5s 窗口） | — | **0.94 % / 1.56 % 单核** | | |
| 磁盘占用（1000 条 + blobs + WAL） | — | 37.7 MiB | | |

> **注意两个方法别混**：`list_history_metas` 一直是单条 JOIN；**N+1 在 `list_history_page`**（FFI 与外壳实际走的那个）。早期探针只测了前者，所以"从 100 行到 1000 行只涨 7%"的结论只对前者成立——后者的页成本原本**随账号总行数线性上涨**（见优化 3）。

#### B. 优化 1：`AfterIngest` GC 按时间节流

- **问题**：`run_gc("AfterIngest")` 每次 ingest 都跑（实测 1000µs），占小文本复制路径 ~31%。节流状态放 `CoreRuntime`（**不是** `Inner`——H5 字段基线 23 锁死），`compare_exchange_weak` 抢窗口保证并发下只有一个线程跑 GC。
- **常量**：`GC_AFTER_INGEST_MIN_INTERVAL_MS`（默认 1000，`CB_GC_AFTER_INGEST_MIN_INTERVAL_MS` 覆盖，**0 = 旧行为**）。
- **不受节流**：`cb_run_gc("Manual"/"CacheLimit"/"HistoryLimit")` 与维护 tick。
- **效果**：120 B p50 **3.01 → 2.01 ms**；分阶段探针里 `gc` 段全程 ≈0。

#### C. 优化 2：`apply` 合并两次 store 写往返

- **问题**：`apply` 占 ingest 97%，其中 `apply·db ≈ 987µs` 是**两次**单写者往返。
- **做法**：`insert_meta_and_history_with_cache` —— 同一事务：cache 行 `INSERT OR IGNORE` → items → history → 变更日志（§4.11.7 A）→ 读旧 `present` → 结算 cache 行。present/durable 与 touch 的 SQL 抽成单一出处，避免 SET 语义漂移。
- **效果（交错 A/B，各 4 轮，逐轮 after 全优）**：120 B `apply·db` **952 → 641 µs（−33%）**、64 KiB **1073 → 620 µs（−42%）**；total p50 2142 → 1974、2371 → **1926 µs**。

#### D. 优化 3：`list_history_page` 去 N+1 + 计划提示

- **问题**：`assemble_history_page` 每行调一次 `query_item_meta_by_id`（limit=100 → 100 次子查询）。
- **做法**：三条方向各一条 JOIN 带回整页 `ItemMeta`——`history` **LEFT JOIN** `items`/`content_cache`；增量方向 `history_changes` LEFT JOIN `history` 再 LEFT JOIN 两者。`LEFT JOIN` 是**必须**的：历史行还在、item 已被硬删时 meta 列为 NULL（归入 `deleted`），`INNER JOIN` 会**静默少一行**。
- **另一个隐藏成本**：不加 `NOT INDEXED` 时 SQLite 选 `idx_history_account_sort(account_uid)` + `USE TEMP B-TREE FOR ORDER BY`，**先 JOIN 出该账号全部历史行再排序再 LIMIT** → 页成本随总行数线性上涨。加提示后计划变成 `history_id` 主键倒序范围扫描，账号过滤在 JOIN 前生效，只访问本页 101 行。
- **效果（交错 A/B，各 4 轮，p50 中位数）**：

| 方向 | @100 行 | @1000 行 |
|---|---|---|
| 首拉 | 888 → **298 µs（3.0×）** | 858 → **201 µs（4.3×）** |
| 浏览（`before_seq`） | 890 → **279 µs（3.2×）** | 864 → **201 µs（4.3×）** |
| 增量（`after_seq`） | 883 → **270 µs（3.3×）** | 789 → **217 µs（3.6×）** |

**关键点**：@1000 行比 @100 行**还快**，说明页成本已经与账号总行数解耦——这才是这条改动的真正价值，不只是"少 100 次子查询"。

#### E. 尾延迟归因（结论：不是我们的代码路径）

分阶段探针（`dispatch_wait / plan / apply(db,cas) / gc / emit`）证明：

- 串行路径 `dispatch_wait` p99 ≤ **62 µs** → **CPU 槽位排队不是根因**；
- 尾部样本最大段几乎全是 `apply·db`（`cb-store` 写线程往返），但同一时刻队列中 job 的 `dispatch_wait` 也同步涨到同量级 → **同一次停顿被记到两段**，说明是**整进程偶发停顿**（写回 / AV / 调度），不是某段代码慢；
- `CB_FSYNC_POLICY=never` 对照：各段 p50 与尾巴幅度**无变化** → **与 fsync 无关**；
- burst 并发（8×25 抢 4 槽）：`dispatch_wait` 升到 ~50%，p50 放大 2.6× → 槽位是**放大器**而非根因。

**结构性解法已落地**：`cb_ingest_local_copy` 从同步桥改为**投递式**（§4.8.7 原本的承诺），调用线程不再吃这段停顿——现在契约、Core、外壳三方一致，同时修掉外壳 `IngestAck.RequestId` 恒 null 的 bug。

#### F. 已裁决不做的项（防重新提议）

| 候选 | 裁决 | 理由 |
|---|---|---|
| 去掉 CAS 写后 `blob_exists` 复核 | **否** | 省一次 stat（~5%），丢 AV 隔离护栏 |
| 小文本免 tmp+rename | **否** | 破坏原子写；剪贴板最容易被并发读 |
| CAS 塞进单写者闭包以保持失败顺序 | **否** | 文件 IO 占单写者，违反 §4.4.2；孤儿 blob 有两条兜底且内容寻址可复用 |
| 降 fsync 阈值 | **否** | 实测收益 ≈0（见 D）；且不改变 64 KiB 路径 |
| 小文本内联进 DB（省 ~50%） | **待专门设计** | 动「内容统一住 CAS」不变量（去重/GC/导出/对端拉取/备份均依赖） |

**测量方法学**（防止再犯）：按常规"改前 N 轮 / 改后 N 轮"测会得出误导结论（会话中期有 ±8% 漂移）；正确做法是保存两份 release 二进制、**同会话交错 A/B**、逐轮对比取中位数。已固化进 `api/ingest/tests.rs` 模块注释。

### 4.11.9 缺陷修复轮（10 区域并行审查 → 25 条确认缺陷全部修复）

> §4.11.1–4.11.8 解决的是"结构对不对"；这一轮专门找**结构正确但行为错**的缺陷。方法：按 10 个区域（store / ingest / transfer / session / net / crypto / lifecycle / ffi / logs / 静态扫描）各派一个独立审查者，纪律是**只报可复现缺陷**——必须给 `file:line` + 具体触发场景 + 代码证据，允许并鼓励返回空数组。

#### A. 修复的 P0（安全与"一个对端就能打瘫"）

| 缺陷 | 修复 |
|---|---|
| **FFI 自造 `instance_id`** 与事件信封不同源（外壳按 `instance_id` 判 Core 重建 → 每次 init 后所有事件被判 stale） | 删掉第二身份源；`cb_init`/`cb_get_status` 一律转发 `Core::instance_id()`（= 事件 sink 唯一值） |
| **`share_mode=local_only` 被静默丢弃**（"仅本地"内容照常广播；Android 固定发该值） | **实现**而非拒绝：`submit_local_ingest_with(.., broadcast_meta)` 贯通到投递前闸门；`ITEM_META_ADDED.policy.broadcast_meta` 投影该闸门 |
| **Server 接受对端自称本机 `device_id`** → TOFU 把本机 id 锚到攻击者指纹 → `ItemDelete` 的 owner 校验被绕过（可远程删本机条目） | Hello 入口显式拒绝（`hello_device_id_problem`：空/冒充本机/超长/控制字符/路径分隔符），拨号侧另加"绝不拨自己"防线 |
| **本地删除不查共享引用**（内容去重时删一条会毁掉另一条的 blob） | 软删 + 取 sha + 共享判定同一写临界区；`!has_other_live_content_reference` 才删 blob |
| **`send_ctrl` 无写超时**且被调在 select 分支体内（对端不读流即永久卡死 actor，占满 64 个入站控制槽） | `CTRL_WRITE_TIMEOUT`（默认 5s）+ 粘滞失败位；超时即终止会话并记明确日志 |
| **quinn driver 丢失 → `accept()` 恒返回 `None`**（控制面 100% CPU 空转；数据面不 yield 的死循环占满 worker） | `EndpointLiveness`（dead + reason）；`is_unusable() = closed || dead`；控制面退出并上抛、数据面 break；accept 移出 select 由独立任务供队列 |

#### B. 修复的 P1（数据/状态正确性）

- **finalize 成功路径的 `?`**：已提交成功却因可重试的 `QUERY_TIMEOUT` 跳过唯一收口并拆掉整条会话 → 改为降级语义（写回彻底失败则 `finish(Failed)` 并释放槽位；MIME 失败用空串），`handle_receiver_done` 恒 `Ok`。
- **`transfer_id` 跨方向碰撞**：两侧登记失败仍继续跑 → 会收口/删掉对方正在用的槽位与 tmp → 改为**登记失败即拒绝该传输**（接收侧回非致命 cancel、发送侧不 spawn）。
- **重复 `ContentGet` 不去重**：同一 id 可无限 spawn 读文件任务并脱管旧 handle → 以 `senders.contains_key` 为第一优先级返回 Duplicate。
- **durability worker 配置先到先得**：finalize 可在 init 窗口抢到并传空配置 → retention/WAL 维护整进程失效 → `ensure_durability_worker` 移到 `NetManager::spawn` 之前，配置只能来自 init。
- **证书加载任一 Err 就轮换设备身份**（所有已配对设备永久 `TLS_PIN_MISMATCH`）→ 按错误**类型**分类：只有 AES-GCM tag 失败（换账号/KEK 不配对）才重建；IO/短读/权限一律 fail-closed；cert/key/kek 改 tmp+rename 原子写；保存失败不再静默继续。
- **init 回滚动作 deadline 与内部 join 不匹配**（5s vs 10s，回滚被判超时后线程再活 10s、重试可能双 writer）→ 回滚专用 3s join 超时。

#### C. 修复的 P2（边界与一致性）

GC 与两条删除入口统一为"**先写 `present=0` 再删 blob**"（失败方向落到安全侧）；`clear_cache` 同理；区间重试流不再被误判 `Duplicate`（`Supersede` 语义 + 代次过滤）；`cb_list_peers` 非对象入参返回 `INVALID_MESSAGE`；`global_policy` 未知值 fail-closed；日志 `like` 统一转义 LIKE 元字符（4 处）；两条分页查询补 shutting-down 守卫；`health.cpu_slots.total` 与 available 同源；DrainNet 两次等待留 margin；`CB_SHUTDOWN_QUIET_MS` 上限压到 deadline 以下；删除无调用者的坏 cursor API（复合排序 + 单列 keyset）。

#### D. 这轮新增的工程纪律

1. **每条修复必须有回归，且尽量带反向对照**——多个任务都做了"把实现换回旧版 → 新测试必须失败"的验证（session 的 impersonation、store 的 GC/删除顺序、cert 的两条分支）。
2. **`#[ignore]` 用例要可信**：修好了 `test_handshake_success` 与 `test_tofu_reject_changed_fingerprint` 两条"必然失败/假通过"的陈旧用例——夹具把 Client actor 接在了服务端 store 上，导致 TOFU 断言从未真正生效。
3. **仍存的已知项**：driver 丢失后本轮是 **fail-fast + 可见降级**，**不做 Transport 自动重建**（重绑定/重发现/重连全部会话属特性，另案）。

#### E. 修复后的闸门

`fmt` / `clippy -D warnings` / `cargo test --workspace`（**583 passed / 0 failed / 23 ignored**）/ `arch` **23** / 三份头文件逐字一致（35 符号）/ `verify-ffi-surface` PASS / `scripts/ci/windows.ps1` **status=passed**。

