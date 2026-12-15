# ClipBridge 项目文档

> **架构权威声明（v4，2026-12-15）**
>
> 本文档中 **§5 / §7 的产品与 UI 交互规格继续作为 UX 参考**；但**系统架构、网络、安全、协议、FFI、存储、日志归属与工程规范一律以 [docs/architecture-v4.md](docs/architecture-v4.md) 与 [ADR-012](docs/adr/012-architecture-v4-reset.md) 为唯一权威**。
> 文中与 v4 冲突的 v3 历史设计（TCP fallback、自签证书 + `BlindVerifier`、单 SHA-256、JSON C ABI、严格单版本号、`logs.db` 归 Core 等）仅保留供查 **v3 现行实现**，冲突时一律以 v4 为准。v3 现行代码实现事实见 [ClipBridge项目核心文档.md](ClipBridge项目核心文档.md) 第 4 章。

# 0) 项目简介

- **名称**：ClipBridge（简称 **CB**）
- **定位**：个人多设备点对点数据交换节点（**Personal P2P Data Exchange Node**），以**剪贴板实时同步 + 定向文件传输**为**双一等场景**，支持 **LAN 直连 + NAT 打洞 / 自托管 Relay**（v4 目标；v3 现行实现仍为纯 LAN，见 [architecture-v4.md](docs/architecture-v4.md) §0 / §3.2）。
- **核心卖点**：**Lazy Fetch**——复制时只广播**元数据**；正文按需拉取并落入本机缓存（CAS）。外壳可在收到元数据后对“小文本”主动发起 `ensure_content_cached` 作为体验优化（v1 默认开启，触发点仍由外壳控制）。
- **目标平台**：Windows（先做外壳 MVP）→ Android（外壳）→ v1 核心（剪贴板历史与同步）→ macOS / Linux（外壳）。
- **架构权威**：系统架构 / 网络 / 安全 / 协议 / FFI / 存储 / 日志归属 / 工程规范一律以 [docs/architecture-v4.md](docs/architecture-v4.md) 与 [ADR-012](docs/adr/012-architecture-v4-reset.md) 为唯一权威；本文 §5 / §7 的产品与 UI 交互规格保留作 UX 参考。

## 0.1 Core FFI 构建命令规范

> **【v3 现状 → v4 切代】** 本节记录的 `core-ffi-windows` / `core-ffi-android` 构建命令与产物属 **v3 现行实现**。v4 切代后统一为 `crates/cb_core_ffi`（`UniFFI` 控制面 + 零拷贝 C 数据面），由 `uniffi` / `uniffi-bindgen-cs` 生成跨端绑定；CI 锁死 `uniffi` 与 `uniffi-bindgen-cs` 版本配对并做绑定门禁，见 [architecture-v4.md](docs/architecture-v4.md) §6.1 / §9.1 与 [ADR-012](docs/adr/012-architecture-v4-reset.md)。下文保留供 v3 构建溯源。

本节记录 ClipBridge Core 在 **Windows** 与 **Android** 平台上的标准导出（FFI）构建方式，用于外壳（Shell）与核心（Core）之间的 ABI 通信。

### 0.1.1 Windows 平台（Windows Shell 使用）

#### 0.1.1.1 前置条件

* 已安装 Rust（MSVC toolchain）
* 在 Windows 环境下构建（PowerShell / CMD 均可）
* 使用仓库内的 `platforms/windows/core-ffi`

#### 0.1.1.2 构建命令（Release）


`cargo build -p core-ffi-windows --release --target x86_64-pc-windows-msvc`


#### 0.1.1.3 产物位置

Release 构建完成后，DLL 位于：

```
target\release\core_ffi_windows.dll
```

（Rust 会将 crate 名 `core-ffi-windows` 转换为 `core_ffi_windows.dll`）

#### 0.1.1.4 说明

* 该 DLL 导出 **C ABI**（`cb_init / cb_ingest_local_copy / cb_ensure_content_cached / cb_shutdown / cb_free_string` 等）
* Windows Shell 通过 `clipbridge_core.h` + P/Invoke / native binding 调用
* 所有 API 使用 **JSON 字符串作为输入/输出**，事件通过回调函数返回 JSON

---

### 0.1.2 Android 平台

#### 0.1.2.1 前置条件

* 已安装 Rust
* 已安装 Android NDK
* 已配置环境变量（直接运行）：`.\scripts\setup-ndk.ps1`


`cargo install cargo-ndk`

* 已添加 Android Rust targets：

`rustup target add aarch64-linux-android x86_64-linux-android`

---

#### 0.1.2.2 构建 arm64

在**仓库根目录**执行：

`
cargo ndk -t arm64-v8a build -p core-ffi-android --release
`

#### 0.1.2.3 构建 x86_64

`
cargo ndk -t x86_64 build -p core-ffi-android --release
`

---

#### 0.1.2.4 产物位置

构建完成后，会生成如下文件：  

arm64:
`
target/aarch64-linux-android/release/libcore_ffi_android.so
`

x86_64:
``

说明：

* crate 名 `core-ffi-android` → `libcore_ffi_android.so`
* Android Java 侧通过：

```java
System.loadLibrary("core_ffi_android");
```

加载该库（不带 `lib` 前缀和 `.so` 后缀）

---

#### 0.1.2.5 说明

* Android 版 core-ffi 与 Windows 版 **使用同一套 C ABI 与 JSON 协议**
* Android Shell 通过 **JNI** 调用这些 C ABI 函数
* Core 事件通过 `on_event(const char* json, void* user_data)` 回调进入 Java 层
* Java 层需立即拷贝 JSON 字符串（回调期间指针有效）

#### 0.1.2.6 Android Studio运行配置

在Android Studio运行模拟器的时候需要添加ADB环境变量

`
$adb = "$env:LOCALAPPDATA\Android\Sdk\platform-tools"; $curr = [Environment]::GetEnvironmentVariable("Path", "User"); if ($curr -notlike "*$adb*") { [Environment]::SetEnvironmentVariable("Path", $curr + ";" + $adb, "User"); Write-Host "成功！ADB 已添加。" -ForegroundColor Green } else { Write-Host "无需添加：ADB 已存在。" -ForegroundColor Yellow }
`

然后重启IDE，通过ADB给权限

`
adb shell appops set com.ryan416.clipbridgeshellandroid READ_CLIPBOARD allow
`

`
adb shell appops set com.ryan416.clipbridgeshellandroid SYSTEM_ALERT_WINDOW allow
`
------

# 1) 功能与阶段目标

> **路线口径（v4 起生效）**：下面 v1 / v2 / 未来是 v3 产品阶段的历史划分，保留作回溯；**v4 起统一采用 `v4.0 / v4.x / v5+` 阶段与 `M0–M4` 里程碑**（见 [architecture-v4.md](docs/architecture-v4.md) §0.2 / §9.2），冲突时一律以 v4 路线为准。

## v1（Windows MVP + 基础核心）

- 局域网自动发现
- 端到端加密连接
- 同局域网内多设备同账号之间共享剪切板
- **Lazy Fetch**：复制时广播“元数据”；图片/文件默认在需要粘贴时拉取正文；小文本可由外壳在收到元数据后主动调用 `ensure_content_cached` 进行预取以降低粘贴等待（触发点由外壳决定，Core 不自行预取）。
- **剪贴板历史**：本地持久化（SQLite/KV），在各设备同步**历史元数据**；
- 支持类型：**文本**、**图片**、**文件**（先不管应用内复制和特殊格式）
- Windows 外壳：托盘图标、主窗口、呼出小窗
- 全局热键：默认 **Ctrl+Shift+V**（Win+V 为系统保留）

## v2（核心升级 + 历史）

- Android外壳
- 添加云端账号，可以云端同步剪切板
- 定向传输文件

## 未来

- macOS / Linux 外壳
- 同账号内设备分组共享

### v4 路线对齐（唯一现行口径）

| 阶段 | 核心形态 | 对应里程碑 |
|---|---|---|
| **v4.0** | LAN 直连 + NAT 打洞 / 自托管 Relay、剪贴板多格式（文本/图片/文件）、定向文件传输、Windows 主力壳 | M0–M3 |
| **v4.x** | Android 通知栏手动发送（ADR-006）、macOS / Linux 外壳、QuickPaste 与系统级延迟渲染粘贴 | M3 及之后 |
| **v5+** | 云端 E2EE 账号与离线同步、同账号设备分组共享（Space） | M4 |

> 里程碑 M0–M4 的交付与验收门禁见 [architecture-v4.md](docs/architecture-v4.md) §9.2；上文 v1 / v2“未来”条目如与 v4 路线冲突，以本表为准。

------

# 2) 功能细节

## 2.1 Core / Shell 分工

> **【v4 取代说明】** 下方“Core 负责网络 / 协议 / 数据权威，Shell 负责系统集成”的分工继续成立；但文中的 **TCP fallback、自签证书 + `BlindVerifier`、单 SHA-256、JSON C ABI、严格单版本号** 以及 `logs.db` 归 Core、自研 `quinn + mDNS` 等均为 **v3 历史设计**。v4 的分工与能力唯一归属、网络 / 安全 / 存储 / FFI 形态见 [architecture-v4.md](docs/architecture-v4.md) §1–§6，冲突以 v4 为准；本小节其余 UX 描述仍可参考。

### 2.1.1 Rust 内核（Core）——“网络 + 协议 + 数据权威层”

Core 负责所有**跨平台一致**、与 UI 无关的能力，并且是“设备/会话/数据”的唯一权威来源：

* **局域网发现（Discovery）**

    * mDNS 广播与扫描（服务发布、TXT 解析、设备列表维护）
    * 设备在线/离线判定（心跳/超时/去抖）

* **连接与会话（Transport & Session）**

    * 建立/维护局域网连接：优先 QUIC（失败可降级 TCP）
    * 会话生命周期：握手、重连、并发流、超时、取消、流控
    * 传输进度与错误归一化（统一回调给壳）

* **安全与信任（Identity & Trust）**

    * 生成/持有设备身份（device_id + keypair）
    * 配对流程状态机（未配对/待确认/已信任/已撤销）
    * 连接加密（TLS 1.3 / rustls），证书/公钥指纹 pinning
    * 信任库的逻辑管理（具体密钥落地存储可由壳提供）

* **协议与数据同步（Protocol）**

    * 元数据广播/点对点同步（ItemMeta）
    * Lazy Fetch：按需向源设备拉取正文（文本/图片/文件）
    * 请求路由：处理其他设备的内容请求并回传数据流
    * 版本协商：`protocol_version`、向后兼容解析

* **历史/数据库/缓存（Persistence）**

    * SQLite / KV：`items` / `history` / `content_cache` / `trusted_peers` / `peer_rules` / `history_changes` 索引
    * 内容缓存 CAS（按 sha256 存 blob 文件），DB 仅存引用与状态
    * 清理策略：容量上限 / TTL / LRU / 历史上限
    * 去重（同 hash 内容不重复缓存、不重复广播）

* **对外接口（Core API）**

    * 向壳暴露稳定 API（FFI / callback）
    * 以事件驱动方式通知壳：设备上下线、新元数据、传输进度、错误等

* Core 不会因接收到 ItemMeta 或 UI 状态变化而自动拉取正文内容；
  所有正文获取（文本 / 图片 / 文件）均由 Shell 显式请求触发。

### 2.1.2 平台外壳（Shell）

Shell 负责所有**强依赖平台 API / 权限 / UI 交互**的能力，不直接实现网络协议，只通过 Core API 与内核交互：

* **系统剪贴板集成**

  * 监听系统剪贴板变化（copy），并把“本机新复制内容”提交给 Core（作为新的 item/meta）
  * 将 Core 的“远端条目/历史条目”写入系统剪贴板（paste 之前确保数据可用）

  * **粘贴触发时的数据就绪策略（v1 实现级约束）**
    * v1 默认采用 **Eager Write（选中即写剪贴板）**：用户在 UI（历史面板/小窗）选中某条内容时：
      1) Shell 向 Core 发起 `FetchContent(item_id, mime/part)`（若本地缓存未命中）
      2) Core 拉取并落入本机缓存（CAS），返回“已就绪/本地路径或 bytes 句柄”
      3) Shell 将真实数据写入系统剪贴板（文本/图片 bytes；文件为本地临时落盘路径列表）
    * 用户随后按下 Ctrl+V 时，系统直接从剪贴板读取真实数据，不依赖 CB 在“按键瞬间”参与时序。

  * **Win32 Delayed Rendering（可选优化，不作为 v1 前置条件）**
    * 仅在需要“先把占位写入剪贴板，但数据要等到真正粘贴时才生成/拉取”的场景使用；
      例如：未来做“一键粘贴/自动粘贴”、或需要把超大内容的生成延后到 paste 请求发生的那一刻。
    * 若启用：Shell 可把 DataObject 以延迟渲染形式注册；当目标应用请求某格式数据时，
      Shell 再向 Core 拉取/解码并即时提供。该机制属于 **Windows 平台增强**，不得影响跨平台核心协议。


* **本地内容提供者（Local Content Provider）**

    * 当 Core 需要发送正文时，按需从系统取内容：

        * 文本：读取字符串
        * 图片：导出指定格式 bytes
        * 文件：读取文件 bytes / 打开文件流（受权限限制时由壳处理授权）
    * 对于“无稳定路径”的内容（如临时图片/截图），由壳先落盘到受控目录，再把引用交给 Core

* **系统能力与权限**

    * 系统安全存储：Keychain / Credential Manager / Android Keystore（外壳负责保存账号密码；Core 不落盘密码）
    * 开机启动、后台常驻策略、通知（Android 前台服务等）
    * 网络权限/本地网络权限申请与提示（平台差异由壳处理）

* **UI 与交互**

    * 托盘图标、主窗口、历史面板、小窗、设置页
    * 全局热键（如 Ctrl+Shift+V）、快捷操作
    * 配对确认 UI：展示对端设备信息与指纹，让用户确认/拒绝
    * 错误提示与状态展示（在线设备、传输进度、失败原因）

* **与 Core 的交互原则**

    * Shell 不维护“设备权威列表”和“会话状态”，只消费 Core 事件
    * Shell 不实现协议细节（广播/拉取/重试/流控），只调用 Core API。

* Shell 负责决定正文拉取时机：
  * 接收远端 ItemMeta 时，仅入库与展示，不自动拉取正文；
  * 用户在 UI（主页 / 历史 / 小窗）选中条目时，可根据类型与大小策略触发正文拉取；
  * 在执行粘贴 / 保存 / 导出前，必须确保对应内容已在本机可用。

---

## 2.2 网络与安全（功能细节）

> **【v4 取代说明】** 下方“连接层 / 安全传输层 / 账号证明层 / 权限与策略层”的分层思路保留，但文中的 **TCP fallback、自签证书 + `BlindVerifier` / TOFU pinning、`account_tag` 过滤器、单 SHA-256、JSON C ABI、严格单版本号** 等均为 **v3 历史设计**。v4 改用 `iroh 1.x`（RFC 7250 Raw Public Key 双向 TLS 1.3，Ed25519 公钥即 `EndpointId`）+ TLS EKM 信道绑定 + OPAQUE 账号证明 + `Unknown / PendingTrust / Trusted / Revoked` 准入状态机 + 版本区间 / 能力位协商，见 [architecture-v4.md](docs/architecture-v4.md) §1–§6。冲突以 v4 为准。

本节从**功能与行为视角**描述 ClipBridge 的网络与安全模型，重点说明“系统如何工作”，而非具体代码实现。

ClipBridge 的网络与安全设计采用**分层模型**，从低到高依次为：

1. **连接层（Connectivity）**
2. **安全传输层（Secure Transport）**
3. **账号证明层（Account Authentication）**
4. **权限与策略层（Authorization & Policy）**

每一层职责单一、边界清晰，上层能力不得绕过下层直接使用。

---

### 2.2.1 连接层（Connectivity / Discovery）

连接层负责解决两个问题：

* **“我能看见哪些设备？”**
* **“我该尝试连接到哪里？”**

#### 局域网发现（Discovery）

* ClipBridge 使用 **mDNS / DNS-SD** 在局域网内进行设备发现。
* 每个设备在登录账号后，广播一个 ClipBridge 服务实例。
* 广播内容包含一个**不可逆的账号标识 `account_tag`**，用于区分不同账号的设备集合。

#### 同账号自动发现

`account_tag` 用于 **发现过滤与快速拒绝**（不是认证、不是授权）。

**派生算法（v1 固定）：**

- 输入：用户口令 `password_utf8`（UTF-8 bytes）
- KDF：Argon2id
  - salt（固定常量，UTF-8）：`"ClipBridge:account_tag:v1"`
  - 参数：`t=3, m=65536 KiB (64 MiB), p=1`
  - 输出：`K` = 32 bytes
- HMAC：`tag_raw = HMAC-SHA256(key=K, data="CB:account_tag:v1")`
- 取前 16 bytes，编码为小写 hex：`account_tag`（长度 32 个 hex 字符）

**使用规则：**
- 同账号设备（同口令）必然拥有相同 `account_tag`；不同账号在同 LAN 中不会互相出现在候选列表中。
- mDNS 监听端只缓存 `account_tag` 匹配的 peer；不匹配直接丢弃。
- `account_tag` 只用于过滤；任何通过 `account_tag` 的连接在 OPAQUE 完成前，安全等级等同于“匿名加密连接”。
- `account_tag` 默认不落盘（可选：为加速启动落盘也允许，但必须视为敏感数据，归入本机安全存储策略）。

#### 发现层的安全边界

* 发现层**不做任何信任判断**：

    * 不验证身份
    * 不验证账号
    * 不授予权限
* mDNS 发现仅提供**连接候选线索**，真实身份与授权必须在后续层级完成。

---

### 2.2.2 安全传输层（Secure Transport）

安全传输层负责解决：

* **“连接是否加密？”**
* **“传输过程中是否能被窃听或篡改？”**
* **“同一台设备是否保持身份连续性（防止中途被替换）？”（v1 采用 TOFU pinning）**

#### 连接方式

* 默认使用 **QUIC（基于 UDP）**
* 在 QUIC 不可用的情况下可降级为 TCP（策略保持一致）

#### 加密与完整性

* 所有连接均通过 **TLS 1.3** 建立加密通道（QUIC 内置 TLS 1.3；TCP 降级同样用 TLS 1.3）。
* v1 默认 **不依赖公网 CA / 域名证书体系**：设备使用自签名证书（或等价 TLS 身份），用于提供加密通道与可 pin 的公钥身份。

#### 传输层与信任的区分（v1 明确结论）

* TLS **保证**：
  * “这条连接是加密的、具有完整性保护”
* TLS **不直接保证**：
  * 对端属于哪个账号（账号证明由 OPAQUE 完成）
* v1 额外增加 **设备连续性防护：TOFU 公钥指纹 pinning**
  * 定义指纹：`tls_peer_fingerprint = SHA256(SPKI)` 的小写 hex（SPKI=证书公钥信息）
  * trust store 记录：`(account_uid, device_id) -> tls_peer_fingerprint`

**TOFU 规则（v1 固定）：**
1. 若本地尚未对该 `device_id` 保存过指纹：允许连接继续跑到 OPAQUE
2. **只有当 OPAQUE 成功并进入 AccountVerified 后**，才把当前 `tls_peer_fingerprint` 写入 trust store（完成首次 pin）
3. 若已存在 pin 且本次握手拿到的指纹不一致：
  - 立即拒绝该连接（不进入 OPAQUE）
  - 上报高风险事件（例如 `PeerIdentityChanged` / `TLS_PIN_MISMATCH`），由外壳提示用户“对端设备身份变化，需要重新配对/确认”

> v1 结论：账号归属靠 OPAQUE；设备连续性靠 TOFU pinning。未 pin 前首次连接仍可能遭遇主动 MITM（这是 v1 接受的首次信任模型）。

---

### 2.2.3 账号证明层（Account Authentication / OPAQUE）

账号证明层解决的问题是：

> **“我们是否属于同一个账号？”**

#### 设计原则

* 不在网络中暴露账号密码
* 不允许离线撞库
* 不依赖中心服务器（LAN 可完全离线）

#### OPAQUE 协议

* ClipBridge 使用 **OPAQUE PAKE** 作为账号证明协议。
* 在安全传输层建立后，双方通过 OPAQUE 完成账号证明：

    * 若双方输入过相同账号密码 → 验证成功
    * 否则失败，连接被降权

#### OPAQUE 的角色分配

* 连接发起方：OPAQUE Client
* 被连接方：OPAQUE Server
* 每个设备本地同时保存 Client / Server 所需的注册记录。

#### 账号验证结果

* **成功**：
    * 会话升级为 *AccountVerified*
    * 允许进入权限判定阶段
* **失败**：
    * 不允许同步任何剪贴板元数据或正文
    * 可记录失败并进入退避状态

说明：
OPAQUE 用于证明账号归属；设备公钥指纹 pinning 用于保证设备连续性。
在同账号前提下，若检测到已信任设备的指纹发生变化，连接应被拒绝并提示潜在风险。

#### 2.2.3.1 账号对象与本地记录

ClipBridge 的“账号”是一个**本地账号域（Account Domain）**，用于将同一套账号密码输入的设备归为一组，并在 LAN 环境下实现离线认证与自动共享。

**账号由三类核心要素组成：**

* **账号主键 `account_uid`（本地唯一）**
  用于在本机数据库中标识一个账号。它是本地权威主键，稳定且不依赖 IP/设备。

* **发现标签 `account_tag`（用于 LAN 发现过滤）**
  由账号密码经 KDF + HMAC 派生，用于 mDNS 发现层筛选同账号设备。
  `account_tag` 只作为“发现过滤”，**不是权限或信任根**。

* **OPAQUE 注册记录（每台设备各自保存）**
  每台设备在“登录/创建账号”后，会在本机保存 OPAQUE 的 Client/Server 注册记录。
  这些记录用于后续 OPAQUE 握手，**不需要也不应跨设备同步**。

**账号切换原则：**
同一时间 Core 只允许存在一个 `ActiveAccount`；切换账号会导致发现过滤、会话认证与权限策略全部切换到新的账号域。
---

### 2.2.4 权限与策略层（Authorization & Policy）

权限层解决的问题是：

> **“这个设备现在能做什么？”**

##### 默认权限模型（同账号）

* 同账号、OPAQUE 验证通过的设备：

    * 默认允许互相发送剪贴板元数据
    * 默认允许 Lazy Fetch 拉取正文
* 用户可在 UI 中手动关闭：

    * 向某设备发送
    * 从某设备接收

##### 权限判定原则

* 未通过账号证明的连接：

    * 默认无任何数据访问权限
* 权限判断始终发生在**实际数据发送/拉取之前**

#### 2.2.4.1 策略模型：全局开关 + 单设备规则

策略只有两层：

1. **全局开关 `GlobalPolicy`**（`cb_init` 的 `app_config.global_policy`）

* `AllowAll`（默认）：按单设备规则放行
* `DenyAll`：拒绝本机元数据广播（严格模式）

2. **单设备规则 `PeerRule`**（`peer_rules` 表，作用域 `(account_uid, device_id)`）

* `share_to_peer`：是否向该设备分享（出站）
* `accept_from_peer`：是否接收该设备的内容（入站）
* 默认两者均允许；运行期用 `cb_set_peer_policy` 修改，成功发 `PEER_CHANGED`

**策略判定顺序（固定）：**

* 未通过账号证明 / 对端身份未知 → 拒绝（fail-closed）
* 已认证 → 出站看 `share_to_peer`、入站看 `accept_from_peer`；规则不存在时按默认（允许）
* 限额（软/硬上限）另由 `policy::decide()` 判定，不改变会话在线状态


---
### 2.2.5 连接模型与复用（功能细节）

本节定义 ClipBridge 在网络侧对“连接”的抽象方式，用于支撑 Lazy Fetch 与后续文件传输，同时避免频繁建链带来的延迟与不稳定。

#### 2.2.5.1 核心抽象：Session / Stream

ClipBridge 将“连接”分为两层抽象：

* **Session（逻辑会话）**
  表示“本机与某一台对端设备”的一条长期逻辑会话。Session 的生命周期通常跨越多次复制/粘贴行为，持续数分钟到数小时。

* **Stream / Channel（会话内通道）**
  在同一 Session 内，按用途打开不同的逻辑通道来承载不同类型的消息与数据流，互不阻塞。

在默认使用 QUIC 时，Stream 直接映射为 QUIC streams；在 TCP fallback 时，Stream 由应用层多路复用（或多连接）模拟。

#### 2.2.5.2 通道分类（建议最小集合）

为了让控制消息不被大内容阻塞，至少划分为：

1. **Control 通道（长期）**

    * 连接建立后立即创建并保持
    * 承载：握手、心跳、设备状态、元数据事件、进度通知、错误通知
    * 特点：小包、高优先级、低延迟

2. **Content 通道（按需）**

    * Lazy Fetch 拉取正文时按需创建
    * 承载：`GET item content`（文本/图片/文件片段）
    * 特点：可取消、可超时、并发数量受限

3. **File 通道（按需，后续扩展）**

    * 大文件或定向传输使用
    * 特点：强流控、可分块、可恢复（v2+）

#### 2.2.5.3 为什么必须复用 Session

* **降低粘贴延迟**：粘贴触发时如果还要重新握手/重建连接，用户体感会明显卡顿
* **提高稳定性**：局域网频繁切换（Wi-Fi/有线、睡眠唤醒、DHCP 换 IP）时，持久 Session + 重连策略更可靠
* **隔离大流量影响**：文件/图片拉取不应阻塞设备状态与元数据通知
* **支撑并发**：多台设备同时在线、同时拉取/推送时，需要会话级资源控制

---

### 2.2.6 连接状态机（功能细节）

本节定义对每个对端设备的连接状态模型，用于统一 UI 展示、重连策略与权限控制。

#### 2.2.6.1 状态列表（推荐 v1 最小闭环）

对每个 peer 维护一个状态机（只要实现这些就够）：

* **Discovered**：已通过 mDNS 获得候选地址/端口（仅线索，不代表可连接）
* **Connecting**：正在建立 QUIC/TCP 连接（Transport handshake）
* **TransportReady**：传输层已加密建立（TLS OK），但尚未完成账号证明
* **AccountVerifying**：正在进行 OPAQUE 握手
* **AccountVerified**：账号证明成功（同账号确认），会话已具备进入权限判定的条件，但任何数据发送必须等 Control 通道完全可用（即 Online）
* **Online**：会话稳定在线（Control 通道可用、心跳正常），可进行数据交换。
* **Backoff**：最近连接失败，进入指数退避等待下一次重试
* **Offline**：长时间不可达或明确断开

> 说明：`AccountVerified` 与 `Online` 可合并，但拆开有助于更清楚地区分“验证成功”和“链路健康”。

#### 2.2.6.2 各状态的能力边界（非常重要）

* **Discovered / Connecting**：不允许任何数据同步
* **TransportReady / AccountVerifying**：只允许握手消息，不允许元数据/正文
* **AccountVerified / Online**：进入 Policy 判定，允许/拒绝具体操作，但任何数据发送必须等 Control 通道完全可用（即 Online）
* **Backoff / Offline**：不允许同步，可保留历史与 UI 显示

这样可以避免“还没证明同账号就开始收发元数据”的逻辑漏洞。

#### 2.2.6.3 状态迁移的主要触发事件

* mDNS 发现/更新 → `Discovered`（更新候选地址）
* 连接成功（TLS OK）→ `TransportReady`
* OPAQUE 成功 → `AccountVerified` → `Online`
* 心跳超时/连接断开 → `Backoff` 或 `Offline`
* 指数退避到点 → `Connecting`

---

### 2.2.7 重连与换 IP（功能细节）

局域网环境中，设备离线、睡眠、IP 变化是常态。本节定义 ClipBridge 的“稳定在线”行为原则。

#### 2.2.7.1 身份不依赖网络地址

* 对端身份由 `device_id`（以及后续的设备密钥指纹）标识
* IP/端口仅是“可达性线索”，可随时变化
* mDNS 提供的地址更新不改变设备身份，只更新“拨号目标”

#### 2.2.7.2 心跳与离线判定（建议策略）

* `Online` 状态维持一个轻量心跳（通过 Control 通道）
* 若连续 N 次心跳失败或超过 `heartbeat_timeout`：

    * 进入 `Backoff`
* 若超过较长时间仍无法恢复：

    * 进入 `Offline`（UI 可显示“离线”）

#### 2.2.7.3 指数退避（Backoff）

连接失败后采用指数退避重试，推荐：

* 1s → 2s → 4s → 8s → … → max 60s
* 成功一次后退避重置

目的：

* 避免网络波动时疯狂重连占用资源
* 避免被恶意设备诱导连接风暴

#### 2.2.7.4 地址变化处理（DHCP / 多网卡）

* mDNS 监听到同一 `device_id` 的新地址：

    * 更新候选地址列表（IPv4/IPv6 都可保留）
* 若已有在线 Session：

    * 不立即断开，仅在连接异常或需要重连时使用最新地址
* 若处于 `Backoff/Offline`：

    * 使用最新地址优先尝试

---


## 2.4 外壳要点

- **Windows**：
  * C#/WinUI 3 外壳；必要处使用 Win32 API
  * v1 默认交互：历史面板/小窗“选中条目立即写入系统剪贴板”（Eager Write），保证用户 Ctrl+V 直接可粘贴
  * Win32 Delayed Rendering：作为可选优化保留（用于未来“一键粘贴/自动粘贴”或超大内容的按需生成），不作为 v1 MVP 前置
  * 快捷键呼起剪贴板历史小窗（类似 Win+V），用户选择要复制的历史内容
  * 任务栏常驻图标：左键打开主窗口，右键为选项菜单

- **Android**（Java 外壳，后继）：
  * 常驻通知显示当前复制内容
  * 后台长期运行
  * 通过 **ContentProvider URI** 提供大内容（粘贴时触发拉取）；
  * JNI 调 Rust FFI `.so`（非必须先做）。

------

# 3) 技术实现

> **【v4 取代说明】** 本章的 FFI / 网络 / 安全 / Wire Format / 协议实现均记录 **v3 设计**：JSON C ABI（34 函数）、`CBFrame` JSON 分帧、TCP fallback、自签证书 + `BlindVerifier` / TOFU、单 SHA-256 整文件校验、严格单 `PROTOCOL_VERSION`。v4 目标以 [architecture-v4.md](docs/architecture-v4.md) §1–§6 为唯一权威：`crates/cb_core_ffi`（UniFFI 控制面 + 零拷贝 C 数据面）、`iroh 1.x` + `cb/ctrl/4` / `cb/blob/4` ALPN、`BLAKE3 + bao-tree` 16 KiB 边收边验、版本区间 + 能力位协商。文中旧设计仅保留供查 v3 现行实现，冲突以 v4 为准。

## 3.1 语言/框架

- **核心**：Rust
- **Windows 外壳**：C# + WinUI 3（C#/WinRT），必要处使用 Win32 API
- **Android 外壳**：Java（UI 设计器），JNI 连接 Rust（后做）
- **macOS 外壳**：Swift + SwiftUI（界面）+ AppKit（系统集成），通过 C ABI 连接 Rust Core（后续实现）

## 3.2 Core ↔ Shell 接口（方向）
### 3.2.1 Windows端
- Shell → Core：`cb_init(config) / cb_send_metadata(meta) / cb_request_content(item_id, mime) / cb_pause(bool) / cb_shutdown()`
  
  - 说明（v1 固定语义）：
    - `cb_request_content(item_id, mime)` 为“ensure”语义：仅表示请求 Core 确保该内容在本机可用；
      不保证同步返回正文。实际结果由 Core 通过回调事件 `CONTENT_CACHED { LocalContentRef }` 交付给 Shell。
    - 对 file_list 的单文件拉取，v1 可扩展为 `cb_request_file(item_id, file_id)`（或等价参数形式），语义同上。

- Core → Shell（回调）：`on_device_online(info) / on_device_offline(id) / on_new_metadata(meta) / on_transfer_progress(id, sent, total) / on_error(code,msg)`

## 3.3 网络与安全（技术实现）

本节从**实现视角**描述网络与安全模块在 Core 中的结构、接口与状态机。

---

### 3.3.1 模块划分

Core 内部网络与安全相关模块建议拆分为：

* `AccountManager`
* `DiscoveryService`
* `SessionManager`
* `OpaqueAuth`
* `Policy`（`policy.rs` + `session/admit.rs`）

#### 3.3.1.1 数据权威边界（Single Source of Truth）

为避免 Shell 与 Core 重复维护状态，Core 内部的数据权威边界如下：

* **AccountManager**：账号域权威（`ActiveAccount`、OPAQUE 记录解密态、account_tag）
* **SessionManager**：设备会话权威（peer 列表、连接状态机、重连/退避、streams）
* **Policy**：权限权威（`GlobalPolicy` + `peer_rules`；判定在 `session/admit.rs`）

Shell 仅负责展示与用户输入，不维护权威状态；所有“是否在线/是否允许/失败原因”等由 Core 事件上报。

---

### 3.3.2 DiscoveryService（发现实现）

#### 职责

* 发布 mDNS 服务
* 监听并解析局域网内的 ClipBridge 服务实例
* 根据 `account_tag` 过滤候选设备

#### mDNS TXT 字段示例

* `acct=<account_tag>`
* `did=<device_id>`
* `proto=1`
* `cap=txt,img,file`

#### 输出

* `PeerCandidate`：

    * device_id
    * socket addresses
    * capabilities
    * last_seen

---

### 3.3.3 SessionManager（连接与会话）

#### 会话生命周期

  * Discovered
  * Connecting
  * TransportReady
  * AccountVerifying
  * AccountVerified
  * Online
  * Backoff
  * Offline

#### 连接策略

* 控制最大并发连接数
* 对失败连接执行指数退避
* QUIC 连接上复用多条 stream：

    * 控制流
    * 内容流
    * 文件流

---

### 3.3.4 OpaqueAuth（账号证明）

##### 数据存储

* OPAQUE 注册记录**不落盘**：由账号密码实时推导（`crypto.rs` 以 `SHA-512(password)` 前 32 字节作确定性种子，跑一遍 Client/Server 注册流程）。
* 进程内缓存 `(ServerSetup, ServerRegistration)`（`OnceLock<Mutex<...>>`，键为 `SHA-512(password)` 前 16 字节 hex）：同一密码只计算一次；改密码后缓存自然失效。
* 因此不存在 `client_record_ciphertext` / `server_record_ciphertext` / `record_version` / `data_key` 或 keystore 包裹这些字段；密码由外壳在 `cb_init` 传入，Core 用 `SecretString` 在 drop 时擦除。
* Core 侧校验：空/纯空白密码拒绝；短密码（<12 字符或与账号同名）接受但打 WARN 日志（不阻断）。


##### 握手流程（简化）

1. HELLO（包含 account_tag）
2. OPAQUE Start（Client）
3. OPAQUE Response（Server）
4. OPAQUE Finish（Client）
5. AUTH_OK / AUTH_FAIL

##### 安全属性

* 不暴露密码
* 抗中间人
* 抗离线撞库

#### 3.3.4.1 记录来源与轮换（当前实现）

* 注册记录由密码**确定性推导**：同一密码得到同一 `ServerSetup` / `ServerRegistration`；不落盘、无 `record_version`。
* “轮换”等价于**换密码**：新密码推导出全新记录，进程内缓存按密码哈希换键；不存在旧记录的保留或回滚。
* 缓存只在内存：进程重启后首次握手重新计算（单次约 2×Argon2id(19 MiB)，因此必须缓存）。

#### 3.3.4.2 静态加密与 Keystore（当前实现）

* **当前没有 OPAQUE 记录的 at-rest 持久化**（见 3.3.4.1），因此也没有 `data_key`、`key_id` 或记录版本轮换。
* Core 不落盘账号密码；密码由外壳持有并在 `cb_init` 传入，Core 侧用 `SecretString` 在 drop 时擦除。

---

### 3.3.5 权限判定（当前实现）

#### 判定输入

* 已认证的对端 `device_id`（未认证一律拒绝）
* 请求方向（出站广播 / 入站接收）
* 内容类别与大小（`policy::decide` 的软/硬上限）

#### 判定输出

* 允许
* 拒绝（`PERMISSION_DENIED` / `CONTENT_TOO_LARGE`）

#### 判定调用点

* 发送元数据前（`share_to_peer`）
* 接收拉取请求前（`accept_from_peer`）
* 文件流建立前（同上 + 硬上限）

判定实现是 `session/admit.rs` 的纯函数（输入 `PeerRule` 快照 / `ItemKind` / 尺寸）；`PeerRule` 由 `SessionActor` 经写连接读取（`store/peers.rs`）。

---

### 3.3.6 与 Shell 的交互

* Core 向 Shell 上报：

    * 新设备上线（含账号验证状态）
    * 账号不匹配 / 验证失败
    * 权限拒绝原因（用于 UI 提示）
* Shell 不参与协议与安全判断，仅展示与配置策略。

---

### 3.3.7 向未来 WAN 的兼容性

* LAN 发现（mDNS）可替换为云端 rendezvous
* OPAQUE 协议保持不变
* 权限与策略模型保持不变
* 仅“候选地址来源”发生变化

---

### 3.3.8 Session 抽象与状态机实现（技术实现）

本节给出 Core 内部可落地的实现结构，用于支撑 2.2.5～2.2.7 的行为。

#### 3.3.8.1 关键数据结构（概念级）

* `PeerCandidate`：来自 Discovery 的候选信息

    * `device_id`
    * `addrs: Vec<SocketAddr>`
    * `capabilities`
    * `last_seen`

* `Session`：与某 peer 的会话对象

    * `device_id`
    * `state`
    * `transport`（QUIC/TCP 的统一抽象）
    * `control_channel`
    * `last_heartbeat_at`
    * `backoff`（当前退避计时器）
    * `limits`（并发 stream 上限、速率限制等）

* `SessionState`：对应 2.2.6 定义的枚举状态

#### 3.3.8.2 SessionManager 的职责

* 维护 `HashMap<PeerId, Session>`
* 订阅 Discovery 输出的候选设备变更（增量更新）
* 负责：

    * 连接建立与拆除
    * 握手推进（Transport → App）
    * 心跳与超时
    * backoff 调度
    * stream 并发限制
    * 统一向上抛事件（设备上线/离线、失败原因）

#### 3.3.8.3 状态推进原则（实现规则）

* 状态只能由 SessionManager 推进（单写者），避免竞态
* 所有网络 IO 事件、定时器事件进入同一事件循环（tokio task）
* 状态迁移必须记录原因（用于日志与 UI）：

    * `connect_error`
    * `tls_error`
    * `opaque_fail`
    * `heartbeat_timeout`

#### 3.3.8.4 Session 对象字段定型（权威字段）

每个 `Session(device_id)` 至少包含以下权威字段：

* `device_id`：设备唯一标识，不依赖 IP
* `state`：状态机状态（Discovered/Connecting/.../Online）
* `candidate_addrs`：来自 Discovery 的候选地址池（可频繁更新）
* `selected_addr`：当前拨号使用地址（可为空）
* `transport`：QUIC/TCP 传输句柄（可为空，随状态变化）
* `control_channel`：常驻控制通道（Online 必须存在）
* `limits`：并发、超时、心跳、握手超时等硬限制
* `health`：心跳、rtt、失败计数等健康度指标
* `recent_msg_ids`：短期去重/重放保护（可选但推荐）

不变量：任何剪贴板数据操作必须满足
`state ∈ {AccountVerified, Online}` 且准入判定（`session/admit.rs`）为允许。

---

### 3.3.9 双阶段握手：Transport Handshake + Application Handshake（技术实现）

#### 3.3.9.1 Transport Handshake（QUIC/TLS）

* 尝试使用 QUIC 建立连接：

  * `Connecting -> TransportReady`
* TLS 1.3 由 QUIC 内置完成；实现必须在握手完成后拿到：
  * `peer_device_id`（来自后续 HELLO，但此处可先缓存握手态）
  * `tls_peer_fingerprint = SHA256(SPKI)`（小写 hex）

**TOFU pinning（v1 必做）：**
- 若 trust store 中已存在 `(account_uid, peer_device_id)` 的 pin：
  - 若 `tls_peer_fingerprint` 不一致：立即拒绝连接，抛 `TLS_PIN_MISMATCH`，并上报事件
- 若不存在 pin：
  - 允许继续进入应用握手（HELLO + OPAQUE）
  - 只有当 OPAQUE 成功进入 `AccountVerified` 后，才把该指纹写入 trust store（完成首次 pin）

> 注：OPAQUE 负责“同账号证明”；pinning 负责“同一台设备的连续性防护”。


#### 3.3.9.2 Application Handshake（HELLO + OPAQUE）

在 `TransportReady` 后，通过 Control 通道执行应用握手：

**(1) HELLO**

* Client → Server：发送 `HELLO`（含 `protocol_version`、`device_id`、`account_tag`、capabilities）
* Server 校验：

    * `account_tag` 是否与本机 active account 一致
    * 不一致：发送 AUTH_FAIL { code: "AUTH_ACCOUNT_TAG_MISMATCH" }，随后 CLOSE（并进入 Backoff）


HELLO_ACK 是 HELLO 的成功确认帧，省略不写不代表不存在，协议定义以 3.3.11 为准。

**(2) OPAQUE（账号证明）**

* Client → Server：`OPAQUE_START (ke1)`
* Server → Client：`OPAQUE_RESPONSE (ke2)`
* Client → Server：`OPAQUE_FINISH (ke3)`
* 成功：进入 `AccountVerified`

**(3) AUTH_OK**

* Server → Client：`AUTH_OK`（可含会话参数、限制、对端能力确认）
* 会话进入 `Online`

#### 3.3.9.3 失败处理与退避

* 任一步失败都不得降级为“匿名在线”
* 失败进入 `Backoff`，并记录失败原因
* 对同一 `(device_id, addr)` 连续失败可拉长 backoff，避免被噪声设备拖垮

---

### 3.3.10 连接复用、并发限制、重连与地址变更（技术实现）

#### 3.3.10.1 连接复用（Streams）

在 `Online` 状态下：

* `control_channel`：保持常驻
* `content_stream`：每次 Lazy Fetch 请求新建一个 stream
* `file_stream`：大文件/定向传输单独 stream（后续扩展）

#### 3.3.10.2 并发与资源上限（建议实现为硬限制）

建议至少实现这些限制字段（可配置）：

* 每 peer 最大同时 content streams：例如 4
* 全局最大同时 content streams：例如 16
* 每 peer 最大同时 file streams：例如 1
* 全局最大同时 file streams：例如 4

目的：

* 防止多设备同时粘贴导致资源爆炸
* 防止对端恶意反复拉取

#### 3.3.10.3 心跳与超时

* Control 通道定期发送 `PING`
* 超时策略：

    * 若超过 `heartbeat_timeout` 未收到对端响应：`Online -> Backoff`
* 重连成功后：

    * 退避重置
    * 重新建立 control_channel 并重新握手（HELLO + OPAQUE）

#### 3.3.10.4 地址变化（DHCP / 多网卡）

DiscoveryService 更新 `PeerCandidate.addrs` 后：

* SessionManager 更新 session 的“拨号地址池”
* 若 session 当前在线：

    * 不立刻迁移，避免无意义抖动
* 若 session 断线重连：

    * 按优先级尝试最新 addr（可用 `last_seen` 时间排序）

#### 3.3.10.5 Backoff 调度（指数退避）

实现要点：

* 每个 session 维护 `backoff_step` 与 `next_retry_at`
* 典型序列：1,2,4,8,…,60（秒）
* 成功一次后将 `backoff_step` 清零

---

### 3.3.11 消息类型与错误码

本节定义 ClipBridge 在 **Control 通道** 与 **Data 通道** 中使用的消息类型与错误码规范，用于保证跨设备通信的一致性、可调试性与可扩展性。

---

#### 3.3.11.1 消息通道划分

所有网络消息均隶属于某个通道（Stream / Channel）：

* **Control 通道（必须）**

    * 长连接、低延迟
    * 承载：握手、状态、事件、心跳、错误
* **Content 通道（按需）**

    * Lazy Fetch 拉取正文
* **File 通道（按需，后续扩展）**

    * 大文件/定向传输

> 原则：
> **所有“决定连接状态、权限、会话生死”的消息必须走 Control 通道。**

---

#### 3.3.11.2 Control 通道消息类型

##### A. 握手与认证类

###### `HELLO`

* **方向**：Client → Server
* **用途**：应用层握手起点，声明协议与账号上下文

字段示例：

```json
{
  "type": "HELLO",
  "protocol_version": 1,
  "device_id": "uuid",
  "account_tag": "hex-string",
  "capabilities": ["text","image","file"],
  "client_nonce": "base64"
}
```

---

###### `HELLO_ACK`

* **方向**：Server → Client
* **用途**：确认 HELLO 可继续，进入 OPAQUE

```json
{
  "type": "HELLO_ACK",
  "server_device_id": "uuid",
  "protocol_version": 1
}
```

---

###### `OPAQUE_START`

* **方向**：Client → Server
* **用途**：OPAQUE 第一步（ke1）

```json
{
  "type": "OPAQUE_START",
  "opaque": "base64-bytes"
}
```

---

###### `OPAQUE_RESPONSE`

* **方向**：Server → Client
* **用途**：OPAQUE 第二步（ke2）

```json
{
  "type": "OPAQUE_RESPONSE",
  "opaque": "base64-bytes"
}
```

---

###### `OPAQUE_FINISH`

* **方向**：Client → Server
* **用途**：OPAQUE 第三步（ke3）

```json
{
  "type": "OPAQUE_FINISH",
  "opaque": "base64-bytes"
}
```

---

###### `AUTH_OK`

* **方向**：Server → Client
* **用途**：账号证明成功，会话升级为 AccountVerified / Online

```json
{
  "type": "AUTH_OK",
  "session_flags": {
    "account_verified": true
  }
}
```

---

###### `AUTH_FAIL`

* **方向**：Server → Client
* **用途**：账号证明失败，连接将进入 Backoff

```json
{
  "type": "AUTH_FAIL",
  "code": "OPAQUE_FAILED"
}
```

---

##### B. 会话与状态类

###### `PING`

* **方向**：双向
* **用途**：心跳与存活检测

```json
{
  "type": "PING",
  "ts": 1700000000
}
```

---

###### `PONG`

* **方向**：双向
* **用途**：心跳响应

```json
{
  "type": "PONG",
  "ts": 1700000000
}
```

---

###### `DEVICE_STATUS`

* **方向**：Server → Client
* **用途**：对端状态变化通知（在线/离线/能力变化）

```json
{
  "type": "DEVICE_STATUS",
  "state": "ONLINE"
}
```

---

##### C. 剪贴板元数据类

###### `ITEM_META`

* **方向**：Server → Client
* **用途**：广播新的剪贴板元数据

```json
{
  "type": "ITEM_META",
  "item": {  }
}
```
> item里放ItemMeta
---

##### D. 错误与控制类

###### `ERROR`

* **方向**：双向
* **用途**：通用错误返回（非致命）

```json
{
  "type": "ERROR",
  "code": "PERMISSION_DENIED",
  "message": "Not allowed to fetch content"
}
```

---

###### `CLOSE`

* **方向**：双向
* **用途**：正常关闭会话（非异常）

```json
{
  "type": "CLOSE",
  "reason": "CLIENT_SHUTDOWN"
}
```

---

#### 3.3.11.3 Content / File 通道消息类型

##### GET_ITEM_CONTENT

* **方向**：Client → Server
* **用途**：Lazy Fetch 请求正文

```json
{
  "type": "GET_ITEM_CONTENT",
  "item_id": "uuid",
  "mime": "text/plain"
}
```

---


##### CANCEL

* **方向**：Client → Server
* **用途**：取消正在进行的内容/文件传输

```json
{
  "type": "CANCEL",
  "reason": "USER_CANCEL"
}
```

---

#### 3.3.11.4 错误码设计（统一规范）

错误码采用 **分层前缀 + 语义枚举** 的方式，便于调试与 UI 显示。

---

##### A. 通用错误（GEN）

| 错误码                     | 含义      |
| ----------------------- | ------- |
| `GEN_INVALID_MESSAGE`   | 消息格式错误  |
| `GEN_PROTOCOL_MISMATCH` | 协议版本不兼容 |
| `GEN_INTERNAL_ERROR`    | 内部错误    |

---

##### B. 连接与传输（CONN）

| 错误码            | 含义      |
| -------------- | ------- |
| `CONN_TIMEOUT` | 连接/响应超时 |
| `CONN_CLOSED`  | 对端关闭连接  |
| `CONN_BACKOFF` | 当前处于退避期 |

---

##### C. 安全传输（TLS）

| 错误码                    | 含义            |
| ---------------------- | ------------- |
| `TLS_HANDSHAKE_FAILED` | TLS/QUIC 握手失败 |
| `TLS_PIN_MISMATCH`     | 设备指纹不匹配       |

---

##### D. 账号证明（AUTH / OPAQUE）

| 错误码                         | 含义          |
| --------------------------- | ----------- |
| `AUTH_ACCOUNT_TAG_MISMATCH` | 账号不一致       |
| `OPAQUE_FAILED`             | OPAQUE 验证失败 |
| `AUTH_REVOKED`              | 账号或设备已被撤销   |

---

##### E. 权限与策略（POLICY）

| 错误码                 | 含义       |
| ------------------- | -------- |
| `PERMISSION_DENIED` | 权限不足     |
| `CONTENT_TOO_LARGE` | 内容超过允许大小 |
| `RATE_LIMITED`      | 触发限流     |

---

##### F. 内容与资源（CONTENT）

| 错误码                   | 含义    |
| --------------------- | ----- |
| `ITEM_NOT_FOUND`      | 条目不存在 |
| `ITEM_EXPIRED`        | 条目已过期 |
| `CONTENT_UNAVAILABLE` | 正文不可用 |
| `TRANSFER_CANCELLED`  | 传输被取消 |

---

#### 3.3.11.5 错误码使用原则（必须遵守）

1. **错误码用于程序逻辑，message 仅用于人类阅读**
2. **权限错误不得自动重试**（避免无意义请求）
3. **OPAQUE / AUTH 错误直接进入 Backoff**
4. **所有错误都必须能映射到 Session 状态变化或 UI 提示**

---

#### 3.3.11.6 与 Session / Policy 的关联点

* 握手类错误：

    * 影响 Session 状态迁移（Connecting → Backoff）
* 权限类错误：

    * 不影响 Session 在线状态
    * 仅影响具体请求
* 内容类错误：

    * 影响单个 Stream，不影响 Session

---


### 3.3.12 Wire Format（实现规格：分帧 / bytes 流 / 关联 ID）

本节定义“消息如何在网络上按字节传输”，用于把 **3.3.11 的消息语义**落到可实现的编码规则上。
协议语义以 3.3.11 为准；本节只规定：
- JSON 消息如何分帧（Frame）
- Content/File 如何以 bytes 流传输（不使用 base64 JSON 分块）
- 如何用 msg_id / transfer_id 关联请求与响应，保证可调试性与可扩展性

---

#### 3.3.12.1 总体编码规则（必须遵守）

- JSON 编码：UTF-8
- JSON 字段要求：
  - 未识别字段必须忽略（向后兼容）
  - 需要校验的关键字段缺失 → `GEN_INVALID_MESSAGE`
- v1 不做压缩（后续可在 header 中声明 `content_encoding` 扩展）

---

#### 3.3.12.2 JSON 分帧（CBFrame）

所有 JSON 消息都使用统一分帧：`u32be_len + json_bytes`

- `u32be_len`：4 字节 **大端**无符号整数，表示后续 JSON 字节长度 N
- `json_bytes`：长度为 N 的 UTF-8 JSON

限制（v1 默认）：
- Control 通道单帧最大：1 MiB（超过 → `GEN_INVALID_MESSAGE`）
- Content/File 的“头 JSON 帧”最大：256 KiB（够用且避免滥用）

---

#### 3.3.12.3 通道与连接映射（QUIC 优先，TCP fallback）

##### A. QUIC（推荐）
- **Control 通道**：QUIC 连接建立后，由 Client 打开的**第一个双向 stream**作为 Control。
  - 该 stream 上只传 JSON CBFrame（例如 `HELLO / OPAQUE_* / ITEM_META / ERROR / PING`）
- **Content / File 通道**：每次 Lazy Fetch / 文件拉取都新建一个双向 stream
  - 一个 stream 对应一个传输任务（transfer）
  - stream 内部的传输结构见 3.3.12.5

##### B. TCP fallback（实现简化策略）
- Control：一个 TCP 长连接，使用 CBFrame 传 JSON
- Content/File：每个传输任务单独建立一个 TCP 连接（避免在 TCP 上实现多路复用）
  - 连接建立后第一个 CBFrame 必须是请求头（如 `GET_ITEM_CONTENT`）

> 这样 QUIC 与 TCP 的应用层编码一致：JSON 都用 CBFrame；差异仅在“多路复用由谁负责”。

---

#### 3.3.12.4 关联 ID（msg_id / reply_to / transfer_id）

为保证可调试性与可重试性，v1 统一引入三个 ID（字段缺失按规则处理）：

- `msg_id`：请求消息的唯一 ID（UUID 字符串），由发起方生成
- `reply_to`：响应消息引用对应请求的 `msg_id`
- `transfer_id`：传输任务 ID（UUID 字符串）
  - 对于 Content/File stream，`transfer_id` 必须出现在请求头与响应头中

规则：
- Control 通道：所有**需要响应**的请求都必须带 `msg_id`，响应必须带 `reply_to`
- Content/File：请求头必须带 `msg_id` 与 `transfer_id`，响应头必须带 `reply_to` 与 `transfer_id`

---

#### 3.3.12.5 Content / File bytes 流传输（Wire=B 的核心）

> 重要：3.3.11.3 里出现的 `ITEM_CONTENT_DATA`（base64 分块）属于“语义层/示例表达”。  
> 在 v1 的 Wire=B 中，**实际线上不发送 base64 JSON 分块**，而是使用“头 JSON + 原始 bytes”。

一个 Content/File stream 的标准结构如下：

1) Client → Server：请求头（CBFrame JSON）
2) Server → Client：响应头（CBFrame JSON）
3) Server → Client：原始 bytes（长度由响应头声明）
4) Server：发送完毕后关闭发送方向（FIN）；可选发送尾帧（CBFrame JSON）

---

##### A. 请求头（示例：GET_ITEM_CONTENT）

```json
{
  "type": "GET_ITEM_CONTENT",
  "msg_id": "uuid",
  "transfer_id": "uuid",
  "item_id": "uuid",
  "part": "content",
  "mime": "text/plain"
}
```

约束：

* `part`：v1 取值建议为 `content`（预留后续扩展：thumb / meta-only / file-entry）
* v1 不支持 offset/resume（若出现 offset 字段 → `GEN_INVALID_MESSAGE` 或忽略并视为 0）

##### B. 响应头（成功：CONTENT_BEGIN）

```json
{
  "type": "CONTENT_BEGIN",
  "reply_to": "uuid",
  "transfer_id": "uuid",
  "item_id": "uuid",
  "mime": "text/plain",
  "total_bytes": 12345,
  "sha256": "hex",
  "content_encoding": "identity"
}
```

规则：

* `total_bytes` 必须存在且 >0（允许 0 作为空文本/空文件的特例）
* `sha256` 用于接收端校验与 CAS 去重；校验失败 → `CONTENT_UNAVAILABLE` 或 `GEN_INVALID_MESSAGE`

##### C. bytes 段（Raw Bytes）

* 响应头发出后，服务端立即发送 **`total_bytes` 个原始字节**
* 接收端读取累计字节数达到 `total_bytes` 即视为正文结束
* 不需要逐块 JSON 分帧；进度由“已读 bytes”计算

##### D. 可选尾帧（CONTENT_END）

为增强可调试性，允许在 bytes 段结束后再发送 1 个 CBFrame：

```json
{
  "type": "CONTENT_END",
  "transfer_id": "uuid",
  "ok": true
}
```

v1 中该尾帧为**可选**：实现可以只用 FIN 作为结束标志。

---

#### 3.3.12.6 文件（File）传输与文件列表（v1 规则）v1 采用“**单文件一个 transfer**”的最简规则，避免一次 stream 内多文件分段导致复杂度激增。

* **处理策略**：
* 如果剪贴板包含多个文件或文件夹：
* `ITEM_META` 中必须包含展平后的文件条目列表（`files[]`）。
* **文件夹处理**：v1 Core **不负责** 文件夹的递归遍历或压缩打包。Shell 需将文件夹内的文件展平为文件列表，或 v1 阶段仅支持单文件/文件列表，暂不支持文件夹结构。


* 粘贴时，Shell 需按需对每个 `file_id` 分别发起一次 File transfer（建议 Shell 侧维护一个串行下载队列，避免并发爆炸）。


* **File 请求头示例**：
```json
{
  "type": "GET_FILE",
  "msg_id": "uuid",
  "transfer_id": "uuid",
  "item_id": "uuid",
  "file_id": "uuid"
}

```


* **File 响应头示例**：
```json
{
  "type": "FILE_BEGIN",
  "reply_to": "uuid",
  "transfer_id": "uuid",
  "item_id": "uuid",
  "file_id": "uuid",
  "rel_name": "Photos/a.png",
  "total_bytes": 987654,
  "sha256": "hex",
  "content_encoding": "identity"
}

```


* 随后同样发送 `total_bytes` 原始 bytes。

---

#### 3.3.12.7 取消（CANCEL）与错误返回（ERROR）

* 取消方式（推荐实现）：

  * Client 在同一 Content/File stream 上发送一个 CBFrame：

    ```json
    {
      "type": "CANCEL",
      "transfer_id": "uuid",
      "reason": "USER_CANCEL"
    }
    ```
  * 发送后 Client 关闭本端发送方向；必要时可直接 Reset stream（QUIC）/关闭连接（TCP）

* 服务端处理：

  * 收到 CANCEL 后必须尽快停止发送 bytes
  * 可返回 Control 通道 `ERROR { code: "TRANSFER_CANCELLED" }` 或在该 stream 上返回 `ERROR` 头帧后关闭

错误约束（与 3.3.11.5 原则一致）：

* 权限错误（`PERMISSION_DENIED`）不得自动重试
* 内容错误（ITEM_NOT_FOUND / CONTENT_UNAVAILABLE）只影响该 transfer，不影响 Session

## 3.4 协议与通信流程（Protocol & Communication）

本章描述 ClipBridge 在设备间进行通信时的**协议语义与交互流程**。
本章不重复底层实现细节，所有消息格式、错误码与通道定义以 **3.3.11** 为准。

---

### 3.4.1 协议设计原则

ClipBridge 的通信协议遵循以下原则：

1. **分层清晰**

  * 发现、连接、安全、权限、数据传输各司其职
2. **长会话 + 多路复用**

  * 单个 Session 承载多种逻辑流（Control / Content / File）
3. **默认最小权限**

  * 未完成账号证明或权限判定前，不允许任何剪贴板数据交换
4. **Lazy Fetch**

  * 默认仅同步元数据，正文按需拉取
5. **LAN / WAN 可演进**

  * 协议不依赖具体网络拓扑，仅依赖“可达连接”

---

### 3.4.2 设备发现与连接建立

#### 3.4.2.1 局域网发现（Discovery）

ClipBridge 使用 **mDNS / DNS-SD** 在局域网内广播服务实例。

* **服务类型**

  * `_clipbridge._udp.local`（默认，QUIC）
  * `_clipbridge._tcp.local`（可选 fallback）

* **TXT 记录最小字段**

  * `acct=<account_tag>`
  * `did=<device_id>`
  * `proto=1`
  * `cap=txt,img,file`

**行为说明**

* 设备只处理 `acct` 与当前账号匹配的服务实例
* 不匹配的实例直接忽略
* mDNS 仅用于提供地址与能力线索，不参与任何安全判断

---

#### 3.4.2.2 连接建立（Session Dial）

当发现可用对端后：

1. 本机创建一个 **Session**
2. 尝试使用候选地址建立 QUIC 连接
3. 成功后进入安全传输层握手

连接失败将进入 **Backoff** 状态，并按指数退避重试。

---

### 3.4.3 传输层握手（Transport Handshake）

* 使用 **QUIC + TLS 1.3**
* 握手成功后：

  * 通道加密
  * 防窃听、防篡改
* 此阶段仅保证“通道安全”，不保证账号归属

握手完成后，会话状态进入 `TransportReady`。

---

### 3.4.4 应用层握手与账号证明（Application Handshake）

#### 3.4.4.1 HELLO 阶段

* Client 通过 **Control 通道**发送 `HELLO`
* Server 校验：

  * 协议版本
  * `account_tag` 是否一致

不一致直接返回 `AUTH_ACCOUNT_TAG_MISMATCH` 并关闭会话。

---

#### 3.4.4.2 OPAQUE 账号证明

在 `HELLO` 成功后，双方通过 OPAQUE 协议完成账号证明：

1. `OPAQUE_START`
2. `OPAQUE_RESPONSE`
3. `OPAQUE_FINISH`

成功后：

* 会话升级为 `AccountVerified`
* 进入权限判定阶段

失败后：

* 返回 `AUTH_FAIL / OPAQUE_FAILED`
* 会话进入 `Backoff`

---

### 3.4.5 会话在线与心跳

#### 3.4.5.1 Online 状态

当满足以下条件时，会话进入 `Online`：

* 传输层已加密
* 账号证明成功
* Control 通道可用

#### 3.4.5.2 心跳机制

* Control 通道定期交换 `PING / PONG`
* 连续超时将导致：

  * `Online → Backoff`
  * 后续自动重连

---

### 3.4.6 剪贴板元数据同步

#### 3.4.6.1 元数据广播

当本机剪贴板发生变化：

* 生成 `ITEM_META`
* 通过 Control 通道发送给所有 `Online` 且权限允许的会话

元数据包含：

* item_id
* 类型（文本/图片/文件）
* 大小、摘要、时间戳等

---

#### 3.4.6.2 权限检查

在发送元数据前，必须通过 Policy 判定：

* 是否允许向该设备发送（`share_to_peer`；对端身份未知一律拒绝）

失败返回 `PERMISSION_DENIED`。

---

### 3.4.7 正文拉取（Lazy Fetch）

#### 3.4.7.1 拉取流程

1. 用户在目标设备触发粘贴
2. 客户端通过 **Content 通道**发送 `GET_ITEM_CONTENT`
3. 服务端执行：

  * 权限检查
  * 大小限制检查
4. Server 在 Content 通道先发 CONTENT_BEGIN（CBFrame），随后发送 raw bytes（长度=total_bytes，可分多段），最后发 CONTENT_END（CBFrame）。

---

#### 3.4.7.2 失败情况

* `ITEM_NOT_FOUND`：条目不存在或已过期
* `PERMISSION_DENIED`：权限不足
* `CONTENT_TOO_LARGE`：超出限制
* `TRANSFER_CANCELLED`：被中止

失败仅影响当前 Content 通道，不影响 Session 在线状态。

#### 3.4.7.3 自动预取（Auto Prefetch，仅 text）

为减少“粘贴等待”，当设备收到 `ITEM_META` 后：
- 若 `kind=text` 且 `size_bytes <= text_auto_prefetch_bytes`（默认 1MB），Core **可自动触发一次** `ensure_content_cached(item_id)` 把正文预取到本地 CAS
- 该预取本质仍走 Lazy Fetch 的 `GET_ITEM_CONTENT` 流程，只是由 Core 自动触发，而非用户粘贴触发
- 图片/文件默认不预取（避免无意带宽/磁盘消耗）

---

### 3.4.9 会话关闭与异常处理

#### 3.4.9.1 正常关闭

* 任一方发送 `CLOSE`
* 会话进入 `Offline`
* 不触发退避

#### 3.4.9.2 异常断开

* 连接中断、超时、错误码触发
* 会话进入 `Backoff`
* 按策略重连

---

### 3.4.10 协议一致性说明

* 所有消息类型与错误码定义以 **3.3.11** 为唯一权威
* 本章仅描述**行为与语义**
* 协议扩展应：

  * 保持向后兼容
  * 不破坏现有状态机

---

------

# 4) Rust核心

> **本节已迁移，请勿在此维护。**
>
> **v4 目标架构（唯一权威）**：Core 的目标形态（网络 / 传输 / 存储 / FFI / 协议 / 日志归属）以
> [`docs/architecture-v4.md`](docs/architecture-v4.md) 与 [ADR-012](docs/adr/012-architecture-v4-reset.md) 为准
> （`crates/cb_core` + `crates/cb_core_ffi`：UniFFI 控制面 + 零拷贝 C 数据面）。
>
> **v3 现行实现事实记录**：[`ClipBridge项目核心文档.md`](ClipBridge项目核心文档.md) 的第 4 章（4.0–4.11）
> 已冻结为 **v3 实现态**，仅用于查证现行代码与历史实证，不再作为 v4 规范。
>
> 本文件不保留 §4 副本；两者冲突一律以 v4 为准，避免第二处事实源。

# 5) Windows 外壳

## 5.0 Windows 外壳开发计划总览

### 5.0.1 目标

Windows 外壳在 v1 的职责是把 Core 的“网络/同步/历史/日志”能力产品化，提供：

1. **后台常驻 + 系统级交互**：托盘、全局热键、开机自启（可选）、关窗驻留
2. **历史选择粘贴体验**：类似 Win+V 的呼出小窗（Quick Paste）
3. **主窗口管理能力**：历史/设备/设置/日志（调试与支持）
4. **可诊断与可恢复**：统一日志、状态可视化、失败可重试、降级清晰

### 5.0.2 非目标（v1 明确不做）

* 复杂富文本/应用内私有剪贴板格式的完整支持（先聚焦：文本/图片/文件）
* 云端账号/WAN（v1 仅 LAN 或按核心阶段）
* 多端 UI 一致性（Windows 先跑通；移动端后续）

### 5.0.3 总体架构与分层（必须固定，后续按此迭代）

> **【v4 对齐说明】** “Integration / Core Bridge / Projection+UX”分层继续有效；但 v3 的 `CoreHost` + `clipbridge_core.h` JSON C ABI 在 v4 切换为 **UniFFI 自动生成的强类型异步绑定 + 极窄零拷贝 C 数据面**，`LoggerBridge` 改为消费 Core 的**结构化日志流**（`logs.db` 移出 Core 主边界，由独立轻量日志层承接），Core 不再暴露日志查询 FFI。详见 [architecture-v4.md](docs/architecture-v4.md) §6.1–§6.3。

外壳采用“**服务化（Services）+ 数据投影（Stores）+ 视图模型（VM）**”的结构，避免 UI 直接耦合 FFI 与线程细节。

#### A. 进程与边界

* **Shell（WinUI 3 / .NET）**：UI、系统交互（托盘/热键/剪贴板/自启）、策略与体验层、日志展示
* **Core（Rust DLL / FFI）**：权威数据与状态（历史、CAS/缓存、传输、会话；v3 含日志库，v4 将日志存储剥离出 Core），对外提供 C ABI 与事件回调（v4：UniFFI 控制面 + 零拷贝数据面，见下方 v4 对齐说明）

#### B. 外壳内部三层

1. **Integration Layer（系统集成层）**

* ClipboardWatcher/ClipboardWriter
* HotKeyService
* TrayService
* StartupService（开机自启）
* AppLifecycle（关窗驻留、单实例等）
2. **Core Bridge Layer（核心桥接层）**

* CoreHost（负责 DLL 加载、cb_init/cb_shutdown、FFI API 封装）
* EventPump（把 Core 事件变成 .NET 可消费流）
* LoggerBridge（Shell ILogger → Core 权威日志库）
3. **Projection + UX Layer（投影与体验层）**

* Stores（HistoryStore/PeerStore/TransferStore/LogStore/StatusStore）
* ViewModels（页面/小窗）
* 策略模块（limits、lazy fetch、超限提示、自动拉取、重试与取消）

---

### 5.0.4 里程碑规划（Shell 与 Core 对齐）

> 说明：每个里程碑都给出“交付物/验收标准/测试点”。
> “已具备/无需开发”仅代表当前代码可复用，但仍需在最终集成时通过对应验收。

#### M5.0 外壳工程骨架与工程化基建（已具备/无需开发）

**交付物**

* WinUI 3 工程结构、导航框架、基础依赖注入（DI）约定
* Settings 持久化骨架（LocalSettingsService）
* 多语言与主题切换框架

**验收**

* 运行与打包路径稳定（Debug/Release）
* 设置可读写、主题/语言切换不崩溃

---

#### M5.1 CoreHost 生命周期与降级策略

**交付物**

* `CoreHost`：封装 DLL 加载、`Init(config_json)`、`Shutdown()`、错误码映射
* “Core 不可用”降级：UI 仍可启动，明确提示不可用原因（路径/版本/加载失败码），并禁用依赖 Core 的功能按钮

**验收**

* DLL 存在：Init/Shutdown 可重复运行（至少 50 次循环无泄漏/无崩溃）
* DLL 缺失：UI 启动、托盘与设置可用；核心相关页面显示降级态

**测试点**

* 单元：错误码映射、JSON config 生成
* 集成：Smoke Test（加载 DLL + init + shutdown）

---

#### M5.2 事件模型 → UI 数据流（EventPump + Stores）

**交付物**

* `EventPump`：CoreEventSink 回调接入 → 线程安全队列 → UI Dispatcher
* Stores 投影：

  * `HistoryStore`：历史 meta 列表投影（增量 upsert、分页/排序）
  * `PeerStore`：设备在线/离线与状态投影
  * `TransferStore`：传输进度/失败/取消投影
  * `StatusStore`：核心状态（Running/Degraded/Offline…）与摘要
* 事件关联机制：按 `item_id` / `transfer_id` / `peer_id` 关联 UI 行为

**验收**

* 高并发事件（例如 1 秒 200 条）不会卡 UI、不丢关键状态
* UI 关闭/后台驻留/再次打开后，Stores 仍能正确刷新（必要时通过查询 API 补齐）

**测试点**

* 压测：EventPump 背压策略（队列上限 + 丢弃策略必须明确：丢弃 debug 日志可接受，但不能丢 CONTENT_CACHED/TRANSFER_FAILED）
* 正确性：同一 item 的 meta 更新顺序一致（最终一致）

---

#### M5.3 ClipboardWatcher + Ingest 策略层（limits/提示/本机仅存）

**交付物**

* ClipboardWatcher：捕获系统剪贴板变化 → 生成 snapshot → 调用 `cb_ingest_local_copy`
* 策略层（入口）：

  * 根据 `limits` 判断是否超限
  * 超限提示：仅本机保存（local_only）/仍然同步（force）/取消
  * 可记住选择（按类型）
* 回环防护：Shell 写回剪贴板不会导致再次 ingest（短期指纹忽略）

**验收**

* 文本复制：能生成历史 meta，UI 列表立刻出现
* 超限：提示流程正确；选择 local_only 后不会向外同步
* 写回剪贴板不会产生重复条目

---

#### M5.4 Quick Paste 小窗（类似 Win+V）与 Lazy Fetch 粘贴链路

**交付物**

* `QuickPasteWindow`：顶层小窗（无边框、置顶、失焦关闭、键盘导航）
* `QuickPasteService`：热键 toggle、定位（鼠标/前台窗口）、焦点恢复
* `QuickPasteViewModel`：

  * 最近 N 条历史展示（来自 HistoryStore，必要时调用 `cb_list_history` 补页）
  * Enter 执行：必要时调用 `cb_ensure_content_cached`，等待 `CONTENT_CACHED` → ClipboardWriter 写入
  * 显示下载进度、允许取消（`cb_cancel_transfer`）
* 体验策略（出口）：

  * 写剪贴板失败（占用）重试（短退避，上限 2 秒）后提示用户重试

**验收**

* 热键呼出/关闭稳定；不进入任务栏；失焦自动隐藏
* 选择条目后剪贴板写入成功；大内容触发 Lazy Fetch 并有进度与取消
* 关闭小窗后尽量回到原前台应用（焦点体验可接受）

---

#### M5.5 设备页与连接状态（可视化与操作）

**交付物**

* Devices 页（或等价入口）：显示局域网设备列表、在线/离线、最后见到时间、信任/配对状态
* 操作：

  * 信任/撤销信任（如果核心阶段已提供）
  * 手动刷新/重连（如核心支持）

**验收**

* 设备状态变化在 UI 端 1 秒内可见
* 对异常状态（Backoff/Offline）有明确文案与建议动作

---

#### M5.6 统一日志系统（Core 权威库 + Shell 统一入口）

**交付物**

* **Core 为权威日志库**：持久化 + range 查询 + after_id tail + 清理 + stats
* Shell 侧：

  * `CoreLoggerProvider`（或 Serilog Sink）：把 `ILogger<T>` 写入 Core 日志库
  * `CoreLogDispatcher`：异步队列写入（避免 UI 阻塞与回调递归）
  * LogsPage：按时间范围查询、关键字过滤、tail、导出、按保留期清理（UI 控制 → 调 Core API）
* 保留期策略：启动时/每天一次执行 `delete_before(now - retention)`

**验收**

* Shell/核心日志统一出现在同一日志页，可按时间段与关键字检索
* 高日志量下 UI 不冻结
* 删除 N 天前日志可重复执行且统计正确

---

#### M5.7 权限/自启/后台留存（策略与体验落地）

**交付物**

* 后台留存：

  * Close-to-tray：点 X 默认隐藏到托盘（首次提示可关闭）
  * “退出”必须可明确终止进程（托盘菜单）
* 全局热键冲突处理：注册失败提示 + 改键入口
* 自动启动：

  * MSIX 场景使用系统认可的启动机制（StartupTask 或等价方案）
  * 尊重用户禁用（不能强行恢复）
* 统一状态提示：通知权限关闭/自启被禁用/热键占用等都可诊断

**验收**

* 关窗不退出、托盘可控；退出流程完整释放（注销热键、停 watcher、core_shutdown）
* 自启开关状态与系统一致（禁用时 UI 能解释原因）

---

#### M5.8 打包发布与回归测试

**交付物**

* MSIX 打包配置、版本号、升级路径
* 最小回归测试清单（手工 + smoke 自动化）：

  * Core init/shutdown
  * 剪贴板 ingest
  * QuickPaste 粘贴链路
  * 日志查询/清理
  * 托盘/热键/自启

**验收**

* Release 包可在干净系统安装/卸载/升级
* 回归测试全通过

---

## 5.1 系统集成（Integration）

> 目标：把“Core（权威）+ Shell（体验）”在生命周期、目录、配置、异常降级上完全定义清楚。

### 5.1.1 进程生命周期与状态机

定义 Shell 侧状态机（对 UI 与策略层暴露）：

* `CoreState = NotLoaded | Loading | Ready | Degraded | ShuttingDown`
* 进入 Ready 条件：CoreHost.Init 成功 + EventPump 启动 + 基础查询（如 status）通过
* Degraded 条件：

  * DLL 缺失 / 入口函数缺失
  * Init 失败（错误码/异常）
  * 运行中致命错误（例如事件回调异常连续 N 次）

行为约束：

* **所有 UI 功能必须依赖 CoreState** 决定可用性（禁用而不是崩溃）
* Degraded 时仍允许：设置/语言主题/托盘/退出

### 5.1.2 目录与数据位置（必须统一）

统一由 Shell 生成并注入 CoreConfig（你已把 limits 等打包在 config_json，这里继续沿用）：

* `app_data_dir`（Shell 自己的设置与缓存）
* `core_data_dir`（Core DB/CAS/日志根目录）
* `log_dir`（可作为 core_data_dir 子目录，也可显式传入）

约束：

* **Core 只能写 core_data_dir/log_dir**，不允许写当前工作目录
* 删除与清理操作（Prune/Retention）必须只作用于 core_data_dir 内部

### 5.1.3 CoreHost：FFI 封装原则

> **【v4 对齐说明】** `CoreHost` 作为 Shell 侧唯一 FFI 封装入口继续保留；但 v4 下 P/Invoke 手写绑定改为 **UniFFI 自动生成的强类型异步绑定**，大载荷改走零拷贝 C 数据面，日志 API 组迁出 Core（由独立日志层承接）。见 [architecture-v4.md](docs/architecture-v4.md) §6.1–§6.3 与 [ADR-012](docs/adr/012-architecture-v4-reset.md)。

* Shell 内部禁止直接到处 P/Invoke；统一走 `CoreHost`（或 `CoreApi`）
* `CoreHost` 必须提供：

  * `Init(CoreConfig cfg)`：返回 Result（错误码、错误信息、可诊断字段）
  * `Shutdown()`
  * API 组：History、Transfer、Peers、Logs（按模块分 partial class/接口；`Logs` 仅 v3，v4 迁出 Core）
* 所有 FFI 返回的指针内存释放必须在一处集中管理（避免泄漏与重复 free）

### 5.1.4 降级与诊断（“可解释失败”）

在 UI 侧定义统一的诊断模型 `CoreDiagnostics`：

* DLL 路径、版本（如可读）、加载错误码
* 最近一次 init 错误摘要
* 当前 core_data_dir/log_dir
* “复制诊断信息”按钮（便于发 Issue）

---

## 5.2 把 Core 事件模型变成 UI 可用的数据流（EventPump + Stores）

> 目标：UI 不直接消费“回调”，而是消费“稳定的数据投影 + 可订阅的事件流”。

### 5.2.1 事件接入与线程模型

约束必须写死：

* Core 回调线程 ≠ UI 线程
* 回调里禁止做耗时工作（IO/JSON 大解析/调用回 Core 的同步 API）

推荐实现：

* 回调函数只做三件事：

  1. 复制原始 json 字符串（或复制字节）
  2. push 到 `Channel<string>` / lock-free queue
  3. 返回
* 后台 `EventPumpWorker` 负责：

  * JSON 解析（可分级：关键事件优先）
  * 写入 Stores（投影更新）
  * 触发 UI Dispatcher 通知（ObservableCollection/INotifyPropertyChanged）

### 5.2.2 Stores 投影模型（UI 的唯一数据源）

#### HistoryStore

* Key：`item_id`
* 字段：type、preview、source、size、timestamp、pin/lock、cached_state（Ready/NeedsDownload/Downloading/Failed）
* 操作：

  * `UpsertMeta(meta)`
  * `MarkTransferProgress(item_id, …)`
  * `MarkCached(item_id, local_ref)`
  * `QueryPage(sort, filter, offset, limit)`

#### TransferStore

* Key：`transfer_id`
* 字段：item_id、progress、state、error、started_at
* 操作：

  * `Start(transfer_id, item_id)`
  * `UpdateProgress(transfer_id, p)`
  * `Complete(transfer_id)`
  * `Fail(transfer_id, err)`
  * `Cancel(transfer_id)`

#### PeerStore / StatusStore（同理）

* Online/Offline/Backoff、last_seen、display_name、trust_state

> 重要：Stores 是“状态”，EventPump 是“变化”。UI 页面只绑定 Stores；需要一次性事件（弹窗/提示音）时，再订阅 EventPump 的“UI 事件通道”。

### 5.2.3 事件关联与等待模式（用于 Lazy Fetch）

提供一个 `CoreAwaiter`（或 `TransferAwaiter`）帮助 VM 写出可控流程：

* `Task<LocalContentRef> WaitContentCachedAsync(transfer_id, timeout, cancellationToken)`
* 内部监听 `CONTENT_CACHED` 与 `TRANSFER_FAILED`
* 支持取消：用户点取消 → 调用 `cb_cancel_transfer` + 取消等待任务

这样 QuickPaste/详情页的“确保内容可用”就不需要自己写一堆事件匹配逻辑。


-----

## 5.3 剪贴板采集与入口策略层（ClipboardWatcher + Ingest Policy）

> **【v4 对齐说明 · 策略真相源归 Core】** 下方“进入 Core 之前完成所有 UX / 策略决策”是 v3 口径。v4 要求**采集/共享开关、软硬限额、设备规则、GC 配额、首连信任策略等业务策略唯一持久化在 Core（`profile_policy` / `trusted_peers`）并支持运行时热更新**；Shell 的 `ClipboardWatcher` / `IngestPolicy` 只负责**系统剪贴板适配与交互呈现 / 提示**，不得保存业务影子开关，UI 通过 Command 修改、从 State / Event 渲染（单向数据流）。见 [architecture-v4.md](docs/architecture-v4.md) §6.4 与 §1.2。交互规格（§5.3.5–§5.3.8）仍作为 UX 参考。

### 5.3.1 目标

把系统剪贴板变化转化为 Core 可同步的“本地复制事件”，并在 **进入 Core 之前**完成所有 UX/策略决策（limits、提示、local_only/force、忽略规则、节流）。

### 5.3.2 组件与职责边界

* **ClipboardWatcher（监听）**

  * 监听系统剪贴板变化事件
  * 异步读取剪贴板数据（文本/图片/文件列表）
  * 生成 `ClipboardSnapshot`（含 kind、size、preview、payload 引用）
  * 调用 `IngestPolicy.Decide(snapshot)` 产出 `IngestDecision`
  * 若决策允许：调用 `CoreHost.IngestLocalCopy(decision.snapshot_json)`
* **IngestPolicy（策略层）**

  * 依据 Settings + limits + 上下文（前一次写回、最近重复等）做决策
  * 输出三类结果：Allow（default/force/local_only）、AskUser、Deny
* **ClipboardWriter（写回）**

  * 把已准备好的本地内容写入系统剪贴板
  * 与 Watcher 共享回环防护机制（短期指纹忽略）

### 5.3.3 输入数据模型

`ClipboardSnapshot`（Shell 内部模型，供策略层决策）应至少包含：

* `Kind`: Text | Image | Files
* `EstimatedSizeBytes`
* `PreviewText`（文本截断/文件名摘要/图片尺寸）
* `Fingerprint`（用于去重与回环防护：hash/路径集合 hash 等）
* `CapturedAtUtc`
* `RawPayloadRef`（可选：图片临时编码路径、文件路径列表、文本本体）

### 5.3.4 策略输出模型

`IngestDecision`：

* `Action`: Allow | AskUser | Deny
* `ShareMode`: default | local_only | force（仅当 Allow/AskUser 选择后）
* `Reason`: OverLimit | Duplicate | SelfWriteback | Unsupported | UserDenied
* `RememberKey`（用于“记住选择”按类型/大小档位）

### 5.3.5 limits 与超限提示策略（必须落地）

#### 策略规则（默认值可调）

* Text：若 `size > TextSoftLimitBytes` → AskUser
* Image：若 `size > ImageSoftLimitBytes` → AskUser
* Files：若 `sum(size) > FileSoftLimitBytes` 或单文件超限 → AskUser

#### AskUser 的 UI 交互（最小可用）

提示必须包含：

* 内容类型与大小、预览摘要
* 三个动作：

  * “仅本机保存”（local_only）
  * “仍然同步”（force）
  * “取消”（Deny，不 ingest）
* 可选勾选：

  * “记住对此类型的选择”（写入 Settings）

> 约束：提示不阻塞消息线程；Watcher 只发起 UI 请求，决策通过异步回调返回。

### 5.3.6 去重与节流（必须写死的规则）

* **去重窗口**：同 fingerprint 在 `DedupWindowMs` 内重复出现 → Deny（Reason=Duplicate）
* **节流**：剪贴板变化过于频繁时（如 1 秒 > N 次）：

  * 先只保留最后一次事件
  * 或对 progress/频繁类型进行降采样
* **回环防护**（与 Writer 协作）

  * Writer 写回后记录 `lastWriteFingerprint + lastWriteAt`
  * Watcher 在短窗口内若命中 fingerprint → Deny（Reason=SelfWriteback）

### 5.3.7 Unsupported 类型的处理

当剪贴板内容不属于 v1 支持类型：

* Deny（Reason=Unsupported）
* 可选：写一条 Warn 日志（统一进入 Core 权威日志库）

### 5.3.8 验收标准与测试

* 文本复制：在 UI 历史中出现条目（以 meta 事件驱动为准）
* 超限：必定出现提示；选 local_only 不触发对外同步（以 Core 状态/事件为准）
* 写回剪贴板：不产生重复条目（回环防护有效）
* 连续复制压测：UI 不冻结；事件队列不爆；关键事件不丢

---
## 5.4 读取内容与写入系统剪贴板

本节定义 **平台外壳（Shell）如何基于 `ItemMeta` 获取正文内容，并将其写入系统剪贴板**。
该流程是所有 UI 行为（主页、历史列表、Quick Paste 小窗）的底层依赖。

### 5.4.1 设计目标与约束

* Shell 不直接处理网络、去重或缓存一致性；
* Shell 不解析或拼装远端协议数据；
* Shell 只通过 Core 提供的接口与事件获取内容；
* Shell 写入系统剪贴板的输入 **必须是 `LocalContentRef`**。

---

### 5.4.2 Shell 侧内容状态模型（实现级）

对于每一条 `ItemMeta`，Shell 在本地维护如下状态之一：

* **MetaOnly**

  * 仅持有 `ItemMeta`；
  * 尚未向 Core 请求正文内容。

* **Fetching**

  * 已向 Core 发起正文/文件请求；
  * 等待 `LocalContentRef` 事件返回。

* **Ready**

  * 已收到 `LocalContentRef`；
  * 对应内容已在本机可用，可写入系统剪贴板。

该状态模型仅存在于 Shell 内部，不向 Core 暴露。

---

### 5.4.3 触发正文读取的时机

Shell 在以下情况下可以或必须触发正文读取：

1. **用户在 UI 中选中某条内容**

* 主页当前条目
* 历史列表点击
* Quick Paste 小窗中选中
2. **用户即将执行粘贴 / 保存 / 导出**

* 若状态非 Ready，必须先拉取正文
3. **Shell 收到远端 ItemMeta**

* 仅进入 MetaOnly 状态
* 不自动拉取正文

---

### 5.4.4 正文读取流程（Shell → Core）

当 Shell 决定读取正文时，执行以下流程：

1. 根据 `ItemMeta.kind` 判断类型：

* `text / image`：调用
  `ensure_content_cached(item_id, mime, mode)`
* `file`：对 `files[]` 中的每个 `file_id` 调用
  `ensure_file_cached(item_id, file_id, mode)`

2. Shell 将该条目状态置为 **Fetching**；

3. Shell 不阻塞 UI，不轮询，不假定同步返回；

4. Shell 等待 Core 通过事件回调返回 `LocalContentRef`。

---

### 5.4.5 接收 LocalContentRef 与状态更新

当 Shell 收到 Core 发出的 `CONTENT_CACHED`（或等价）事件时：

1. 校验 `item_id / file_id` 与当前请求是否匹配；
2. 将对应条目状态置为 **Ready**；
3. 缓存 `LocalContentRef` 供后续使用。

---

### 5.4.6 写入系统剪贴板

当条目状态为 **Ready** 时，Shell 按类型写入系统剪贴板：

* **text**

  * 使用 `LocalContentRef.text_utf8`
* **image**

  * 从 `LocalContentRef.local_path` 读取图片数据
  * 写入系统剪贴板图像格式
* **file**

  * 将 `LocalContentRef.local_path`（或路径列表）
    写入系统剪贴板文件列表格式

Shell **不得**：

* 在未 Ready 时写入占位数据；
* 使用非 Core 管理的外部路径；
* 直接复用远端来源路径。

---

### 5.4.7 与 Quick Paste 的关系

* Quick Paste 仅负责 **UI 选择与触发**
* 实际内容读取与剪贴板写入逻辑，**全部复用本节流程**
* Quick Paste 不拥有独立的数据流或缓存逻辑

---
## 5.5 Quick Paste 呼出小窗

### 5.5.1 目标

提供一个可通过全局热键呼出的顶层小窗（类似 Win+V 的历史选择与粘贴），支持“键盘优先”的历史选择与粘贴；对大内容按 Lazy Fetch 拉取并显示进度，可取消。

### 5.5.2 交互规格（必须严格定义）

#### 呼出/关闭

* 热键：用户可配置；默认提供一个不与系统冲突的组合键
* 行为：Toggle（显示则隐藏，隐藏则显示）
* 关闭触发：

  * Esc
  * 失去焦点（Deactivated）
  * 点击窗外
  * 粘贴成功后可配置：自动关闭（默认关闭）

#### 键盘导航

* ↑/↓：选择条目
* Enter：执行“复制到系统剪贴板”（必要时先 EnsureCached）
* Ctrl+F：聚焦搜索框（可选）
* Tab：搜索框与列表切换焦点（可选）

### 5.5.3 窗口行为与样式约束

* 顶层窗口、无标题栏、圆角、阴影（符合现代 Windows）
* 不出现在任务栏，不进入 Alt-Tab（ToolWindow 行为）
* 显示时置顶（Topmost），隐藏时释放置顶
* 自动定位策略：以鼠标位置为锚点，避免遮挡光标

* 焦点恢复：

  * 显示前记录前台 hwnd
  * 关闭后尝试恢复前台（允许失败，但必须“尽力而为”）

### 5.5.4 数据源策略（快开窗 + 可搜索）

* 打开瞬间：使用 `HistoryStore` 的“最近 N 条”立即渲染（避免阻塞）
* 后台刷新：调用 `cb_list_history` 拉取补齐（可分页）
* 搜索：

  * 输入变化后 debounce（例如 200ms）
  * 调用 `cb_list_history(query_json)` 进行过滤
  * 搜索结果与 Store 结果合并规则必须明确（建议：搜索态只显示查询结果）

### 5.5.5 粘贴链路（EnsureCached → 写剪贴板）

QuickPaste 的执行链路不得单独实现，和历史页面一样（见 5.4）。
行为约束：

* NeedsDownload：显示下载进度与可取消（若核心支持 cancel）
* 成功写入剪贴板后：按设置决定是否自动关闭小窗；关闭后尽力恢复前台焦点
* 写入失败（剪贴板占用）：按统一命令的重试与提示规则执行，不得额外弹窗阻塞用户输入


#### 执行流程（Enter）

1. 若 Ready：ClipboardWriter 写入 → 成功后（可选）关闭小窗
2. 若 NeedsDownload：

* 调用 `cb_ensure_content_cached(req_json)` 得到 transfer_id
* 进入 Downloading，订阅 TransferStore 的进度
* 等待 `CONTENT_CACHED(transfer_id)`：

  * 成功：ClipboardWriter 写入
  * 失败：Failed（显示原因）
3. 取消：

* 调用 `cb_cancel_transfer(transfer_id)`
* UI 状态回到 NeedsDownload 或标记 Cancelled（v1 可并入 Failed/NeedsDownload）

#### 写剪贴板失败处理（占用/冲突）

* 自动重试（短退避，上限 2 秒）
* 仍失败：显示“剪贴板被占用”并提供“重试”按钮
* 必须保证：失败不触发重新下载（只重试写入）

### 5.5.6 UI 结构占位（留出设计空间）

QuickPasteWindow 建议拆为三块区域：

* 顶部：SearchBox + 小型状态指示（在线设备数/暂停监听）
* 中部：历史列表（每项：类型图标、预览、来源设备、时间、状态徽标）
* 底部：提示行（快捷键帮助、错误提示、下载进度条）

> 视觉与交互细节可迭代，但窗口行为/状态机/快捷键必须先固定。

### 5.5.7 验收标准与测试

* 热键稳定呼出/隐藏；失焦自动隐藏
* 搜索可用；列表滚动不卡顿（至少 500 条）
* Lazy Fetch 可显示进度并可取消
* 写回剪贴板不产生重复 ingest（回环防护验证）
* 多显示器定位正常（至少主副屏）

---

## 5.6 统一日志系统（Core 权威库 + Shell 统一入口）

> **【v4 对齐说明 · `logs.db` 剥离 Core】** 下方“Core 作为日志权威库”是 v3 现状。v4 将 `logs.db` 剥离出 Core 主边界至**独立轻量日志层 / 宿主侧**（如 `cb_log_store`）；Core 仅通过单一结构化日志流回调输出日志，**不再暴露日志查询 / 分页 / 删除 / 统计 API**。本节的日志页能力（检索、Tail、过滤、保留期、导出）继续作为 UX 参考，由独立日志层承接。见 [architecture-v4.md](docs/architecture-v4.md) §6.3 与 §1.2。

### 5.6.1 目标

* Core 作为日志权威库：持久化、查询、tail、清理、统计
* Shell 统一使用 `ILogger` 写日志，最终落入 Core 日志库
* Logs 页面提供“排障级”管理能力：时间段检索、关键字过滤、导出、保留期清理

### 5.6.2 统一日志事件模型（Schema）

最少字段：

* `id`（单调递增）
* `ts_utc`
* `level`（Trace/Debug/Info/Warn/Error/Critical）
* `component`（Core/Shell）
* `category`（稳定前缀：Shell.Tray、Shell.Overlay、Core.Net…）
* `message`
* `exception`（可空）
* `props_json`（可空：transfer_id、item_id、peer_id、窗口状态等）

### 5.6.3 Shell 写入路径（ILogger → Core）

* 提供 `CoreLoggerProvider`（或 Serilog Sink）作为唯一入口
* Provider 内部必须：

  * 物化消息与异常（避免对象生命周期问题）
  * 入队到 `CoreLogDispatcher`（有界队列，丢弃策略仅允许丢 Trace/Debug）
  * 后台批量调用 `cb_logs_write`
* Core 不可用时的策略（v1 必须定死其一）：

  * 方案 A：丢弃 Shell 日志但记录计数并提示（简单）
  * 方案 B（推荐）：写一个 Shell fallback rolling file，仅用于 Core 未加载阶段排障

### 5.6.4 Logs 页面能力（管理功能）

* 时间范围查询：start/end + 分页
* Tail：after_id 增量追加
* 过滤：

  * 最小级别 level_min
  * 关键字 like（message/category/exception 统一语义）
* 管理：

  * 删除 N 天前日志（调用 `delete_before`）
  * 导出 CSV（对当前查询结果）
  * Stats：总条数、磁盘占用（如核心提供）

### 5.6.5 保留期策略（Retention）

* 设置项：`LogRetentionDays`
* 执行策略：

  * 应用启动后执行一次清理
  * 之后每日执行一次（或每次启动足够，v1 可选）
* 约束：清理必须只作用于 core_log_dir，不影响其它数据

### 5.6.6 验收

* Shell 与 Core 日志同屏可检索
* Tail 不卡 UI，持续 10 分钟无内存膨胀（设定最大缓存条数）
* 清理操作可重复执行且 stats 正确

-----

## 5.7 权限、自动启动与后台留存（Policy + UX）

### 5.7.1 目标

在不引入“不可控后台行为”的前提下，实现可诊断、可配置、可关闭的系统级运行能力：

* 后台留存（Close-to-tray）
* 全局热键（可配置、可冲突处理）
* 自动启动（尊重用户与系统禁用）
* 通知与提示（可降级）

### 5.7.2 权限与系统能力边界（v1 固定约束）

#### 剪贴板读写

* 不做运行时权限弹窗假设；以“失败可恢复”为策略核心：

  * 写入失败（占用）→ 重试 + 退避 + 明确提示
  * 读取失败（瞬时）→ 记录日志 + 延迟重试

#### 全局热键

* 必须处理“注册失败/被占用”：

  * UI 提示原因（可能被其它应用占用）
  * 提供“修改快捷键”入口
  * 不得静默失败

#### 通知（Toast/AppNotification）

* 通知可被用户在系统设置中关闭：

  * 检测不到/发送失败时，降级为应用内提示（InfoBar/状态条）
  * 不将通知作为关键流程的唯一通道（例如失败必须在 UI 可见）

### 5.7.3 后台留存（Close-to-tray）状态机

#### 用户可配置策略（Settings）

* `CloseBehavior`：

  * `MinimizeToTray`（默认）
  * `ExitApp`
* `ShowFirstCloseHint`：首次触发 MinimizeToTray 时是否提示

#### 行为规范

* 点击窗口关闭（X）：

  * 若 `MinimizeToTray`：取消关闭 → Hide 主窗口 → 保持进程存活与托盘
  * 若 `ExitApp`：走统一退出流程（见 5.6.6）
* 托盘行为：

  * 单击：可配置为显示/隐藏主窗口（默认显示）
  * 双击：显示主窗口（可选）

#### 体验要求

* 首次 Close-to-tray 必须提示用户发生了什么，并提供“下次直接退出”的设置入口
* 用户必须能明确退出（托盘菜单“退出”始终可见）

### 5.7.4 自动启动（Startup）策略

#### Settings

* `StartupEnabled`：用户开关
* `StartupState`：只读状态（Enabled/Disabled/DisabledByUser/NotSupported/Unknown）

#### 启用流程

* 用户打开开关时：

  * Shell 调用系统认可的启动机制请求启用
  * 根据返回状态更新 UI
  * 若状态为 DisabledByUser：提示“系统已禁用，请到启动应用/任务管理器启用”

#### 禁用流程

* 用户关闭开关时：

  * Shell 触发禁用（或标记为 Disabled）
  * UI 立即反映状态

#### 约束

* 必须尊重用户禁用（DisabledByUser 不得自动恢复）
* 不支持的环境（未打包/无 AppIdentity）必须给出明确状态与解释

### 5.7.5 热键管理（Hotkey Management）

#### Settings

* `HotkeyToggleQuickPaste`：快捷键定义（默认值产品化后确定）
* `HotkeyEnabled`：总开关

#### 注册与冲突处理

* 应用启动/设置变更时尝试注册
* 注册失败：

  * 状态条给出提示
  * 快捷键设置页显示冲突并要求用户修改
  * 不应频繁重试造成系统负担（指数退避或仅用户触发重试）

#### 生命周期

* 进入后台留存：热键保持有效
* 退出流程：注销热键，防止残留

### 5.7.6 统一退出流程（必须唯一）

退出触发来源：

* 托盘菜单“退出”
* 主窗口“退出”按钮（可选）
* CloseBehavior=ExitApp 时点 X

退出流程顺序（固定）：

1. 关闭 QuickPasteWindow（若打开）
2. 停止 ClipboardWatcher（避免退出时仍 ingest）
3. 注销 HotKey
4. Flush 并停止日志写入队列（CoreLogDispatcher 停止接收）
5. `CoreHost.Shutdown()`（确保写盘收尾）
6. 释放托盘资源并退出进程

验收：

* 退出后无后台残留进程
* 重启应用不出现“上次未正常关闭导致状态异常”（若出现必须可自恢复）

### 5.7.7 诊断与可见性（用户能理解）

* Settings 页面应显示：

  * CoreState（Ready/Degraded）
  * StartupState（Enabled/Disabled/DisabledByUser…）
  * HotkeyState（Registered/Conflict/Disabled）
  * 当前 data_dir/log_dir（只读）
* 提供“复制诊断信息”按钮：

  * 包含版本、路径、状态、最近错误摘要

### 5.7.8 验收与测试

* Close-to-tray：点 X 后仍可通过托盘恢复窗口，功能持续工作
* Exit：托盘退出后进程完全结束、资源释放
* 自启：开启后重启系统能自启动；用户禁用后应用不能强行恢复
* 热键：冲突必提示；改键后可恢复注册
* 通知禁用：关键提示仍可通过 UI 看见

---

## 5.8 UI 规划与页面规格

### 5.8.1 目标

将 v1 的 UI 以“可实现、可测试、可迭代设计”的方式规格化，统一信息架构与交互规则，并与 Stores 数据投影对齐。

### 5.8.2 信息架构（IA）

主窗口以左侧导航栏（NavigationView）组织：

* Home（主页）
* History（历史）
* Devices（设备）
* Logs（日志）
* Settings（设置）

QuickPasteWindow 独立于主窗口导航（顶层小窗），但共享 Stores 与命令。

### 5.8.3 主页页面规格（Home / Dashboard）

#### 5.8.3.1 目标

主页作为“剪贴板共享控制台（Dashboard）”，提供三类能力，并严格避免与 History/Devices/Settings 页面功能重复：

1. **核心交互优先**：以“最近元数据横向卡片条”为第一视觉焦点，支持“选中即写剪贴板”、自动跟随新元数据、锁定/删除等高频操作。
2. **可操作的文字摘要**：以文字指标呈现共享策略、缓存/传输/开关状态，并提供一键动作（暂停采集/暂停分享/清空缓存等）。
3. **图表化态势感知**：展示核心提供的缓存与网络占用随时间变化（轻量图表，便于判断系统是否正常工作）。

#### 5.8.3.2 页面布局（自上而下三段式）

主页采用固定三段式布局（自适应宽度，垂直滚动仅在小屏时启用）：

A) **顶部：Recent Items 横向卡片条（核心功能区）**
B) **中部：文字数据与操作区（状态与控制）**
C) **底部：图表区（Cache + Network）**

> 主页不展示日志摘要；日志相关信息仅在 Logs 页面用于调试与排障。

---

#### 5.8.3.3 顶部：Recent Items 横向卡片条（选中即写剪贴板）

##### 5.8.3.3.1 可见条目与“显示全部历史”

* 默认显示最近 **10** 个历史元数据条目（按时间倒序，最新在最前）。
* 横向列表尾部固定一个“查看更多历史…”卡片/按钮：

  * 点击后跳转到 `History` 页面，并定位到最新条目（顶端）。

##### 5.8.3.3.2 卡片信息结构（统一模板）

每张卡片必须包含以下信息（避免 UI 各处不一致）：

* **主区域（Preview）**

  * Text：显示前 1–2 行（80–120 字截断）
  * Image：显示缩略图占位（可先不做真实缩略图）+ 分辨率（如 1920×1080）
  * Files：显示首个文件名 + “+N”文件数摘要
* **副区域（Meta）**

  * 来源设备名（peer display name / alias）
  * 时间（相对时间，如 “2 min ago”，悬停显示绝对 UTC/本地时间）
* **状态区域（State badge）**

  * Ready / NeedsDownload / Downloading(含进度) / Failed(含短错误摘要)
  * 可选：大小（如 2.3 MB）

##### 5.8.3.3.3 卡片右上角操作按钮（Lock / Delete）

每张卡片右上角提供两个小按钮：

1. **Lock（锁定）**

  * 锁定后进入 `SelectionMode=Locked`：系统剪贴板始终保持锁定条目内容，不受新元数据影响。
  * 再次点击解除锁定：回到 `SelectionMode=FollowNewest`（默认行为，简单且符合直觉）。
  * 锁定状态在卡片上必须有明显视觉标识（锁图标高亮/徽标）。

2. **Delete（删除）**

  * 默认执行 **Local Delete（本机删除/隐藏）**：仅本机 UI 不再显示该条元数据；不影响其它设备。
  * 右键菜单（或二次确认）提供 **Delete everywhere（全局删除 / Tombstone）** 占位（vNext；v1 可不实现，但 UI/文档预留）。
  * 若被删除条目处于 Locked：

    * 自动解除锁定，并切换到最新条目（FollowNewest）并写剪贴板（确保状态一致）。

> 删除语义的 v1 目标：先实现“本机隐藏”，不引入跨设备一致性复杂度；全局删除作为未来里程碑采用 Tombstone + GC（详见后续删除体系章节）。

##### 5.8.3.3.4 选择模式（SelectionMode）与自动跟随规则

主页卡片条必须实现明确的选择模式，以定义“新元数据到达时是否抢占选中与剪贴板内容”。

* `FollowNewest`（默认）

  * 当前选中始终指向最新条目。
  * 新元数据到达：自动切换选中到新条目，并将新条目写入系统剪贴板。
* `Manual`（v1 可选，若不做则省略）

  * 用户显式选择非最新条目后进入。
  * 新元数据到达：列表更新但不抢占选中与剪贴板；可显示“New”提示，允许用户一键回到 FollowNewest。
* `Locked`

  * 用户锁定某条目进入。
  * 新元数据到达：不改变剪贴板内容；列表仍可更新并展示新条目，但选中保持锁定项。

v1 最小落地要求：

* 必须实现 `FollowNewest` 与 `Locked`。
* `Manual` 可作为 v1.1 增强；若暂不实现，则用户任何一次选择都视为 FollowNewest 的“最新提交”，并在新元数据到达时继续自动跟随。

##### 5.8.3.3.5 “选中即写剪贴板”的提交（Commit）规则（防抖与可控性）

为避免用户滑动过程中造成剪贴板高频抖动，规定“选中提交（commit）”时机：

* **触控/拖拽横向滑动**：在 `PointerUp`（松手）后，以“视口居中卡片”为最终选中，触发写剪贴板。
* **鼠标滚轮/触控板滚动**：滚动停止后 debounce 150–250ms，以“最接近居中的卡片”为选中，触发写剪贴板。
* **键盘左右键**：每次按键立即提交选中并写剪贴板。

提交选中的副作用：

* 更新选中视觉效果（Selected 状态）
* 触发“写剪贴板链路”（详见 5.7.3.3.6）

##### 5.8.3.3.6 写剪贴板链路（复用 QuickPaste：EnsureCached → ClipboardWriter）

主页卡片条写剪贴板必须复用 QuickPaste 的同一套命令与等待机制，避免逻辑分叉。

统一命令：`ApplySelectedToClipboard(item_id)`

执行规则：

1. 若条目状态为 `Ready`：直接调用 `ClipboardWriter.Write(item)` 写入系统剪贴板。
2. 若状态为 `NeedsDownload`：

  * 调用 Core：`cb_ensure_content_cached(item_id)` 获取 `transfer_id`
  * UI 状态进入 Downloading，并从 `TransferStore` 订阅进度
  * 等待 `CONTENT_CACHED(transfer_id)`：

    * 成功：写入系统剪贴板，条目状态变为 Ready
    * 失败：条目状态变为 Failed，保留“重试”入口（再次选中即可重试）
3. 若用户在 Downloading 过程中切换选中到另一个条目：

  * 若 Core 支持取消：调用 `cb_cancel_transfer(old_transfer_id)`，再对新条目执行 ensure
  * 若不支持取消：允许旧 transfer 在后台完成，但 UI 仅跟随当前选中条目展示进度（避免混乱）

写入失败处理（剪贴板被占用）：

* 自动重试（短退避，上限 2 秒）
* 仍失败：在中部文字区显示非阻塞提示（如“剪贴板被占用，稍后重试或再次选择”），并记录日志（进入 Core 权威日志库）。

##### 5.8.3.3.7 新元数据到达时的自动写剪贴板规则

当 Core 产生新元数据（新条目进入 HistoryStore）时：

* 若 `SelectionMode=FollowNewest`：自动选中新条目并触发 `ApplySelectedToClipboard(new_item_id)`
* 若 `SelectionMode=Locked`：只更新列表，不触发写剪贴板

---

#### 5.8.3.4 中部：文字数据与操作区（状态与控制）

##### 5.8.3.4.1 必要状态字段（必须可见）

中部区域用于呈现“与控制直接相关”的文字状态，至少包含：

* Sharing（共享策略摘要）

  * 当前启用共享的目标设备数（Outbound）/允许接收的设备数（Inbound）
  * 共享模式说明：v1 为“设备 allowlist（默认圈子 Default 的子集）”；vNext 支持 Sharing Circles（伏笔）
* Local Resources（本机资源）

  * Cache 当前大小（来自 Core stats）
  * Active transfers 数量（来自 TransferStore）
* Toggles（全局开关）

  * Clipboard Capture：ON/OFF（是否读取系统剪贴板并生成元数据）
  * Clipboard Sharing：ON/OFF（是否接受与广播元数据）

> 主页不展示日志统计与最近错误；相关信息仅在 Logs 页面查看。

##### 5.8.3.4.2 必要操作按钮（v1 必做）

主页必须提供以下按钮（按钮可放在对应文字指标旁或统一操作区）：

1. **Pause/Resume Clipboard Capture（停止/继续管理剪贴板）**

  * OFF：停止 ClipboardWatcher；不再从系统复制生成元数据
  * ON：恢复 ClipboardWatcher

2. **Pause/Resume Clipboard Sharing（停止/继续分享剪贴板）**

  * OFF：

    * 不广播本机新元数据
    * 不接受远端元数据（不写入历史/不写剪贴板）
    * 可保持设备发现（可选）但不建立传输
  * ON：恢复接受与广播

3. **Clear Cache（清空缓存）**

  * 调用 Core cache 清理能力（v1 若仅提供 prune，则执行 prune；若提供 clear，则执行 clear）
  * 操作需二次确认（避免误触）
  * 执行期间展示进度/忙碌态（非阻塞）

4. （可选）Open QuickPaste

  * 打开 QuickPasteWindow（等同热键）

##### 5.8.3.4.3 Share Targets 管理（v1：设备表 In/Out allowlist）

主页 Share Targets 区域仅展示摘要与列表，不提供额外按钮（符合你的要求），管理通过右键菜单进行：

对每个 peer 的右键菜单（v1）：

* Toggle：**Share to this device（Outbound allow）**
* Toggle：**Accept from this device（Inbound allow）**
* Copy device info（peer_id / name / last_seen）

文档伏笔（vNext，不实现）：

* Sharing Circles：Devices 页面提供图形化圈子编辑；v1 allowlist 等价于隐式圈子 `Default` 的成员集合。

---

#### 5.8.3.5 底部：图表区

##### 5.8.3.5.1 图表清单（v1 必做）

底部提供图表，用于“态势感知”，不承担复杂分析：

1. **Cache usage over time**

  * X 轴：时间
  * Y 轴：缓存占用（bytes / MB / GB）
2. **Network throughput (bytes over time)**

  * X 轴：时间
  * Y 轴：数据量（bytes per bucket 或 bytes/sec）

Network 占用图数据必须由 Core 提供权威统计接口（示例：`cb_net_stats_query(start_ts, end_ts, bucket_sec)` 返回按时间桶的 `bytes_sent/bytes_recv`），Shell 仅负责拉取与渲染，不做推断统计。

3. **设备连接列表**

  * 展示目前所找到的所有设备，并展示设备状况（是否接受分享，是否向其分享）
  * 右键对应的设备会弹出菜单
    * Toggle: Share to this device
    * Toggle: Accept from this device
    * Pause this peer for 1h / 24h
    * Copy device info（peer_id / name）
    * Rename alias（仅本机别名，不影响对方）
4. **全局复制活动**

  * 横轴：时间（从24小时前到现在，后期可以做一个下拉框选择横轴时间）
  * 纵轴：过去 24 小时新增元数据数（三个折线：text/image/files）
##### 5.8.3.5.2 数据来源（必须由 Core 提供）

图表数据必须来自 Core（权威数据源），Shell 不做推断统计，以保证跨平台一致与准确性。

建议 Core 提供接口（示例契约，最终以核心实现为准）：

* `cb_cache_stats_query(start_ts, end_ts, bucket_sec) -> series[]`
* `cb_net_stats_query(start_ts, end_ts, bucket_sec) -> series[]`

  * 每个 bucket 至少含：`bytes_sent`, `bytes_recv`（可选：meta/content 拆分）

Shell 仅负责：

* 周期性拉取（例如每 5–10 秒刷新一次最近 30–60 分钟窗口）
* 绑定到图表控件渲染
* 允许用户切换时间窗口（可选：15m/1h/24h）

---

#### 5.8.3.6 依赖与实现约束（工程落地要求）

* 主页所有业务动作不得直接调用 P/Invoke；必须通过 Service/Command（CoreHost/Stores/Policy）层完成。
* 主页写剪贴板链路必须复用 QuickPaste 同一套命令与 awaiter（EnsureCached/TransferStore/CONTENT_CACHED）。
* 主页卡片条在高频更新（新元数据持续进入）时不允许卡顿：

  * 列表更新必须增量（最多替换前 10 条可见窗口）
  * UI 线程仅做最小 diff 更新；重计算/统计放后台任务

---

#### 5.8.3.7 验收标准（v1）

1. Recent Items 显示最近 10 条；末尾“查看更多历史”跳转正常。
2. 在 `FollowNewest` 下，新元数据到达后自动选中并写入系统剪贴板，选中效果正确。
3. 锁定某条后进入 `Locked`，新元数据到达不改变剪贴板内容；解除锁定后恢复跟随最新。
4. 选中 `NeedsDownload` 条目会触发 EnsureCached，显示下载进度，完成后写剪贴板；切换选中可取消或正确忽略旧进度。
5. 删除（Local）后条目从主页消失；若删除锁定项则自动解除锁定并选中新条目。
6. “停止/继续管理剪贴板”能暂停/恢复本机采集；“停止/继续分享剪贴板”能暂停/恢复接收与广播。
7. Cache 清理按钮可用且有二次确认；执行过程中 UI 有忙碌态反馈。
8. 底部两张图表可展示随时间变化数据，数据来自 Core 接口，刷新不阻塞 UI。

### 5.8.4 历史页面规格（History）

#### 5.8.4.1 目标

History 页面提供“全量历史浏览 + 精准定位 + 管理动作”，是 Home（最近 10 条）与 QuickPaste（临时呼出）之外的主入口。History 必须与 Home/QuickPaste 共享同一套条目状态机与操作命令，避免三套逻辑不一致。

#### 5.8.4.2 列表展示与虚拟化分页（UI Virtualization）

* **列表控件**：使用 WinUI 3 `ListView` 配合 `ItemsStackPanel`，必须开启 UI 虚拟化（默认行为），禁止将 ListView 放入 ScrollViewer 或 StackPanel 等无限高度容器中。
* **数据源实现**：Shell 侧集合必须实现 `ISupportIncrementalLoading` 接口，支持滚动到底部自动触发加载。
* **分页协议（核心约束）**：
* 采用 **游标分页（Cursor-based / Keyset Pagination）**，严禁使用 Offset 页码分页。
* 分页参数：`limit`（建议 50） + `cursor`（上一页最后一条的 `sort_ts_ms`）。
* Core 行为：执行 `WHERE sort_ts_ms < cursor` 查询。这确保了当新数据插入顶部时，底部的分页“锚点”不会偏移，杜绝数据重复或漏读。



#### 5.8.4.3 实时数据流策略（智能静默插入）

针对用户浏览过程中 `ITEM_META_ADDED` 新数据到达的场景，采用 **“智能静默插入（Smart Silent Insertion）”** 策略，以消除列表抖动（Scroll Jitter）：

* **交互逻辑**：
1. **浏览态（User is scrolling）**：当列表滚动条不在顶部（`VerticalOffset > 0`）时，新数据静默插入底层集合，但 **强制保持视口锚定（Scroll Anchoring）**。用户当前看到的条目位置保持像素级不变，不会被新数据“挤”下去。
2. **监控态（User is at top）**：当列表紧贴顶部（`VerticalOffset ≈ 0`）时，新数据插入后自然展示，列表内容下推，让用户实时感知最新动态。


* **技术实现约束**：
* 必须配置 `ItemsStackPanel.ItemsUpdatingScrollMode = KeepItemsInView`。
* 必须在 UI 线程（Dispatcher）将新 Item 插入到集合头部（Index 0），利用 WinUI 的锚定机制处理视觉位置。

#### 5.8.4.4 选中与写剪贴板行为（与主页一致）

History 的“选中写剪贴板”必须提供两种模式（由 Settings 控制）：

* `HistorySelectionWritesClipboard = false`（默认建议）

  * 单击只选中与显示详情，不写剪贴板
  * 通过显式动作写剪贴板（双击/按钮）
* `HistorySelectionWritesClipboard = true`（与你主页一致的体验）

  * 单击选中即触发 `ApplySelectedToClipboard(item_id)`（同主页链路）
  * 为避免误触，可增加 150ms debounce（仅对鼠标滚动/快速点击）

> 主页强制“选中即写”，History 建议默认不写，以避免用户浏览时频繁污染剪贴板；但文档必须允许用户统一成同一体验。

#### 5.8.4.5 条目操作（Lock / Delete / Copy）

每个条目提供以下动作（按钮/右键均可）：

* **Copy to clipboard**

  * 统一调用 `ApplySelectedToClipboard(item_id)`（详见 5.7.8）
* **Lock**

  * 统一进入 `SelectionMode=Locked(item_id)`，并在 Home 顶部卡片条反映锁定态
  * 锁定时剪贴板保持该内容，不受新元数据影响
* **Delete（v1：本机隐藏）**

  * 调用 `DeleteLocal(item_id)`，使条目在本机所有 UI（Home/History/QuickPaste）不可见
  * 若删除的是 Locked 项：自动解除锁定并回到 FollowNewest
* **Delete everywhere（vNext 占位）**

  * 未来采用 tombstone，同步到其它设备并触发 GC（v1 不实现，仅预留）

#### 5.8.4.6 过滤与搜索（v1 最小集）

* 关键字搜索（匹配 preview/文件名摘要/来源设备名）
* 类型过滤（Text/Image/Files）
* 状态过滤（NeedsDownload/Downloading/Failed）
* 时间范围（可选）

#### 5.8.4.7 验收标准（v1）

1. 全量历史可分页加载，滚动不卡顿。
2. Copy/Lock/DeleteLocal 与主页语义一致，且跨页面联动正确（Home 顶部卡片条反映锁定/删除后状态）。
3. NeedsDownload 条目可触发 EnsureCached、展示进度、完成后可写剪贴板。

---

### 5.8.5 设备页面规格（Devices）与分享策略（v1 + vNext 伏笔）

#### 5.8.5.1 目标

Devices 页面负责“设备发现与共享策略管理”。v1 采用“每设备 Inbound/Outbound allowlist”落地；文档预留 vNext 的“分享圈（Sharing Circles）”升级路径。

#### 5.8.5.2 v1 页面结构（列表 + 右键管理）

* 展示所有检测到的设备（包含非本账号设备），并标注：

  * 设备名/别名、在线状态（Online/Offline/Backoff）、最后见到时间、peer_id（可折叠显示）
* 页面顶部显示共享摘要：

  * Outbound allowed count（允许向其分享的设备数量）
  * Inbound allowed count（允许接收其分享的设备数量）

#### 5.8.5.3 分享策略（v1：allowlist；vNext：Sharing Circles 预留）

v1 采用每设备 allowlist 的最小落地模型，对每个 peer 维护两个布尔策略：

* `ShareToPeer`（Outbound allow）：为 false 时，本机不向该 peer 广播元数据/内容
* `AcceptFromPeer`（Inbound allow）：为 false 时，本机不接收/落库/展示来自该 peer 的元数据

管理方式（v1）：

* Devices 页面对每个 peer 提供右键菜单切换 Outbound/Inbound 开关（主页仅展示摘要，不提供按钮）。

vNext 预留：Sharing Circles（分享圈）

* 未来允许用户创建多个“圈子（Circle）”，把设备拖入圈子实现“圈内共享、圈间隔离”；设备可属于多个圈子以桥接共享。
* v1 allowlist 等价于隐式圈子 `Default` 的成员集合与策略子集，保证升级时不推翻现有配置。


#### 5.8.5.4 设备右键菜单（v1 必做）

对每个设备提供右键菜单：

* Toggle：Share to this device（Outbound）
* Toggle：Accept from this device（Inbound）
* Copy device info（peer_id / name / last_seen）
* Set local alias（可选，仅本机显示名）

> Home 的 Share Targets 区域仅展示摘要与列表，不提供按钮；实际管理入口在 Devices（右键/详情面板）。

#### 5.8.5.5 vNext：分享圈（Sharing Circles）伏笔（不实现，仅定义）

为避免未来推翻 v1，文档预定义 Sharing Circles 概念：

* 用户可创建多个圈子（Circle），每个圈子包含若干设备成员。
* **圈子内共享，圈子间隔离**：不同圈子成员默认不互通；设备可属于多个圈子以桥接共享。
* v1 allowlist 等价于隐式圈子 `Default` 的成员集合与策略子集。

建议的数据结构预留（示意）：

```json
"sharing": {
  "mode": "peer_allowlist",
  "circles": [
    { "id": "default", "name": "Default", "members": ["peerA","peerB"] }
  ]
}
```

图形化 UI（设想）：

* 设备图谱 + 拖拽加入圈子（环形/气泡布局）
* 圈子创建/重命名/删除
* 设备可拖入多个圈子

#### 5.8.5.6 验收标准（v1）

1. 设备发现与状态变化可见，右键可切换 In/Out。
2. 切换策略后立即生效：Inbound 关闭后不再接收该 peer 元数据；Outbound 关闭后不再向其发送。
3. Home Share Targets 展示与 Devices 策略一致。

---

### 5.8.6 设置页面规格（Settings）

#### 5.8.6.1 目标

Settings 页面集中管理所有“策略性开关与阈值”，并明确区分：

* 采集（Capture）：是否从系统剪贴板读取并生成元数据
* 分享（Sharing）：是否接收/广播元数据（网络层）
* limits：超限提示与默认动作
* 快捷键/后台留存/自启：系统集成行为

#### 5.8.6.2 必要分组（v1）

Settings 必须提供两个互相独立的全局开关，并与主页中部按钮双向同步（同一状态源）：

1. `Clipboard Capture`（采集开关）

* OFF：停止从系统剪贴板读取并生成元数据（停止 ClipboardWatcher）
* ON：恢复采集

2. `Clipboard Sharing`（分享开关）

* OFF：不广播本机元数据；不接收远端元数据（不落库/不展示/不写剪贴板）；可选保持设备发现
* ON：恢复接收与广播

约束：

* 两个开关必须相互独立（允许“只采集不分享”或“只分享但不采集”——后者通常用于只接收）


* **Limits / Policy**

  * Text/Image/Files soft limits
  * 超限默认动作（Ask / Default local_only / Default force）
* **QuickPaste**

  * 热键设置与启用（冲突提示见 5.6）
* **Home / History 行为**

  * `HomeSelectionMode` 默认 FollowNewest
  * `HistorySelectionWritesClipboard`（建议默认 false，可改 true）
* **Cache**

  * Cache 上限（可选）
  * Prune 策略（保留期/最大占用）
* **Diagnostics（只读）**

  * CoreState、版本号、data_dir/log_dir、复制诊断信息

---

### 5.8.7 日志页面规格（Logs）

> 本节保留为调试用途，不出现在主页摘要中，但必须具备工程排障能力。

#### 5.8.7.1 目标

提供 Core 权威日志库的查询、tail、过滤、导出与保留期清理能力；Shell 通过 ILogger 写入同一库（见 5.6 与日志系统章节）。

#### 5.8.7.2 核心能力（v1）

* 时间范围查询（start/end）
* level_min 过滤
* 关键字 like
* after_id tail（增量追加）
* 删除 N 天前（retention）
* 导出 CSV（当前查询结果）

---

### 5.8.8 统一命令与语义（跨 Home / History / QuickPaste 一致性）

> 这一节非常关键，用于防止三处 UI 行为不一致。建议写在 UI 章节末尾并作为实现约束。

#### 5.8.8.1 统一状态机（ItemState）

所有页面对条目状态的显示与行为必须一致：

* `Ready`：可直接写剪贴板
* `NeedsDownload`：需 EnsureCached
* `Downloading(progress)`：显示进度，可取消（若核心支持）
* `Failed(error)`：可重试（再次选中/Copy）

#### 5.8.8.2 统一写剪贴板命令

命令名（建议）：

* `ApplySelectedToClipboard(item_id)`

语义（必须一致）：

1. Ready → ClipboardWriter.Write
2. NeedsDownload → Core.EnsureCached → 等 CONTENT_CACHED → ClipboardWriter.Write
3. 写入失败（剪贴板占用）→ 短退避重试（<=2 秒）→ 非阻塞提示

#### 5.8.8.3 统一锁定语义

* `Lock(item_id)`：进入 `SelectionMode=Locked(item_id)`
* Locked 期间：

  * 新元数据到达不抢占剪贴板
  * 删除 Locked 项会自动解除锁定并回到 FollowNewest

#### 5.8.8.4 统一删除语义（v1）

* `DeleteLocal(item_id)`：本机隐藏，不广播、不影响其它设备
* `DeleteEverywhere(item_id)`：vNext（tombstone + GC），v1 仅占位

---


### 5.8.5 Devices 页面规格

* 列表字段：

  * 设备名、状态（Online/Offline/Backoff）、最后见到
* 详情（可选）：

  * device_id、版本、tag
  * 信任状态与操作（若核心支持）
* 操作：

  * 刷新（若核心提供）
  * 复制设备信息（用于支持）

### 5.8.6 Settings 页面规格（策略集中地）

Settings 分组：

* General

  * CloseBehavior（MinimizeToTray/Exit）
  * StartupEnabled（含状态解释）
  * Hotkey（编辑/启用/冲突提示）
* Sync Policy

  * limits（Text/Image/Files soft limits）
  * 超限默认动作（询问/默认仅本机/默认强制同步）
  * 点击条目行为（自动拉取并复制/仅手动）
* Privacy

  * 暂停监听（Toggle）
  * 仅本机默认（可选：全局开关）
* Logs

  * LogRetentionDays
  * 最小日志级别（可选：仅影响 Shell 侧过滤输出）

### 5.8.7 Logs 页面规格（统一日志中心）

#### 查询

* 时间范围 start/end
* 级别 level_min
* like 关键字
* 分页 offset/limit
* Tail：after_id 增量

#### 操作

* 清理：删除 N 天前
* 导出：CSV（当前查询结果）
* 统计：总条数、磁盘占用（若核心提供）
* 跳转联动：

  * 从状态条/错误提示点击进入 Logs 并预填时间范围（例如最近 10 分钟）

### 5.8.8 统一语义与命令（Home / History / QuickPaste 必须一致）

#### 5.8.8.1 统一条目状态机（ItemState）

所有 UI（主页卡片条、History 列表、QuickPaste 列表）对条目状态显示与行为必须一致，状态集合固定为：

* `Ready`：内容已在本机可用，可直接写入系统剪贴板
* `NeedsDownload`：内容不在本机，需要触发 `EnsureCached`
* `Downloading(progress)`：下载中，显示进度；允许取消（若核心支持）
* `Failed(error)`：失败态，显示短错误摘要；允许重试（再次选中/再次执行 Copy）

约束：

* UI 不得各自引入额外状态名（避免漂移）
* 同一 `item_id` 的状态由 Stores 投影为唯一真相源

#### 5.8.8.2 统一写剪贴板命令（选中即写 / Copy 按钮共用）

统一命令（建议命名）：

* `ApplySelectedToClipboard(item_id)`

语义固定为：

1. 若 `Ready`：调用 `ClipboardWriter.Write(item)` 写入系统剪贴板
2. 若 `NeedsDownload`：调用 Core `cb_ensure_content_cached(item_id)` 得到 `transfer_id`，进入 `Downloading` 并订阅 `TransferStore`；等待 `CONTENT_CACHED(transfer_id)` 后再写入剪贴板
3. 写入失败（剪贴板被占用）：短退避重试（总时长不超过 2 秒），仍失败则给出**非阻塞提示**并允许用户再次触发

约束：

* Home 的“选中即写”、History 的“Copy”、QuickPaste 的“Enter”必须调用同一命令，不得三套实现

#### 5.8.8.3 统一锁定语义（Lock）

* `Lock(item_id)`：进入 `SelectionMode=Locked(item_id)`
* Locked 期间：新元数据到达不抢占剪贴板内容
* 解锁：回到 `SelectionMode=FollowNewest`

约束：

* 删除 Locked 项时必须自动解除锁定并回到 FollowNewest（避免“锁定指向不存在条目”）

#### 5.8.8.4 统一删除语义（v1：本机隐藏；vNext：全局 Tombstone）

* `DeleteLocal(item_id)`：仅本机隐藏，不广播、不影响其它设备
* `DeleteEverywhere(item_id)`：vNext 占位（tombstone + GC），v1 不实现但可在 UI 预留入口（右键/二级确认）


### 5.8.9 QuickPasteWindow UI 规格（与 5.4 对齐）

* 顶部搜索框（可选）
* 列表：最近 N 条 + 状态徽标 + 进度条
* 底部提示：快捷键帮助、错误提示、取消按钮（Downloading 时）

### 5.8.10 验收与测试

* UI 与 Stores 解耦：页面不直接调用 FFI（只能调用 Service/VM 命令）
* 快速打开：History 页面首屏 < 200ms（使用 Store 现有数据）
* Lazy Fetch：进度与取消可用，错误可解释
* 全局状态条信息准确并可联动跳转

---

## 5.9 打包发布、版本管理与回归测试

### 5.9.1 目标

形成可安装、可升级、可回归验证的发布链路，确保系统集成功能（托盘/热键/自启/剪贴板）在 Release 环境稳定。

### 5.9.2 打包形态

* v1 默认：MSIX（获得 AppIdentity，便于通知、自启、升级）
* 调试形态：

  * Debug（不强依赖自启）
  * Release（完整功能验证）

### 5.9.3 版本号与兼容策略

* Shell 版本号与 Core 版本号均应展示在 About/Diagnostics
* 兼容性策略：

  * Shell 检测 Core ABI 版本（或导出符号版本）不匹配时进入 Degraded 并提示升级

### 5.9.4 发布工件

* MSIX 安装包
* 变更日志（Changelog）
* 诊断导出（日志导出 + 配置导出）用于用户反馈

### 5.9.5 回归测试清单（最低集）

#### 生命周期

* 启动 → 初始化 Core → 退出（50 次循环）
* Close-to-tray → 恢复 → 退出

#### 剪贴板

* 文本复制 → 历史出现 → QuickPaste 写回
* 超限提示 → local_only/force/取消
* 写回不回环

#### QuickPaste

* 热键呼出/隐藏
* 选择条目粘贴（Ready 与 NeedsDownload 两类）
* 取消传输
* 写剪贴板被占用时重试与提示

#### 日志

* Shell ILogger 写入 → LogsPage 可检索
* 时间范围查询/关键字过滤
* 清理 N 天前日志 + stats 正确

#### 系统集成

* 热键冲突提示
* 自启启用/禁用状态正确（若环境支持）
* 通知禁用时降级提示仍可见

### 5.9.6 验收标准

* Release 包在干净系统安装后可完成全套回归测试
* 卸载不残留后台进程；数据目录按策略处理（保留/清理规则可后续定义）
* 用户可通过“复制诊断信息 + 导出日志”提交有效问题报告

------

# 6) 开发和工程规范

本章节定义 ClipBridge 在**多组件、多语言、多平台**背景下的工程治理规则，包括：

* 版本管理原则
* CI / CD 自动化机制
* 代码格式与质量检查
* 日常开发与发布的使用方式

这些规则的目标是：

> **让组件可以独立演进、独立发布，同时保持仓库整体一致性与可维护性。**

---

## 6.1 版本管理（Versioning）

### 6.1.1 分组件版本（Component-level Versioning）

ClipBridge 采用 **分组件版本管理**，而不是全仓库单一版本号。

当前组件包括：

| 组件                | 路径                                      | 版本载体                    |
| ----------------- | --------------------------------------- | ----------------------- |
| Core（Rust）        | `cb_core/`                              | `Cargo.toml`            |
| Windows FFI（Rust） | `platforms/windows/core-ffi/`           | `Cargo.toml`            |
| Windows Shell（C#） | `platforms/windows/ClipBridgeShell_CS/` | `Directory.Build.props` |

**原则：**

* 每个组件都有自己独立的语义化版本号（SemVer）
* 组件版本号只存在于其**构建系统权威文件**中
* 不维护额外的 `VERSION` 文件，避免多源不一致

---

### 6.1.2 变更驱动版本（Conventional Commits）

所有提交遵循 **Conventional Commits** 规范，例如：

* `feat(core): add lazy fetch timeout`
* `fix(win-shell): tray icon crash`
* `refactor(win-ffi): simplify export boundary`

**作用：**

* 提交信息本身即是“变更语义”
* 自动决定版本 bump（major / minor / patch）
* 自动生成变更日志（changelog）

> **现状**：Conventional Commits 仍作为提交信息约定，但**不再驱动自动版本 bump / 自动 changelog**（`release-please` 已移除，见 §6.1.3）；版本与 changelog 由维护者人工维护。

---

### 6.1.3 自动发版（release-please）—— 已按现行 CI 决策移除

`release-please` 及其元数据已按显式决策**移除**，**不得重新引入**（即使作为手动辅助）。当前做法：

* CI **不创建分支或 PR**；普通 push / PR 只验证受影响组件（见 [docs/ci-architecture.md](docs/ci-architecture.md)）
* 版本号与 changelog 由维护者**人工编辑并提交**；支持直接提交 / 推送到 `main`
* 不做自动 Release PR、不自动打组件 tag；发布仅由显式手动发布流程触发（§6.2.4）

> **v3 历史记录（已废弃）**：曾用 release-please（manifest mode）监听 `main` 提交历史，按组件路径与 commit scope 生成 Release PR、自动更新组件版本号 / changelog、自动创建 `cb_core-0.2.0` 等组件级 tag 并触发发布。该机制已废弃，不再作为工作流依据。

---

## 6.2 CI / CD（持续集成与发布）

> **【现行 CI 决策】** CI 以 [docs/ci-architecture.md](docs/ci-architecture.md) 为准：日常为 `schemaVersion=2` 的 7 个 job / 5 个固定任务，普通 push / PR **不构建任何 Windows 安装器**；`release-please` 与自动 PR 发版已移除，**CI 不创建分支或 PR**，普通 push 仅验证受影响组件。v4 目标另需在 CI 中锁死 `uniffi` / `uniffi-bindgen-cs` 版本并做绑定门禁（见 [architecture-v4.md](docs/architecture-v4.md) §9.1）。

### 6.2.1 CI 的职责（Pull Request 阶段）

CI 的目标不是“构建一切”，而是：

> **在合并前，验证改动不会破坏受影响的组件。**

#### 路径感知（Path Filter）

CI 根据 PR 中改动的路径决定执行哪些检查：

* 修改 `cb_core/**` 或 `core-ffi/**` → 执行 Rust CI
* 修改 `ClipBridgeShell_CS/**` → 执行 C# CI
* 仅修改文档 → 不执行重型构建

---

### 6.2.2 Rust CI（Core / FFI）

Rust 相关组件在 CI 中执行以下检查：

* `cargo fmt --check`（格式）
* `cargo clippy -D warnings`（静态分析）
* `cargo test`（单元 / 集成测试）
* `cargo deny`（依赖安全与许可证审计）

> **v4 增补门禁（[architecture-v4.md](docs/architecture-v4.md) §9.1）**：CI 必须锁死 `uniffi` 与 `uniffi-bindgen-cs` 的版本配对，检查自动生成绑定的差异，并在 Windows / Android / macOS 流水线中编译与冒烟验证生成绑定；版本不匹配或绑定过期即失败。Rust 侧仍需保证 `cb_core` 零 `logs.db` 依赖、`transfer` 零业务表 / 业务模块依赖等依赖方向 DAG 约束。

---

### 6.2.3 C# CI（Windows Shell）

Windows Shell 在 CI 中执行：

* `dotnet format --verify-no-changes`
* `dotnet build -c Release`

确保：

* 代码格式与仓库规范一致
* Release 配置下可正常构建

---

### 6.2.4 CD（发布触发）

发布**不依赖自动版本机器人**；当前由显式的**手动发布工作流**按指定提交与版本触发：

* `release-please` 及其自动 PR / 自动 tag 已移除（见 [docs/ci-architecture.md](docs/ci-architecture.md)）
* 普通 push / PR 不构建任何 Windows 安装器；安装器仅由独立手动发布流程按选择构建（见 [docs/windows-release.md](docs/windows-release.md)）
* 发布前需核对所选提交、版本与证据，不接受未经信任的 PR 自动取得待签名产物

**当前发布产物范围（按渠道，以发布规范为准）：**

| 组件            | 发布产物                |
| ------------- | ------------------- |
| Core          | 源码；无独立 SDK 发行约定         |
| Windows FFI   | Rust cdylib（随 Windows 应用构建，不单独发版） |
| Windows Shell | MSI / user EXE / portable ZIP（仅手动发布构建）；MSIX / StoreUpload、winget 为本地渠道 |

> **v3 历史（已废弃）**：曾由 tag 前缀决定发布组件，并由 `release-please` 自动创建组件级 tag、触发自动构建发布；该入口已移除。

---

## 6.3 代码格式与质量检查

### 6.3.1 全局格式规范（`.editorconfig`）

* 全仓库统一使用 `.editorconfig`
* **缩进使用 Tab（4）**
* Rust / C# 共享基础规则
* YAML / JSON / Markdown 使用空格，避免生态冲突

---

### 6.3.2 Rust 格式化（`rustfmt.toml`）

* `hard_tabs = true`：缩进使用 Tab
* 对齐允许使用空格（rustfmt 官方行为）
* 与 `cargo fmt --check` 保持一致

---

### 6.3.3 C# 格式化（dotnet format）

* 不使用 clang 系列工具
* 由 `.editorconfig + dotnet format` 统一控制
* Visual Studio / Rider / CI 行为一致

---

### 6.3.4 依赖安全（`deny.toml`）

ClipBridge 使用 **cargo-deny** 进行供应链检查：

* 已知安全漏洞：**CI 失败**
* 许可证问题 / 多版本依赖：**CI 警告**
* 未知 registry：**禁止**

该策略在保证安全底线的同时，避免早期开发被过度阻断。

---

### 6.3.5 不使用的工具

以下工具不在当前构建/格式化链中；C# 由 `.editorconfig + dotnet format` 统一控制（§6.3.3）：

* `.clang-format`
* `.clang-tidy`

---

## 6.4 日常开发与发布流程（How to use）

### 6.4.1 日常开发

1. 在功能分支开发
2. 按 Conventional Commits 提交
3. 提交 PR → CI 自动检查
4. CI 通过后合并到 `main`

---
### 6.4.2 Conventional Commits 怎么用（写提交信息的规则）

你每次 commit message 写成这样就行：

* 改 Core：

  * `feat(core): add lazy fetch timeout`
  * `fix(core): handle offline device`
* 改 win-ffi：

  * `fix(win-ffi): export cb_free_string`
* 改 win-shell：

  * `feat(win-shell): add tray menu`
* 改 CI：

  * `ci: speed up cargo cache`
* 改文档：

  * `docs: update architecture notes`

**重点：scope 要稳定**（`core / win-ffi / win-shell`），便于 CI 路径感知与维护者人工维护 changelog。


### 6.4.3 发版流程

1. 直接提交 / 推送或合并功能改动到 `main`
2. 维护者人工编辑版本号与 changelog 并提交
3. 由显式的手动发布工作流按指定提交与版本触发构建与发布
4. 发布前核对所选提交、版本与构建 / 验收证据，按发布规范上传产物

**当前不做**：不创建 Release PR、不自动打 tag、不让 CI 自动创建分支或 PR。`release-please` 已移除，见 §6.1.3 与 [docs/ci-architecture.md](docs/ci-architecture.md)。

---

# 7) macOS 外壳（SwiftUI + AppKit）

本章节定义 macOS Shell 的定稿方案：采用 **SwiftUI + AppKit 混合架构**，并复用现有 Core/FFI 的分层思路，确保与 Windows/Android 保持协议一致、实现解耦。

详细设计与实施计划见：`ClipBridge项目MacOS外壳文档.md`。

---

## 7.1 目标与边界

### 7.1.1 目标

* 在 macOS 上完成与 Windows 外壳同等级的能力闭环：

  * 后台常驻（菜单栏）
  * 剪贴板监听与本机 ingest
  * 历史展示与选择回填
  * Lazy Fetch（按需拉正文）与进度反馈
  * 可诊断日志与可恢复错误提示

### 7.1.2 非目标（v1 不做）

* 为跨平台统一而牺牲 macOS 原生体验（不采用 WebView/Electron）
* 在 Shell 侧实现网络协议或会话状态机（仍由 Core 权威管理）
* 与 iOS 通用二进制/界面（本阶段仅 macOS）

---

## 7.2 技术栈定稿

> **【v4 对齐说明】** 下方“Core 互操作：Rust `cdylib` + C ABI + 统一 `clipbridge_core.h`”为 **v3 现状**；v4 以 **UniFFI 自动生成的 Swift 强类型绑定（async/throws）+ 极窄零拷贝 C 数据面** 取代 `clipbridge_core.h` JSON C ABI，并将日志存储移出 Core。见 [architecture-v4.md](docs/architecture-v4.md) §6.1–§6.3。

* **UI 层**：SwiftUI
* **系统集成层**：AppKit（`NSStatusItem` / `NSPanel` / `NSPasteboard` / `NSEvent`）
* **并发模型**：Swift Concurrency（`async/await`）为主，必要时 Combine 辅助事件发布
* **Core 互操作**：v4 为 UniFFI 自动生成的 Swift 强类型绑定 + 极窄零拷贝 C 数据面；v3 现状为 Rust `cdylib` + C ABI + 统一 `clipbridge_core.h`（JSON C ABI，已被 v4 取代）
* **配置与本地设置**：`UserDefaults` + app sandbox 路径
* **密钥与敏感信息**：macOS Keychain（保存账号密码；Core 不落盘，见 3.3.4.1）
* **日志**：Shell 本地 `OSLog` + 独立轻量日志层（v3 为 Core 权威日志库；v4 将 `logs.db` 剥离出 Core，见 §5.6 与 [architecture-v4.md](docs/architecture-v4.md) §6.3）
* **发布**：`.app`（后续可扩展 `.dmg`），标准 codesign + notarization 流程

---

## 7.3 总体架构（与 Windows 对齐）

### 7.3.1 进程与边界

* **Shell（Swift）**：UI、菜单栏、热键、剪贴板、权限交互、用户策略
* **Core（Rust）**：网络、会话、协议、安全、历史、CAS、日志权威

### 7.3.2 Shell 内部分层

#### A. Integration Layer（平台集成层）

* `MenuBarService`：菜单栏图标与菜单命令
* `HotKeyService`：全局热键注册与冲突处理
* `PasteboardWatcher`：监听系统剪贴板变更，生成 `ClipboardSnapshot`
* `PasteboardWriter`：将 `LocalContentRef` 写回系统剪贴板
* `LaunchAtLoginService`：开机启动（`SMAppService`）
* `KeychainService`：账号密钥/凭据托管

#### B. Core Bridge Layer（核心桥接层）

* `CoreBridge`：C ABI 原始绑定与内存释放封装
* `CoreHostService`：生命周期与状态机（`NotLoaded/Loading/Ready/Degraded/ShuttingDown`）
* `EventPumpService`：Core 回调 JSON → 事件分发 → Stores 更新

#### C. Projection + UX Layer（投影与体验层）

* Stores：`HistoryStore / PeerStore / TransferStore / StatusStore / LogStore`
* ViewModels：页面状态、用户动作编排、异步任务生命周期
* Views（SwiftUI）：主窗口、历史页、设备页、设置页、日志页、Quick Paste 小窗

---

## 7.4 目录与模块建议

建议新增以下结构（与 Windows 平行）：

* `platforms/macos/core-ffi/`：Rust FFI（macOS 动态库）
* `platforms/macos/include/clipbridge_core.h`：头文件（与现有 ABI 同步）
* `platforms/macos/ClipBridgeShell_macOS/`：Xcode 工程根目录
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Interop/`：C ABI 桥接
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Services/`：CoreHost/EventPump/Watcher
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Stores/`：投影层
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/ViewModels/`：VM
* `platforms/macos/ClipBridgeShell_macOS/ClipBridgeShell/Views/`：SwiftUI 页面

---

## 7.5 Core FFI 与线程契约（实现级）

> **【v4 取代】** 下方 envelope 与 `clipbridge_core.h` JSON C ABI 属于 **v3 现状**；v4 以 **UniFFI 自动生成的 Swift 强类型绑定（async/throws）+ 零拷贝 C 数据面** 取代手写 C ABI 与 JSON envelope，且 `shutdown` 具备物理静默回调闸门。见 [architecture-v4.md](docs/architecture-v4.md) §6.1–§6.3 与 [ADR-012](docs/adr/012-architecture-v4-reset.md)。下文保留供查 v3 现行实现。

### 7.5.1 ABI 契约

* 继续使用统一 envelope（v3 现状）：

  * 成功：`{"ok":true,"data":...}`
  * 失败：`{"ok":false,"error":{"code":"...","message":"..."}}`
* macOS 侧函数集合与 Windows/Android 保持同一语义，不做平台私有改名
* 所有 `const char*` 返回值必须由 `cb_free_string` 释放（由 `CoreBridge` 统一处理）

### 7.5.2 回调与线程模型

* Core 事件回调线程不保证是主线程
* 回调里只做：

  * 复制 JSON
  * 入队
  * 立即返回
* JSON 解析、Store 更新、UI 通知由 `EventPumpService` 异步处理

### 7.5.3 CoreHost 状态机

* `NotLoaded -> Loading -> Ready`
* 任一初始化失败进入 `Degraded`（UI 仍可打开并显示诊断）
* 应用退出或用户显式退出走 `ShuttingDown -> NotLoaded`

---

## 7.6 关键业务流程（实现级）

### 7.6.1 初始化流程

1. 生成/读取 `device_id`
2. 构建 Core config JSON（目录、账号、limits、policy）
3. 加载 FFI 动态库并做 ABI 版本检查
4. 安装事件回调并启动 EventPump
5. 调用 `cb_init`，成功后进入 `Ready`

### 7.6.2 本机复制 ingest 流程

1. `PasteboardWatcher` 检测变更，生成 `ClipboardSnapshot`
2. `IngestPolicy` 执行：空值过滤、回环防护、去重、超限策略
3. 允许后调用 `cb_ingest_local_copy`
4. Core 产生 `ITEM_META_ADDED` 等事件，Stores 更新 UI

### 7.6.3 选择历史并写回剪贴板流程

1. 用户在主窗口/QuickPaste 选中条目
2. 若内容未就绪，先调用 `cb_ensure_content_cached`
3. 等待 `CONTENT_CACHED` 或 `TRANSFER_FAILED`
4. 成功后由 `PasteboardWriter` 写入系统剪贴板
5. 触发回环保护，避免重复 ingest

---

## 7.7 平台专项实现规则（macOS）

### 7.7.1 菜单栏与窗口行为

* 常驻入口使用 `NSStatusItem`
* 主窗口与 Quick Paste 小窗分离
* Quick Paste 使用 `NSPanel`（置顶、失焦关闭、不进入 Dock 任务切换）

### 7.7.2 全局热键

* 采用系统 API（Carbon Event HotKey）实现全局热键
* 注册冲突必须提示用户并提供改键入口
* 热键生命周期与 CoreHost 生命周期解耦（Core 降级时热键仍可打开诊断/设置）

### 7.7.3 剪贴板监听

* v1 使用 `NSPasteboard.changeCount` 轮询（例如 150~300ms）
* 必须配合去抖与回环防护，避免事件风暴
* 监听服务不得阻塞主线程

### 7.7.4 密钥存储与账号切换

* 账号敏感数据进入 Keychain，不落明文文件
* 账号密码由 Keychain 保存，Core 侧零落盘（见 3.3.4.1）
* 账号切换时执行证书/信任重建策略，与 Windows 行为保持同语义

---

## 7.8 里程碑（macOS Shell）

### M7.0 工程骨架

* 建立 Xcode 工程、菜单栏入口、基础 DI/Service 注册
* 接入 CoreBridge 空实现与 Mock 状态页

### M7.1 CoreHost + EventPump

* 跑通 `cb_init/cb_shutdown`
* 回调入队与 Stores 投影闭环
* 完成降级与诊断页

### M7.2 剪贴板采集与 IngestPolicy

* 实现文本类型监听与 ingest
* 回环防护、重复过滤、最小超限策略

### M7.3 历史与 Lazy Fetch

* 历史页展示与分页
* `ensure_content_cached -> CONTENT_CACHED -> 写回剪贴板` 闭环
* 支持取消传输与失败提示

### M7.4 Quick Paste

* 全局热键呼出/隐藏
* 键盘导航与 Enter 粘贴
* 失焦关闭与前台焦点恢复

### M7.5 设备页/设置页/日志页

* 设备状态展示与策略设置
* 限制策略配置、启动项、热键设置
* 日志检索、清理、导出

### M7.6 打包与回归

* 签名、公证、发布工件
* 回归清单：生命周期、剪贴板、Quick Paste、日志、设置

---

## 7.9 验收标准（v1）

* Core 初始化与关闭可稳定重复执行（无崩溃、无明显泄漏）
* 文本复制可形成历史条目，并可从历史回填系统剪贴板
* Lazy Fetch 可观测（进度/失败/取消）
* 热键、菜单栏、后台驻留行为符合 macOS 交互预期
* Core 不可用时 UI 可降级运行并输出可复制诊断信息

---

## 7.10 与 Windows 的一致性约束

* 协议与 DTO 语义保持一致，差异只允许在 UI 与平台能力层
* Event 类型命名与 payload 字段尽量复用，避免平台特化分叉
* 一切网络/安全/策略权威逻辑仍在 Core，不下沉到 macOS Shell

---
