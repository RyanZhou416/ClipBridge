# Windows 外壳性能：基线、测量方法与待办

- 更新日期：2026-11-30。
- 范围：`platforms/windows/ClipBridgeShell_CS`（WinUI3 / C# 外壳）及它直接调用的 Rust core FFI。Rust 侧独立优化不在本文范围。
- 本文只写**能复核的测量**和**已落地/待办**。历史巡检的原始 CSV／报告在本地忽略目录 `dist/windows-stutter-sweep-20261120/`，本轮四条线的原始数据在本机 `dist/perf/`；两者都不作为仓库交付文件。

## 0. 结论摘要（2026-11-30，本机 32 逻辑核 / 3840×2160@160Hz / 150% DPI / Windows 10.0.26200）

| 指标 | 实测 | 口径 |
| --- | ---: | --- |
| 进程创建 → 窗口可见 | **286–435 ms** | R2R `publish` 产物、隐藏桌面、冷启动；跨会话/跨批次漂移可达 ±150 ms，只能用配对比较 |
| 进程创建 → 首页可用（`mainpage-loaded`） | **500–830 ms** | 同上；同一天的好/差批次差约 300 ms |
| 窗口可见 → 首页可用 | **220–360 ms** | 同上 |
| 空闲停留首页 | UI 线程 0.19–0.31 ms/帧（160 Hz 预算 6.25 ms 的 3–5%），无 >33 ms 停顿 | `CB_FRAME_TRACE` idle 场景，配对 3 对 |
| 程序化整页滚动 | UI 线程 2.2–2.5 ms/帧（35–40% 预算）、进程 76–95% 单核 | `CB_FRAME_TRACE` scroll 场景；帧 p99 7–11 ms（好样本） |
| 日志页**首次**打开（导航 → 首批内容） | **634–763 ms** | 三次运行；含页面 XAML、WebView2 环境、Monaco 加载、首批 500 行查询与提交 |
| 日志页**再次**打开 | **≈40 ms** | 日志 → 历史 → 日志；页面实例与 WebView2/Monaco 文档常驻（ADR-010），只恢复轮询并补一次增量 |
| 托盘后台 120 s | 平均 CPU **0.48%（单核）**，WS 36→53 MB、私有 138→139 MB | 新版（本日提交）；旧版同口径 0.98% / 私有 147→149 MB |
| 可见空闲内存 | WS 210–220 MB、私有 187–196 MB、GPU 显存约 200 MB | 启动稳定后；托盘隐藏时 WorkingSetTrimmer 把 WS 裁到 36–65 MB，私有字节不变 |
| 打开过日志页之后的常驻 | 外壳进程 WS +60 MB / 私有 +35 MB；日志页 WebView2（6 个进程）WS ≈423 MB | 页面缓存 + 浏览器进程常驻（ADR-010）；首次打开耗时不变 |

## 1. 怎么测（方法学，违反任一条都会得到“看起来很确定但错误”的数字）

1. **绝对数字必须测 `publish`/R2R 产物，不要测 `dotnet build` 输出。** 开发构建没有 ReadyToRun，首调用 JIT 会被算进“功能耗时”。同一棵树：`dotnet build` 的可见/可用约为 426/895 ms，`publish` 为 331/582 ms——两个数字不在同一会话配对，只作方向性证据；结论是**不能拿 build 产物的阶段耗时判断该优化谁**。
2. **用隐藏桌面测量，避免抢焦点。** `scripts/measure-hidden-desktop.ps1` 用 `CreateDesktop` + `CreateProcess(lpDesktop)` 把进程放到不可见桌面：窗口真实显示与合成（数字保真），用户屏幕上什么都看不到。`CB_STARTUP_OFFSCREEN` 会把窗口移到桌面外，DWM 降低渲染优先级，**不能**用来量“可见之后”的工作。
3. **只解析本次 pid 的日志段落。** 应用把每个阶段追加到 `<dataRoot>\startup.log`，每次运行以 `--- run <时间> pid=<pid> ---` 开头；只读“日志尾部”会读到上一轮的旧值（表现为大量 Δ=0）。
4. **测量期间不要轮询读日志文件。** 会与被测进程抢文件锁，实测造成 ±500 ms 离群值。启动 → 固定等待 2.5–3.5 s → 结束进程 → 事后一次性读取。
5. **收益判定用交替配对，不用“改前一批、改后一批”。** 本机同二进制在相邻批次之间可差 ±150 ms（Defender 扫新目录、后台更新、机器负载）。本轮所有结论都来自 A,B,A,B… 的交替单轮配对；没有配对的单轮数字只当线索。
6. **UI 线程成本用 `FrameTrace`，不要用 120 s 进程 CPU 采样替代。** 进程 CPU 受后台进程/省电策略影响；`ui_cpu_ms_per_frame`（`QueryThreadCycleTime` 标定）在配对下更稳定。`CB_FRAME_TRACE=1` 写 `<dataRoot>\frames-*.csv` / `stalls-*.csv` / `uiops-*.csv` / `cost-*.csv` 与 `summary-*.txt`：帧间隔来自 `CompositionTarget.Rendering`（160 Hz 预算 6.25 ms），停顿是后台探针 `DispatcherQueue.TryEnqueue` 的投递→执行延迟。
7. **测试数据隔离。** 在 exe 旁放 `ClipBridge.portable` 可把数据根切到 `<exeDir>\data`，不读写真实用户库；但未配置账号时 core 不会 `Ready`，**不适用于“首页可用/首页数据”口径**——这类测量要么复制一份真实数据根，要么明确注明口径。
8. 亚克力/ Mica 可用 `CB_FRAME_TRACE_ACRYLIC=0|1`、`CB_FRAME_TRACE_MICA=0|1` 在同一构建上 A/B；本轮还用了只在本地补丁里存在的 `CB_PERF_*` 开关（补丁与原始数据在 `dist/perf/`，不随仓库提交）。

## 2. 已落地（2026-11-30，提交 `446a023`）

- **首页统计轮询按页面可见性收口。** `MainViewModel` 是 Singleton，原实现从构造起每 5 s 查三次 Core（`query_cache_stats` 每次全表扫 `content_cache`）并替换三张图表集合。现在页面 `Loaded/Unloaded` 调 `SetHomeVisible`，离开首页即停表；窗口最小化/隐藏到托盘时 `RefreshStatsAsync` 直接返回（不查询、不提交）。
- **统计快照数据未变时不发 Reset。** `BatchObservableCollection.ReplaceAllIfChanged` 逐项比较，内容相同则零通知，避免每 5 s 触发三张图表的 `Children.Clear()` 重建。新增 4 个 MSTest。
- **首页 hero 默认背景图按 1280 宽解码。** 原来 XAML `Image.Source` 绕过 `DecodePixelWidth`，首次加载按 3840×2160 全尺寸解码；现在与用户自定义图共用 1280 常量。配对/同口径对比私有字节约 **−9 MB**。
- **日志页实例常驻 + 会话内复用 WebView2**（[ADR-010](adr/010-windows-logs-page-residency.md)）：`NavigationCacheMode = Required`；离开页面只 `SuspendTracking()`（停轮询/合并窗口、作废在途），返回 `ResumeTrackingAsync()` 补一次增量。再次进入 **≈40 ms**（原 422–751 ms），首次打开不变；挂起期间零 Core 查询（新增 MSTest）。另有 `EnableLogsPage` 设置（关闭后隐藏导航项、拒绝导航并释放 WebView2）与 5 分钟空闲回收（页面/VM 保留，返回时按需重建）。
- **core：修掉 logs.db WAL 复位回路**（见 §3-E）。`logs.db` 的积压阈值从 8 MiB 提到 16 MiB（必须严格大于 `journal_size_limit`）、触发条件改严格 `>`、复位后仍不达标时不再逐秒写 info；新增两条不变量测试。
- **历史页搜索合并**：`HistoryViewModel.ApplyFilters` 改为“在途只保留最新条件”——一次首屏加载未完成时不再逐键 `Clear`+重查，完成后再补最新条件一次；`HistoryIncrementalCollection` 增加过滤代次，旧条件的在途结果直接丢弃（不会把旧筛选插进新列表），并新增 `FirstPageLoaded` 事件作为合并完成信号；2 s 看门狗防止列表不可见时永远卡在“在途”。新增 MSTest：在途查询 + 再次 Refresh → 旧页丢弃、只通知一次首屏完成。
- **视差改为 hero-only 合成层平移**：`ParallaxContentContainer` 不再带 XAML `TranslateTransform`；滚动时只对 hero 背景 `ImageGrid`（非交互、被透明度遮罩）写合成层 `Translation`。实测滚动 UI **2.19–2.53 → 1.30–1.52 ms/帧**（关视差为 1.36–1.43），视差效果保留在背景上；卡片/统计/图表不再逐帧参与变换（视觉变化已获确认）。
- **P3 清理**：网络吞吐统计不再每 5 s 轮询/重绘（core 无字节计数器，恒返回单点 0；图表保持“暂无数据”，等真实计数器再接）；设备页本地别名按 `device_id` 缓存（每轮刷新只对未知对端读设置，编辑时同步缓存）；移除已无代码引用的 `Microsoft.Graphics.Win2D` 包引用。
- **历史搜索延迟实测**（隐藏桌面、真实数据根、模拟快速输入 a/ab/abc）：每键数据完成 1.6–4.8 ms，下一渲染帧 12.2–15.8 ms；Core 查询次数 4（首屏 1 + 三次输入 1 次/键，此数据量下前一笔已完成，合并没有被触发——合并主要防突发并发/旧结果覆盖，已有 MSTest 覆盖）。
- **页面切换：缓存 + 首帧分组布局**
  - `MainPage`、`SettingsPage` 改为 `NavigationCacheMode.Required`：再次进入只重跑订阅与数据刷新，不再重建 XAML 可视树；
  - 首页 hero 位图在缓存页上保留（1280 宽解码约 3.5 MB），返回时不再短暂空白；
  - 设置页首帧只布局第一组卡片，其余 6 组在后续帧逐个展开（内容/顺序不变，把一次约 135 ms 的大布局拆到几帧）。
  - 实测（隐藏桌面、真实数据根、程序化导航）：重复切换 Settings **181–208 → 29–40 ms**、Main **65–86 → 37–45 ms**，History ≈23–27 ms、Devices ≈15–16 ms；UI 停顿 p99 **71 → 26–37 ms**、最大 **302 → 102–121 ms**。
  - **启动空闲预热页面类型**（`PageWarmup`）：首帧后 1.2 s 起，分三帧依次构建 History / Settings / Devices 页面并立即丢弃，只为预热 XAML 类型/JIT/模板解析；进程内只做一次，`CB_DISABLE_PAGE_WARMUP=1` 可关闭。
  - A/B 实测（同一会话相邻两轮）：首次打开 History **160.2 → 35.0 ms**、Settings **78.7 → 64.6 ms**、Devices 21.9 → 19.8 ms；代价是启动后约 1.9–2.2 s 的三帧 UI 工作（约 90 + 40 + 20 ms，已拆帧）。
  - 注意：不长期保留页面实例。Frame 只缓存真正导航过的页面，自行 new 的页面无法塞进 Frame；启动阶段导航一遍会让用户看到页面闪切。页面本体仍由 Frame 按需创建/缓存（Main/Settings 已是 Required），真缓存化只多省 10–20 ms，但要为 History/Devices 补 suspend/resume 生命周期并常驻 VM 订阅，收益/复杂度不合算。
  - **左侧栏选择动画**：点导航项时先更新 `SelectedItem`（指示器动画即刻开始），页面构建/跳转推迟到下一轮 Low 优先级 UI 任务——此前首次打开页面的 90–180 ms 膨胀发生在 `ItemInvoked` 里，会把选择指示器动画挤掉，表现为“有时候没有切换动画”。
- 验证：`scripts/ci/windows.ps1 -OutDir dist/ci/perf-batch1` 通过（240 项 MSTest、0 失败、`dotnet format --verify-no-changes` 全绿）；本轮日志页常驻与 WAL 修复另跑一次全量验证（见提交说明）。
- 效果：托盘后台 120 s 平均 CPU **0.98% → 0.48%（单核）**；可见空闲的 `ui_cpu_ms_per_frame` 旧 0.307 → 新 0.263（配对 3 对）；首页 idle 帧 p99 8.6 → 7.3 ms（单轮）。

## 3. 四条线诊断（2026-11-30）

### A. 冷启动尾段：已接近当前架构的地板

阶段（R2R 好批次，ms，距进程创建）：WinAppSDK 自举 ~120 → App 构造完 143 → WinUI `OnLaunched` 转发 169 → 单实例 `AppInstance` 182 → 旧数据导入检查 188 → DI 解析 `ActivationService` 203 → 主题读取同步前缀 + 窗口构造入口 233 → `MainWindow` 构造完 247 → **标题栏扩展 329（+80）** → 窗口可见 346 → 核心就绪 405 → 延迟构建 Shell 408 → ShellPage XAML 449 → 重套主题 470 → MainPage XAML 490 → **首页首次布局 582（+88）** → 图表首绘 606 → 背景图 611。

| 候选 | 配对结果 | 判定 |
| --- | --- | --- |
| 标题栏扩展挪到窗口可见之后 | 8 对：可见 **−57.3 ms**、可用 **+28.2 ms**、可见后窗口吸收约 100 ms | 只是把“空窗口”提前显示，净收益为负，且会看到标准标题栏→扩展的跳变。**不做** |
| 改用 `AppWindow.TitleBar.ExtendsContentIntoTitleBar` | 单批：可见与基线相当（401 vs 378–435 ms） | 同样的内容扩展成本，**无收益** |
| 主题读取（同步前缀约 30 ms）挪线程池 | 6 对：可见 +33.9 ms、可用 +32.2 ms | 更差（等待变长），**不做** |
| 去掉 hero 图 + 折叠遮罩 + 关亚克力 | 6 对：首页首次布局 **−1 ms（中位）**，私有字节 **−52 MB** | 这段布局不是它们造成的；它们只影响内存/GPU（见 D） |

固定项里可动的只剩：单实例 `AppInstance` 13 ms、`ActivationService` DI 解析 14 ms、窗口构造 14–20 ms；WinAppSDK 自举 ~120 ms 与 WinUI `OnLaunched` 转发 ~25 ms 属于框架成本。**结论（针对 v3 现有架构）：冷启动尾段继续压需要结构性改动（页面分区延迟创建、标题栏自绘方案），收益不确定，v3 阶段暂不投入；v4 切代阶段的性能目标预算（窗口可见 ≤350 ms / 首页可用 ≤600 ms 及零拷贝/FTS5 预算）见 [architecture-v4.md](<architecture-v4.md>) §7.3。**

### B. 日志页首开：每次进入都重建 WebView2 环境与 Monaco

首次打开（导航请求 → 首批内容确认，3 次运行）：

| 阶段 | 耗时 |
| --- | ---: |
| 页面 XAML + 导航 | 152–170 ms |
| WebView2 环境 + 控件初始化（`CreateWithOptionsAsync` + `EnsureCoreWebView2Async`） | **261–283 ms** |
| Monaco 文档导航 + protocol ready（本地 `index.html` + 2.84 MB 资产） | **171–249 ms** |
| 首批 500 行查询 + 投影 + JS 提交确认 | 31–39 ms |
| 合计 | **634–763 ms** |

再次进入（日志 → 历史 → 日志，2 次运行）：页面 XAML 只要 31–37 ms（省约 120 ms），但 **WebView2 环境重建 274–439 ms、Monaco 158–232 ms**，合计 422–751 ms——没有变快。页面卸载时 `LogDocumentHost.Dispose` 关闭 view，下次重新 `CoreWebView2Environment` 并重新加载文档。

**结论：成本在 WebView2 浏览器进程/环境与 Monaco 文档重载，不在页面 XAML、SQLite 或 FFI。** 已落地方案（[ADR-010](adr/010-windows-logs-page-residency.md)）：`LogsPage.NavigationCacheMode = Required` + 离开时 `LogsViewModel.SuspendTracking()`（停 1 s 轮询与 200 ms 合并、作废在途），返回时 `ResumeTrackingAsync()` 只补一次增量。实测再次进入 **≈40 ms**（导航 26 ms + 恢复 13 ms），首次打开不变。代价：外壳进程 WS +60 MB / 私有 +35 MB；日志页 WebView2 的 6 个 `msedgewebview2.exe` 进程合计 WS ≈423 MB（Monaco 编辑器形态的固有成本）。**回收策略**：页面不可见（导航离开/窗口隐藏/最小化）超过 5 分钟释放 WebView2；设置 `EnableLogsPage=false` 会隐藏导航项、拒绝导航并立即释放。未采用：只缓存环境（保不住 Monaco）、单例宿主重挂（更复杂且同样依赖“控件脱离可视树后存活”）。

### C. 滚动体感：视差是最大的单帧 UI 成本，亚克力是 GPU/进程成本

程序化整页滚动 18–22 s（160 Hz）：

| 变体 | UI ms/帧 | 帧 p99 | 进程 CPU | GPU 显存 |
| --- | ---: | ---: | ---: | ---: |
| 基线 | 2.19–2.53 | 7–11 ms（差样本 20.5） | 76–95% 单核 | 236–271 MB |
| **关视差**（配对 4 对，非常一致） | **1.36–1.43（−44%）** | 6.8–8.8 ms | — | ~237 MB |
| **hero-only 合成层视差**（已落地；卡片/统计不再位移） | **1.30–1.52**（2 轮） | 8.2–10.1 ms | 74–79% | 220–224 MB |
| 关卡片/统计卡亚克力 | 1.94（−11%） | 7.9 ms | −27%（58%） | **−62 MB** |
| 折叠 hero 遮罩 | 无变化 | — | — | −27 MB |

- 视差每帧改 `ParallaxContentContainer.TranslateTransform.Y`，其子树包含卡片条、统计卡与三张图；`RenderTransform` 不触发布局，但每帧都会让这大片子树重新合成。**1.1 ms/帧的 UI 线程成本在 160 Hz 上占预算约 18%。**
- 亚克力是 19 层 host-backdrop（10 张卡片 + 9 个统计/图表容器），成本主要在 DWM/GPU 与合成线程；UI 线程只省 11%。
- **结论（2026-11-30 追加实验）**：
  - 合成层 `Translation` 视差（视觉不变）把 UI 降回约 1.6–2.6 ms/帧（配对 −1.3 ms/帧），但 **XAML 命中测试不跟随合成层平移**：同一位置自检 `mode=xaml` 命中卡片、`mode=composition` 命中 hero 图。卡片点击会错位，**不可用**。
  - 视差节流（每 2/3 帧写一次）与“亚像素最小位移”阈值：配对 5 对中位仅 −0.3 ms/帧、方向不一致——成本来自“子树带 XAML 变换”本身，不是写值频率，**没有安全的实现层优化**。
  - 亚克力改 in-app 变体：成本无稳定收益（GPU −17 MB 量级），观感待定；未采用。
  - 因此保留现状：视差用 XAML `TranslateTransform`（效果与命中测试都正确），亚克力用 host-backdrop。要继续降只能改视觉结构（缩小被变换子树 / 减少亚克力层数），属于产品决策。

### D. 持续后台与内存：后台轮询已收口，主要开销是常驻可视资源

- **后台 CPU**：`--startup-to-tray` 隐藏运行 120 s，旧版 0.98% 单核 → 新版 **0.48%**；可见空闲配对 trace：旧 0.307 → 新 0.263 ms/帧（新版不差）。
- **内存**：可见稳定后 WS 210–220 MB、私有 187–196 MB；托盘隐藏后 WorkingSetTrimmer 把 WS 裁到 36–65 MB，**私有仍占 138–149 MB**。新版比旧版私有低约 9 MB（hero 解码）。
- **常驻可视资源的代价**：hero 遮罩（两个 `CompositionVisualSurface`）约 **24 MB** 私有；9+10 层 host-backdrop 亚克力约 **28 MB** 私有、**50 MB GPU**；两者一起去掉私有 −52 MB。
- GPU 显存：空闲约 200 MB、滚动 236–271 MB，关亚克力后 184–209 MB。对托盘常驻的剪贴板工具偏高，主要来自 WinUI 合成/亚克力，而不是 core。
- 线程 62–75、句柄约 1530–1590，120 s 内稳定；未见泄漏迹象（更长时间、真实复制流量下的观察仍缺）。
- **日志页常驻的额外成本**：打开过日志页后外壳进程 WS +60 MB / 私有 +35 MB，另有日志页 WebView2 的 6 个进程 WS ≈423 MB。挂起期间不再轮询/查询 Core；页面不可见超过 5 分钟或设置关闭日志页后释放 WebView2（ADR-010）。

### E. 附带修复：logs.db 的 WAL 复位回路（core）

`logs.db` 的 WAL 积压阈值曾是 8 MiB，`journal_size_limit` 也是 8 MiB，触发条件用 `wal_bytes >= threshold`；而 `PASSIVE+RESTART` 不截断文件，下一次提交只把 `-wal` 截回 `journal_size_limit`（仍等于阈值）——于是**每秒复位一次**，每次复位又写一条 info 日志进 logs.db，而这条日志本身又产生 WAL 写入，形成自持回路（用户可见“每 0.7–1.3 s 一条 `logs.db WAL 超过阈值，已 PASSIVE+RESTART 复位`”）。

修复（`cb_core`）：logs 阈值 8 → **16 MiB**（严格大于上限）、触发比较改为严格 `>`、复位后若仍不低于阈值只记 debug（不再逐秒写 info）；新增两条不变量测试：`LOGS_/CORE_WAL_BACKLOG_THRESHOLD_BYTES > journal_size_limit`。

## 4. 待办（按“影响 × 证据强度”排序）

| 优先级 | 项目 | 证据 / 预期 | 决策点 |
| --- | --- | --- | --- |
| — | ~~日志页复用 WebView2 环境~~（**已落地**，见 ADR-010） | 再次进入 422–751 ms → **≈40 ms**；首次打开不变 | 已完成：`EnableLogsPage` 设置（隐藏导航项/拒绝导航/释放 WebView2）+ 5 分钟空闲回收；回收时长暂不可配 |
| — | ~~视差改合成层~~（**已评估，不可用**） | 合成层能省 −1.3 ms/帧，但命中测试不跟随 → 卡片点击错位 | 只剩视觉方案：缩小被变换子树（需产品决策） |
| P2 | **亚克力默认值 / 类型** | 关：UI −11%、进程 −27%、GPU −62 MB；另有 ~28 MB 私有 | 视觉产品决策；可先试 in-app 亚克力（`AcrylicInAppFillColorDefaultBrush`）再决定 |
| P2 | **hero 遮罩换实现** | 约 24 MB 私有 + 27 MB GPU，但与布局耗时无关 | 视觉：能否用 `Image.OpacityMask`/预烘焙渐变图替代离屏遮罩 |
| — | ~~历史页搜索逐键重查~~（**已落地**） | 在途合并 + 过滤代次丢弃旧结果 + `FirstPageLoaded`；突发输入从 O(按键数) 次清空/重查降为 ≤2 次 | 后续可补“按键 → 列表更新”的实测延迟 |
| — | ~~卡片/历史行 realize 预计算~~（**已实测否决**） | 基线：首页卡片 0.49 ms/张、状态徽标 0.11 ms、历史行 0.21 ms/行（n=4）；缓存引用/画刷的改动落在噪声内（0.98 vs 0.49） | 收益 <1 ms/次且一次性，不值得复杂度，已回退 |
| — | ~~网络吞吐统计恒 0 仍轮询~~（**已落地**） | 停止 5 s 查询/重绘，图表显示“暂无数据”；等 core 真实计数器再接 | 功能决策已定 |
| — | ~~设备页 N+1 次设置读取 + Timer 退订~~（**已落地**） | 别名按 device_id 缓存，只有未知对端才读设置、编辑时同步缓存；10 s 刷新 Timer 与 300 ms 去抖 Timer 的 Tick 在 OnNavigatedFrom 成对解除、OnNavigatedTo 重新订阅，重复进入不叠加 Handler | — |
| — | ~~Win2D 包引用残留~~（**已落地**） | 无代码引用；已移除包引用 | — |

## 5. 不要重复的结论（已实测否决或已被取代）

- **标题栏扩展挪到窗口之后**：可见 −57 ms 但可用 +28 ms，净负（8 对）。
- **`AppWindow.TitleBar` 代替 `Window.ExtendsContentIntoTitleBar`**：无收益。
- **主题读取挪线程池**：可见/可用各 +33 ms，更差（6 对）。
- **“hero 图/遮罩/亚克力拖慢首页首次布局”**：配对 −1 ms，不成立；它们只影响内存/GPU。
- **整片内容（卡片/统计）用合成层 `Translation` 做视差**：省约 1.3 ms/帧，但 XAML 命中测试不跟随（同点自检 composition 命中 hero 而非卡片），交互错位，不可用；改为只对非交互的 hero 背景使用（已落地）。
- **视差节流 / 亚像素阈值**：配对无稳定收益（中位 −0.3 ms/帧），成本来自变换本身而非写值频率。
- **in-app 亚克力替换 host-backdrop**：成本无稳定收益，观感待定。
- **用 120 s 进程 CPU 采样判断 UI 成本**：同版本两次可差 0.6%，与 FrameTrace 的配对结果相反；以后只用 FrameTrace 的 `ui_cpu`。
- **“延迟构建 Shell 用 Normal 优先级”**：可见 +11.5 ms、可用 +44.7 ms，两项都更差；固定 Low。
- **“主题 = Default 时跳过重套主题”**：配对中位 +23.4 ms、仅 2/8 更快；那 89 ms 是 `Content` 赋值后的首次布局，不是赋值本身。
- **关闭 Mica / 窗口图标**：交替 A/B 为噪声（+21 / −2 ms，同向对数不足）；测量开关已删除，只保留打点。
- **WinUIEx 基类**：移除后 −35.1 ms（9/9 同向），已固定为普通 `Window`。
- **通知注册 + 启动日志自检**：从 UI 线程移到线程池，“图表/背景图就绪”−70.1 ms（6 对中 4 对同向）。
- **ReadyToRun**：发布默认开启，历史 A/B −37.5 ms（8/9 同向）。
- **剪贴板固定 200 ms 防抖**：已移除，合成快照 → 真实 Core 接收 P50/P95 202.6/204.1 ms → 0.98/1.22 ms（历史证据，两组 DLL 不同构建）。
- **图表 100 ms 定时重绘 / 每次 `new BitmapCache()`**：已删除；现在是脏标记 + Low 优先级合并重绘，3 个 Canvas 的 `CacheMode="BitmapCache"` 仍保留（重绘时缓存失效，收益存疑）。
- **旧 TableView / 原生 ListView 日志页**：已被 Monaco 单视图取代（[ADR-009](adr/009-windows-log-monaco-host.md)），旧的同步提交/集合通知实测不再是当前实现的成本来源。

## 6. 相关文件

- 启动打点：`platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/Helpers/StartupTrace.cs`（`CB_STARTUP_TRACE=1`）
- 帧/停顿/成本：`Helpers/FrameTrace.cs`（`CB_FRAME_TRACE=1` 及 `_SCENARIO/_SECONDS/_READY_SECONDS/_ACRYLIC/_MICA`）
- 启动测量入口：`scripts/measure-startup.ps1`（方法学见 `scripts/README.md`）、`scripts/measure-hidden-desktop.ps1`
- 历史巡检：本地忽略目录 `dist/windows-stutter-sweep-20261120/`（报告、CSV、分段结论）
- 本轮四条线原始数据与临时探针补丁：本机 `dist/perf/`（含 `perf-probe.patch`、`measure-hidden.ps1`、`measure-background.ps1`、`run-hidden.ps1`、`screenshot-window.ps1`），不提交
