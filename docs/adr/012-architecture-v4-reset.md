# ADR-012：ClipBridge v4 架构重置（无历史包袱终态选型）

- 状态：**已决策（v4 架构定稿）**
- 日期：2026-12-15
- 关联与替代：
  - 正式承接并升级 [ADR-001](001-auth-opaque-removal.md)、[ADR-002](002-adaptive-large-file-transfer.md)、[ADR-003](003-account-password-entropy.md)、[ADR-006](006-android-notification-clipboard-send.md)、[ADR-011](011-directed-transfer-task.md)；
  - **显式推翻** `ClipBridge项目核心文档.md` §4.11.3 中关于“否决 `uniffi` 绑定层”的历史记录（按 2026 年实测证据更新）；
  - 完整目标架构规格见 [ClipBridge v4 目标架构设计](../architecture-v4.md)。

## 1. 背景与决策动机

v3 架构解决了早期剪贴板原型阶段的并发、单写者与代码组织问题，但受限于“纯 LAN + 单域剪贴板 + SHA-256 整文件校验 + 手写 34 个 JSON C ABI 函数”的历史假设，在面向性能上限与未来 3–5 年产品路线（定向文件传输、Android/macOS/Linux 多端补齐、云端 E2EE 同步、同账号设备分组共享、富剪贴板与快速检索）时出现结构性天花板：

1. **网络天花板**：自研 `quinn + mDNS` 仅覆盖局域网，走向跨网 NAT 穿透、移动端 5G/Wi-Fi 切网与自托管中继时需要重造整套复杂连接栈。
2. **传输与校验天花板**：整文件 `SHA-256` 强制大文件写完后二次全盘重读，且无法验证并发乱序区间，导致 CAS 路径不敢支持断点续传、定向传输需额外自研位图 sidecar。
3. **跨端 FFI 天花板**：全 JSON + Base64 跨界在大图/大文本下产生多倍拷贝与序列化卡顿；34 个散装函数（其中 10 个为 Windows 日志查看器服务）在多端持续产生手写胶水维护税与事件/字段漂移。
4. **数据模型天花板**：单 SHA `content_cache` 无法自然表达 `FileList` 多文件与多 MIME 富剪贴板；部分表按账号、部分全局的混合作用域增加维护风险；缺少面向未来云端 E2EE 同步与设备分组（Space）的统一抽象。

## 2. 五项核心架构决策

### 2.1 网络与组网底座：采用 `iroh 1.x`（mDNS + NAT 穿透 + 自托管 Relay）

- **决定**：以 `iroh 1.x`（底层 `noq` QUIC）作为唯一传输与端点组网底座，启用可选 mDNS 局域网直连，并原生支持自托管无状态 `iroh-relay`；使用 `Endpoint` + per-ALPN `Router` 分发业务协议。
- **关键收益**：
  - **身份与传输合一**：`iroh` 使用 RFC 7250 Raw Public Key 的双向 TLS 1.3，Ed25519 公钥即 `EndpointId`，握手完成即密码学证明对端真实公钥，直接淘汰自建自签证书、`BlindVerifier` 与可伪造的自报 `device_id`。
  - **LAN 与 WAN 统一**：局域网走 mDNS 零中继直连；跨网由 IETF QUIC 原生 NAT 穿透（QNT）+ QUIC Multipath 自动从 Relay 毫秒级无缝迁移到直连；移动端切网/换 IP 天然平滑。
- **克制边界**：**只使用 `iroh` 的传输、发现与中继能力**，不引入重型 `iroh-docs` / `iroh-gossip`（避免被外部状态同步模型绑死，业务控制面保留轻量可控的自有协议）。

### 2.2 内容寻址与流式校验：全链路切换 `BLAKE3 + bao-tree`

- **决定**：内容寻址与完整性验证从整文件 `SHA-256` 升级为 `BLAKE3` + `bao-tree`（验证组 `BlockSize(4)` = 16 KiB）。
- **关键收益**：
  - **边收边验、零二次读盘**：每收到 16 KiB 即对照 Root Hash 自验证，写盘完成即验真完成，消除大文件 finalize 整盘重读 IO，且篡改在 16 KiB 粒度立即拒绝。
  - **全路径安全多流续传**：乱序并发区间各自可独立验真，剪贴板大文件 CAS 与定向文件任务共享同一套安全断点续传机制，不再因防投毒禁止 CAS 续传，也不再需要两套校验逻辑。
  - **未来潜力**：天然支持未来多源并发下载（同一大文件从多台在线设备并行拉块）。
- **小对象零额外开销**：≤ 16 KiB 的内容（绝大多数文本剪贴板）无需 outboard 文件，仅存 32 字节 Root Hash。

### 2.3 跨端 FFI 边界与日志剥离：`UniFFI` 控制面 + 零拷贝数据面 + 剥离 `logs.db`

- **推翻旧否决记录的依据**：`ClipBridge项目核心文档.md` §4.11.3 曾因担忧 C# 工具链成熟度与类型绑定复杂度而否决 `UniFFI`。2026 年实测（如 [tablepro ADR-0002](https://github.com/tableproapp/tablepro/blob/8e2e8f19c9861fa9ad8bf51e19fa072dd3261521/core/docs/decisions/0002-uniffi-bindings.md) 与 [NordSecurity/uniffi-bindgen-cs](https://github.com/NordSecurity/uniffi-bindgen-cs)）表明：`uniffi 0.31.x` + `uniffi-bindgen-cs v0.11.x` 已原生支持 C# `Task<T>` 异步方法、异步回调以及 .NET 10 WinUI3 JIT/Native AOT 零警告运行，与官方 Swift/Kotlin 生成器同源。
- **决定**：
  1. **控制面走 `UniFFI`**：命令、查询、事件、强类型错误统一由 Rust 权威定义，自动生成 C# / Swift / Kotlin 强类型异步绑定，彻底消灭手写 P/Invoke/JNI/dlopen 胶水与字段漂移；`uniffi` 与 `uniffi-bindgen-cs` 在 CI 中锁版本并跑跨端冒烟验证。
  2. **数据面零拷贝硬分离**：图片、大文本、文件绝不走 JSON + Base64；大载荷一律经极窄的原始字节缓冲区（`ByteBuffer`/原始指针切片）或受控文件路径/句柄过界。
  3. **剥离 `logs.db` 出 Core 主边界**：Core 仅通过单一结构化日志流回调输出日志；Windows Monaco 日志查看器所需的 `logs.db` 落盘、分页与聚合查询下放至独立轻量日志层，不再占用 Core 跨端主契约。
  4. **物理静默关闭闸门**：FFI 边界维护回调闸门，`shutdown` 返回前物理切断所有回调分发，彻底根除跨语言 UAF。

### 2.4 面向未来 5 年的数据与混合同步模型

- **决定**：
  1. **一账号一目录（Profile 物理隔离）**：每个账号独享数据目录（SQLite、Blobs、信任库、策略），彻底消除跨账号表过滤遗漏与迁移残留。
  2. **多表示解耦模型**：`Item → Representations / Files → Blobs`，物理对象层严格区分 `LocalSource`（受保护，不被缓存 GC 误删）、`RemoteCache`（可按容量 LRU 安全驱逐）与 `TaskStaging`（定向传输独立暂存，不污染 CAS）。
  3. **统一混合同步抽象（E2EE OpLog + CAS Blobs）**：LAN P2P 与未来 v2 云端同步复用同一套端到端加密变更日志与内容寻址对象，云端（自建服务/S3/WebDAV）全程零明文。
  4. **预留 `space_id`**：默认单空间零开销，未来支持“同账号设备分组共享”时每个 Space 持独立对称密钥，无需重构表结构与协议。
  5. **SQLite FTS5 搜索性能铁律**：仅在可搜索文本字段变更时更新 FTS 索引；查询走 `rowid DESC` 有界候选集再回表过滤，禁止全量 `bm25 + timestamp` 临时排序。

### 2.5 切代策略：v4 干净切代 + 一次性本地历史导入

- **决定**：线协议、FFI、Profile 存储结构一次性执行 **Breaking Cutover（v4）**，不保留运行期双轨协议、旧版 34 函数 C ABI 或兼容表补丁；仅在启动边界提供一个独立、可卸载的一次性导入模块，检测到旧版 v3 `core.db` 时单向导入用户历史条目与设备规则。

## 3. 后果与演进约束

- **不兼容旧版联机**：升级到 v4 时，用户的多台设备需同步更新；旧版 v3 客户端不会与 v4 互通（v4 起协议原生带版本区间 + Capabilities 能力位协商，后续 v4.x 迭代支持平滑演进）。
- **身份密钥迁移**：v4 设备身份由 Ed25519 私钥直接决定；从 v3 升级首次启动会生成新的 Ed25519 `EndpointId`，本地历史数据可通过一次性导入器保留。
- **构建链要求**：CI 需锁定 `uniffi` 与 `uniffi-bindgen-cs` 版本配对，并在 Windows/Android/macOS 流水线中对生成绑定执行编译与集成门禁验证。

## 4. 外部参考依据

- iroh 1.x 与 `noq` 传输架构：[The road to iroh 1.0](https://www.iroh.computer/blog/the-road-to-iroh-1-0)、[iroh mDNS](https://docs.iroh.computer/connecting/local-address-lookup)、[Vox ADR-047](https://voxlang.org/adr/047-iroh-transport/)、[Orrery ADR-0003](https://github.com/baadc0de/orrery/blob/eb9bc7c7045d233bb289b191e346c87e22a06bbc/docs/adr/0003-transport.md)
- BLAKE3 + `bao-tree` 流式校验：[Bao / BLAKE3 Verified Streaming](https://raw.githubusercontent.com/PetarKirov/sparkles/refs/heads/main/docs/research/content-addressing/bao-blake3.md)、[zblob v2 Redesign](https://raw.githubusercontent.com/p13marc/zblob/3e58ac8336a0e78a9ecda3c1248aea8f969315fe/docs/analysis-2026-07.md)
- UniFFI + C# WinUI3 + 零拷贝热路径：[tablepro ADR-0002](https://github.com/tableproapp/tablepro/blob/8e2e8f19c9861fa9ad8bf51e19fa072dd3261521/core/docs/decisions/0002-uniffi-bindings.md)、[NordSecurity/uniffi-bindgen-cs](https://github.com/NordSecurity/uniffi-bindgen-cs)、[rust_serialization_benchmark](https://github.com/djkoloski/rust_serialization_benchmark)
- 剪贴板大载荷 IPC 性能与 FTS5 检索基准：[clustercut History Performance](https://github.com/keithvassallomt/clustercut/blob/6f50686b9ae1700396939a3b27a436a5c5aecbcb/docs/superpowers/specs/2026-06-07-history-performance-design.md)、[Deck SQLite Benchmark (v1.4.5)](https://newreleases.io/project/github/yuzeguitarist/Deck/release/v1.4.5)
- 多表示剪贴板与 Local-First 混合同步：[martensite-clipboard](https://crates.xuanwu.openatom.cn/crate/martensite-clipboard)、[Anytype Sync & Backup](https://doc.anytype.io/anytype/data/sync-and-backup)、[Syncthing Security](https://manpages.debian.org/trixie/syncthing/syncthing-security.7.en.html)
