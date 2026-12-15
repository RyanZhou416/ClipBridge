# ADR-010：Windows 日志页实例常驻与会话内 WebView2 复用

- 状态：已采纳（2026-11-30）。
- 范围：Windows 外壳日志页（`LogsPage` / `LogsViewModel` / `LogDocumentHost`）。不改变 Rust `cb_logs_*` 契约、日志保留策略与 ADR-007/008/009 的读取/渲染/选区决策。
- 关系：ADR-009 在“离开页面后释放宿主/浏览器进程”这一点上被本 ADR 取代；其余不变量继续有效。

> **v4 架构注记（2026-12-15）**：Monaco 实时日志页体验、选区与常驻回收策略均被 v4 保留；但按 [ADR-012](012-architecture-v4-reset.md) 与 [architecture-v4.md](../architecture-v4.md) §6.3，v4 将 `logs.db` 与 `cb_logs_*` 查询面剥离出 `cb_core`，改由独立轻量日志层 `cb_log_store` / 宿主日志组件消费 Core 结构化日志流。本文以 v3 `cb_logs_*` 契约为前提的约束在 v4 切代后由该日志层承接。

## 1. 背景与实测

每次进入日志页都要新建 `CoreWebView2Environment`、再加载 2.84 MB 离线 Monaco 文档。生产页实测（2026-11-30，R2R publish）：

| 阶段 | 首次打开 | 再次打开（每次重建） | 常驻复用后 |
| --- | ---: | ---: | ---: |
| 页面 XAML + 导航 | 152–170 ms | 31–37 ms | 26 ms |
| WebView2 环境 + 控件初始化 | 261–283 ms | 274–439 ms | 0（复用） |
| Monaco 文档加载 + protocol ready | 171–249 ms | 158–232 ms | 0（文档保留） |
| 首批数据查询 + 投影 + 提交 | 31–39 ms | 17–25 ms | 13 ms（增量补一次） |
| 导航 → 首批内容 | **634–763 ms** | **422–751 ms** | **≈40 ms** |

产品决策（2026-11-30）：接受“日志页打开过后 WebView2 进程常驻”，换取首开不劣化、重复打开近即时。

## 2. 决策

1. `LogsPage.NavigationCacheMode = Required`：日志页实例由 `Frame` 缓存，会话内只有一个日志页实例与一个 `LogsViewModel`。
2. 离开页面 = **挂起**，不是销毁：
   - 页面 `OnNavigatedFrom` / `Unloaded` 调 `SuspendForHide()`；
   - `LogsViewModel.SuspendTracking()` 停掉 1 s 轮询与 200 ms 合并窗口、清掉 tail 信号、`generation++` 作废在途结果；
   - 不销毁 `LogDocumentHost`/`WebView2`，不 `Dispose` VM，不取消页面 `_lifetime`；
   - 挂起期间 `PublishDocumentAsync` 直接返回 `Unavailable`（不向文档提交、不推进游标）。
3. 返回页面 = **恢复**：若宿主仍 `IsReady`，直接 `ResumeTrackingAsync()`（重启轮询 + 读一次最新有界窗口，发布走增量 patch）；宿主失效/从未建立时才重建。
4. **“禁用日志页”设置（`EnableLogsPage`，默认开启）**：设置页可关闭。关闭后：
   - `LogsPageGate` 缓存值变化并广播；`ShellPage` 隐藏日志导航项；
   - `NavigationService.NavigateTo` 在进入日志页前直接拒绝（程序化入口同样被挡）；
   - 已常驻的日志页立即停读并释放 WebView2（页面实例与 VM 保留，重新开启后按需重建）。
5. **空闲回收**：页面不可见（导航离开、窗口隐藏/最小化）超过 `IdleReclaimAfter = 5 min` 后，
   释放 WebView2（浏览器进程 + 文档模型），页面实例与 VM 状态保留；再次打开时按需重建宿主
   （≈0.6–0.8 s），之后仍走增量发布。
6. 窗口隐藏/最小化视同“页面不可见”：同样暂停轮询与合并窗口；窗口恢复且日志页仍是当前页时，
   先确保宿主（必要时重建）再恢复读取。

## 3. 代价（本机实测）

- 打开日志页后，外壳进程 WS +60 MB、私有 +35 MB（211–216 → 273–275 MB WS）。
- 日志页的 WebView2 使用独立 user data dir（`%LOCALAPPDATA%\ClipBridge\WebView2\Logs`）：6 个 `msedgewebview2.exe` 进程合计 WS ≈423 MB。这是 Monaco 编辑器形态的固有成本，不是本 ADR 新增的，但常驻后不再随页面退出。
- 首次打开耗时不变（挂起/恢复逻辑不在首开路径上）。
- 挂起期间零 Core 查询（新增 MSTest `SuspendTracking_StopsCoreReads_AndResumeLoadsOnce`）。
- 空闲回收/禁用后 WebView2 子进程退出；重启后首次重建仍需 0.6–0.8 s（与首次打开相同）。
- `EnableLogsPage` 与导航门禁有 MSTest（`LogsPageGateTests`：默认值、持久化、变更广播、
  外部写入跟随、禁用时 `NavigationService.NavigateTo` 返回 false）。

## 4. 保留的不变量

- 同一时刻最多一次文档发布在途；只有 `Applied` 才推进游标/已提交投影。
- 挂起期间不轮询、不发布、不响应 `CoreStateChanged` 的读取分支（只 `generation++`）；语言切换只记下待补值，恢复可见时再查一次 Core。窗口隐藏/最小化同样按挂起处理。
- 禁用日志页后，导航项不可见且所有导航入口都返回失败；不创建新的 WebView2，已存在的会被释放。
- 5,000 行窗口、单行 ≤1,024 UTF-16、无界积压不重放。
- WebView2 安全边界不变：宿主一旦重建必须重跑 `ConfigureCore`（本次没有改重建路径）。
- 日志仍不走事件、不扩展核心协议。

## 5. 未完成 / 后续

- 空闲回收是固定 5 分钟，未做成用户可调项；如需“更省内存 / 更快返回”的显式档位，再补设置。
- 禁用日志页只释放 WebView2 与轮询，页面视觉树/VM 仍随 Frame 缓存保留（内存量级远小于浏览器进程）。
- 托盘隐藏时 `WorkingSetTrimmer` 只裁外壳进程 WS；WebView2 由本 ADR 的空闲回收负责。

## 6. 备选与未采用

- **只缓存 `CoreWebView2Environment`**：改动最小，但保不住 Monaco 文档（仍要 158–249 ms 重载），且浏览器进程是否保活不确定。
- **单例宿主 + 页面重挂**：XAML 元素单父，跨页面重挂仍要脱离可视树（与页面缓存同一未验证前提），还要处理投影失步与几何/可见性，复杂度更高；页面缓存已能保住控件与文档，因此未采用。

## 7. 验收

- 日志 → 历史 → 日志：导航 → 恢复完成 ≈40 ms；不出现新的 `CreateWithOptionsAsync` / `Navigate`（对照 `logs-host*` 打点或浏览器进程 `BrowserProcessExited`）。
- 首次打开保持 634–763 ms 量级（不因常驻改造变慢）。
- 挂起期间无 Core 查询（单测 + 人工观察日志页不刷新）。
- 设置里关闭“日志页”后：导航项消失、进入日志页被拒绝、日志页 WebView2 进程退出；
  重新开启后可再次进入（首次重建 0.6–0.8 s）。
- 隐藏桌面冒烟：窗口隐藏/恢复时日志页不刷新、不查询；不可见超过 5 分钟后 WebView2 进程退出。
