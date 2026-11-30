# Windows 外壳性能：基线、测量方法与待办

- 更新日期：2026-11-30。
- 范围：`platforms/windows/ClipBridgeShell_CS`（WinUI3 / C# 外壳）及它直接调用的 Rust core FFI。Rust 侧独立优化不在本文范围。
- 本文只写**能复核的测量**和**已落地/待办**。历史巡检的原始 CSV／报告在本地忽略目录 `dist/windows-stutter-sweep-20261120/`，不作为仓库交付文件。

## 0. 结论摘要（2026-11-30，本机 32 逻辑核 / 3840×2160@160Hz / 150% DPI / Windows 10.0.26200）

| 指标 | 实测（中位） | 口径 |
| --- | ---: | --- |
| 进程创建 → 窗口可见 | **286 ms** | R2R `publish` 产物、隐藏桌面、冷启动 n=5（同日更早一次同二进制为 331 ms，见 §4 噪声） |
| 进程创建 → 首页可用（`mainpage-loaded`） | **504 ms** | 同上（同日更早为 582 ms） |
| 窗口可见 → 首页可用 | **222 ms** | 同上 |
| 工作集 / 私有字节 | 219 MB / 204 MB | 启动后 3.5 s 采样 |
| 空闲停留首页（22 s） | UI 线程 0.19–0.22 ms/帧（160 Hz 预算 6.25 ms 的 3%） | `CB_FRAME_TRACE` idle 场景；无 >33 ms 停顿 |
| 程序化整页滚动（22 s） | UI 线程 2.19 ms/帧（35%）、进程 CPU 76% 单核 | `CB_FRAME_TRACE` scroll 场景；帧 p99 11.0 ms，>12.5 ms 帧占 0.58% |
| 同上，**关闭卡片/统计卡亚克力** | UI 1.94 ms/帧（−11%）、进程 CPU 58%（−27%）、GPU 显存 −62 MB | 同一构建、`CB_FRAME_TRACE_ACRYLIC=0|1` 交替；帧 p99 7.9 ms，>12.5 ms 帧 0.21% |
| 日志页首次打开 | ≈1.0–1.2 s | **历史证据**（`dist/windows-stutter-sweep-20261120/`，2026-11-20，含 WebView2 创建/导航；不是本轮提交的测量） |

冷启动阶段（一次典型 R2R run，单位 ms，距进程创建）：WinAppSDK 自举 120 → App 构造完 143 → `OnLaunched` 169 → 单实例检查完 182 → 窗口构造 232 → 占位内容 249 → **标题栏扩展 329（+79）** → 窗口可见 346 → core 就绪 405 → 延迟构建 Shell 408 → ShellPage XAML 449 → 重套主题 470 → MainPage XAML 490 → **首页首次布局 582（+88）** → 图表首绘 606 → 背景图 611。

## 1. 怎么测（方法学，违反任一条都会得到“看起来很确定但错误”的数字）

1. **绝对数字必须测 `publish`/R2R 产物，不要测 `dotnet build` 输出。** 开发构建没有 ReadyToRun，首调用 JIT 会被算进“功能耗时”。同一棵树：`dotnet build` 的可见/可用约为 426/895 ms，`publish` 为 331/582 ms——两个数字不在同一会话配对，只作方向性证据；结论是**不能拿 build 产物的阶段耗时判断该优化谁**（例如“主题读取同步前缀 33 ms”在 R2R 里仍有 ~30 ms，但 MainPage 首次布局从 138 ms 降到 88 ms，差额大部分是 JIT）。
2. **用隐藏桌面测量，避免抢焦点。** `scripts/measure-hidden-desktop.ps1` 用 `CreateDesktop` + `CreateProcess(lpDesktop)` 把进程放到不可见桌面：窗口真实显示与合成（数字保真），用户屏幕上什么都看不到。`CB_STARTUP_OFFSCREEN` 会把窗口移到桌面外，DWM 降低渲染优先级，**不能**用来量“可见之后”的工作。
3. **只解析本次 pid 的日志段落。** 应用把每个阶段追加到 `<dataRoot>\startup.log`，每次运行以 `--- run <时间> pid=<pid> ---` 开头；只读“日志尾部”会读到上一轮的旧值（表现为大量 Δ=0）。
4. **测量期间不要轮询读日志文件。** 会与被测进程抢文件锁，实测造成 ±500 ms 离群值。启动 → 固定等待 2.5–3.5 s → 结束进程 → 事后一次性读取。
5. **配对比较，先跑零假设检验。** 单对噪声约 ±35 ms，且有“后测略快”的系统偏差；**收益必须超过约 15 ms** 才判定为真。跨会话的绝对值可差 100–200 ms（机器负载、Defender、后台编译），不要把不同时间的数字直接相减。
6. **帧/停顿口径用 `FrameTrace`。** `CB_FRAME_TRACE=1` 写 `<dataRoot>\frames-*.csv` / `stalls-*.csv` / `uiops-*.csv` / `cost-*.csv` 与 `summary-*.txt`：
   - 帧间隔来自 `CompositionTarget.Rendering`；160 Hz 预算 6.25 ms，p99/1% low 比均值有意义；
   - 停顿 = 后台探针 `DispatcherQueue.TryEnqueue` 的投递→执行延迟，直接量化 UI 线程被占住的时间；
   - `ui_cpu_*` 用 `QueryThreadCycleTime` 标定（本机 `GetThreadTimes` 对高频唤醒线程少记数倍）；
   - 亚克力/ Mica 可用 `CB_FRAME_TRACE_ACRYLIC=0|1`、`CB_FRAME_TRACE_MICA=0|1` 在同一构建上 A/B。
7. **测试数据隔离。** 在 exe 旁放 `ClipBridge.portable` 可把数据根切到 `<exeDir>\data`，不读写真实用户库；但未配置账号时 core 不会 `Ready`，**不适用于“首页可用/首页数据”口径**——这类测量要么复制一份真实数据根，要么明确注明口径。
8. 日志页等分页路径的实页测量沿用 `dist/windows-stutter-sweep-20261120/` 的宿主方式（同一 WinUI 宿主、非激活合成数据、真实页面/ViewModel），不在本文重复。

## 2. 本轮已落地（2026-11-30）

- **首页 hero 默认背景图按 1280 宽解码。** 原来 XAML `Image.Source="ms-appx:///Assets/background.jpg"` 绕过 `DecodePixelWidth`，首次加载按 3840×2160 全尺寸解码（BGRA ≈33 MB）；现在 XAML 用 `<BitmapImage DecodePixelWidth="1280">`，与用户自定义图的 `BackgroundDecodePixelWidth` 常量一致（`MainPage.xaml`、`MainPage.xaml.cs`）。启动中位数无回归；工作集中位 219→211 MB（同日、连续两组各 5 次，噪声内，仅供参考）；截图确认半透明遮罩与视觉不变。
- **首页统计轮询按页面可见性收口。** `MainViewModel` 是 Singleton，原实现从构造起每 5 s 查三次 Core（`query_cache_stats` 每次全表扫 `content_cache`）并替换三张图表集合。现在：页面 `Loaded/Unloaded` 调 `SetHomeVisible`，离开首页即停表；窗口最小化/隐藏到托盘时 `RefreshStatsAsync` 直接返回（不查询、不提交）；窗口恢复后下一拍自然刷新。
- **统计快照数据未变时不发 Reset。** `BatchObservableCollection.ReplaceAllIfChanged` 逐项比较，内容相同则零通知，避免每 5 s 触发三张图表的 `Children.Clear()` 重建。新增 4 个 MSTest。
- 验证：`scripts/ci/windows.ps1 -OutDir dist/ci/perf-batch1` 通过（240 项 MSTest、0 失败、`dotnet format --verify-no-changes` 全绿）。
- 效果（同一 R2R 产物、idle 22 s，单次样本，方向性）：UI 线程 0.2246→0.1910 ms/帧、停顿 p99 2.25→1.12 ms、max 14.99→5.46 ms、帧 p99 8.61→7.31 ms；`ffi_calls` 保持 19（首页可见时统计仍在查，未误伤）。

## 3. 待办（按“影响 × 证据强度”排序）

| 优先级 | 项目 | 证据 / 预期 | 风险与决策点 |
| --- | --- | --- | --- |
| P1 | **标题栏扩展 70–106 ms**（`ActivationService.cs:102` 的 `ExtendsContentIntoTitleBar = true`，紧跟占位内容之后） | 每次启动、UI 线程同步；占“到窗口可见”的 25–30%。代码注释记录过“先放内容再扩展”已省约 20 ms | 候选：① 改 `AppWindow.TitleBar.ExtendsContentIntoTitleBar` + 手工 drag 区；② 延后到首帧后（窗口会先显示标准标题栏再跳变）。都会动视觉/交互，需要决策后 A/B |
| P1 | **首页首次布局 84–103 ms**（`mainpage-loaded`） | R2R 下仍是可见后最大单项；同页还有 hero `OpacityMaskView` 两个离屏面、9 处统计卡亚克力、10 张卡片模板 | 先拆分归因（hero / 统计卡 / 卡片条）再动；视觉相关改动需评审 |
| P1 | **日志页每次进入约 1 s** | 每次导航都重建 WebView2 环境并重新加载 2.84 MB 离线 Monaco（`LogsPage.xaml.cs`、`LogDocumentHost.cs`，历史巡检 1.0–1.2 s） | 候选：复用 `CoreWebView2Environment`／启动后预热／改导航缓存。内存与首开延迟的权衡需要决策 |
| P2 | **滚动亚克力成本** | 关闭卡片/统计卡亚克力：UI −11%、进程 CPU −27%、GPU 显存 −62 MB（§0） | 视觉产品决策；另有现成设置开关，可先评估默认值 |
| P2 | **历史页搜索逐键重查** | `FilterText` 每次变化 → `Source.Refresh` → `Clear()` + 游标重置 + 重拉第一页（`HistoryViewModel` / `HistoryIncrementalCollection`），无“在途合并” | 改成日志页那套“空闲立即调度、在途只留最新条件”，风险低 |
| P2 | **每卡 realize 约 5 次视觉树遍历** | `MainPage.xaml.cs` 的 `Loaded` 里多次 `FindVisualChildByName` 递归 + `GetItemState` 线性扫传输列表 | 句柄缓存或改绑定；工作量中等 |
| P3 | 网络吞吐统计恒为 0 仍每 5 s 查询/重绘 | `query_net_stats` 固定返回一个 0 点（core 无字节计数器） | 功能决策：删图或等真实计数器 |
| P3 | 设备页每次导航 N+1 次设置读取、Timer 订阅不撤 | `DevicesViewModel` | 顺手可修 |
| P3 | `Microsoft.Graphics.Win2D` 已无代码引用，仍是包引用 | 全仓无 `CanvasControl`/`Microsoft.Graphics.*` | 清理可缩发布体积，与性能无直接关系 |

## 4. 不要重复的结论（已实测否决或已被取代）

- **“延迟构建 Shell 用 Normal 优先级”**：可见 +11.5 ms、可用 +44.7 ms，两项都更差；固定 Low。
- **“主题 = Default 时跳过重套主题”**：配对中位 +23.4 ms、仅 2/8 更快；那 89 ms 是 `Content` 赋值后的首次布局，不是赋值本身。
- **关闭 Mica / 窗口图标**：交替 A/B 为噪声（+21 / −2 ms，同向对数不足）；测量开关已删除，只保留打点。
- **WinUIEx 基类**：移除后 −35.1 ms（9/9 同向），已固定为普通 `Window`。
- **通知注册 + 启动日志自检**：从 UI 线程移到线程池，“图表/背景图就绪”−70.1 ms（6 对中 4 对同向）。
- **ReadyToRun**：发布默认开启，历史 A/B −37.5 ms（8/9 同向）。
- **剪贴板固定 200 ms 防抖**：已移除，合成快照 → 真实 Core 接收 P50/P95 202.6/204.1 ms → 0.98/1.22 ms（历史证据，两组 DLL 不同构建）。
- **图表 100 ms 定时重绘 / 每次 `new BitmapCache()`**：已删除；现在是脏标记 + Low 优先级合并重绘，3 个 Canvas 的 `CacheMode="BitmapCache"` 仍保留（重绘时缓存失效，收益存疑，见 P3）。
- **旧 TableView / 原生 ListView 日志页**：已被 Monaco 单视图取代（[ADR-009](adr/009-windows-log-monaco-host.md)），旧的同步提交/集合通知实测不再是当前实现的成本来源。

## 5. 相关文件

- 启动打点：`platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/Helpers/StartupTrace.cs`（`CB_STARTUP_TRACE=1`）
- 帧/停顿/成本：`Helpers/FrameTrace.cs`（`CB_FRAME_TRACE=1` 及 `_SCENARIO/_SECONDS/_READY_SECONDS/_ACRYLIC/_MICA`）
- 启动测量入口：`scripts/measure-startup.ps1`（方法学见 `scripts/README.md`）、`scripts/measure-hidden-desktop.ps1`
- 历史巡检：本地忽略目录 `dist/windows-stutter-sweep-20261120/`（报告、CSV、分段结论）
