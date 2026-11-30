using System.Threading.Channels;
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using Microsoft.Extensions.Logging;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Services;

public class ClipboardWatcher
{
    private readonly IClipboardService _clipboardService;
    private readonly ICoreHostService _coreHostService;
    private readonly IngestPolicy _policy;
    private readonly ILocalSettingsService _settingsService;
    private readonly ILogger<ClipboardWatcher>? _logger;

    // 单次采集会话最多排队的快照数。超过上界时显式拒绝最新快照（并记录溢出计数），
    // 绝不静默覆盖已排队快照，从而保留已经接受内容的先后顺序。
    internal const int MaxQueuedSnapshots = 64;

    private readonly object _sync = new();
    private readonly Channel<QueuedSnapshot> _queue;

    private Task? _consumerTask;
    private EventHandler<ClipboardSnapshot>? _contentChangedHandler;
    private bool _isListening;
    private bool _isInitialized;
    // 采集开关的权威状态：剪贴板采集只由本类作为唯一入口，开关必须在这里生效
    private bool _isCaptureEnabled;
    private bool _isShuttingDown;
    // 每次采集开关变化都会推进代次。旧代次中已经排队的快照直接丢弃；
    // 已经开始的 Core 调用允许完成，但不参与新会话的日志/状态推进
    // （去重状态由 IngestLedger 单方面按 Core 事件推进，见 IngestPolicy）。
    private long _captureSession;
    // 设置读取的代次：异步读取完成时如果已有更新的读取或已关闭，旧结果必须丢弃。
    private long _settingsReadVersion;
    private int _overflowCount;

    // 配置：设置键名
    private const string CaptureEnabledKey = "IsClipboardCaptureEnabled";

    public ClipboardWatcher(
        IClipboardService clipboardService,
        ICoreHostService coreHostService,
        ILocalSettingsService settingsService,
        ILoggerFactory? loggerFactory = null,
        IngestLedger? ingestLedger = null)
    {
        _clipboardService = clipboardService;
        _coreHostService = coreHostService;
        _settingsService = settingsService;
        _logger = loggerFactory?.CreateLogger<ClipboardWatcher>();

        // 去重账本必须与事件泵共享同一个实例：命令只登记 pending，
        // 去重状态由 ITEM_META_ADDED / INGEST_REJECTED 事件推进（核心文档 4.5.1 / 4.5.6）。
        var ledger = ingestLedger ?? new IngestLedger();
        _policy = new IngestPolicy(_clipboardService, ledger);

        _queue = Channel.CreateBounded<QueuedSnapshot>(new BoundedChannelOptions(MaxQueuedSnapshots)
        {
            FullMode = BoundedChannelFullMode.Wait,
            // 消费循环之外，Stop/Shutdown 还会排空队列，因此不能声明 SingleReader。
            SingleReader = false,
            SingleWriter = false,
            AllowSynchronousContinuations = false,
        });
    }

    internal int OverflowCount
    {
        get
        {
            lock (_sync)
            {
                return _overflowCount;
            }
        }
    }

    /// <summary>测试/诊断用：当前后台消费任务；Shutdown 后可等待它把已开始的调用收尾。</summary>
    internal Task ConsumerCompletion
    {
        get
        {
            lock (_sync)
            {
                return _consumerTask ?? Task.CompletedTask;
            }
        }
    }

    public void SetCaptureState(bool isEnabled)
    {
        ApplyCaptureState(isEnabled, expectedReadVersion: null);
    }

    private bool ApplyCaptureState(bool isEnabled, long? expectedReadVersion)
    {
        bool enabledNow;
        bool changed;
        lock (_sync)
        {
            if (_isShuttingDown || (expectedReadVersion is long version && version != _settingsReadVersion))
            {
                // An older settings read must not override a later toggle or shutdown.
                return false;
            }

            if (expectedReadVersion is null)
            {
                _settingsReadVersion++;
            }

            changed = isEnabled != _isCaptureEnabled;
            if (changed)
            {
                _isCaptureEnabled = isEnabled;
                _captureSession++;
                // 关闭采集时立即清空排队项：旧会话的快照不得在重新开启后继续生效。
                ClearQueuedSnapshots();
            }

            enabledNow = _isCaptureEnabled;
            if (enabledNow)
            {
                StartListening();
            }
            else
            {
                StopListening();
            }
        }

        if (changed)
        {
            _logger?.LogInformation(
                enabledNow ? "Clipboard monitoring started" : "Clipboard monitoring stopped");
        }

        return true;
    }

    public void Shutdown()
    {
        lock (_sync)
        {
            if (_isShuttingDown)
            {
                return;
            }

            _isShuttingDown = true;
            _isCaptureEnabled = false;
            _captureSession++;
            _settingsService.SettingChanged -= OnSettingChanged;
            StopListening();
            ClearQueuedSnapshots();
            // 完成写入端：消费循环处理完已经开始的 Core 调用后自然退出，不强行取消。
            _queue.Writer.TryComplete();
        }

        _logger?.LogInformation("Clipboard monitoring stopped (shutdown)");
    }

    public async void Initialize()
    {
        long readVersion;
        lock (_sync)
        {
            if (_isInitialized || _isShuttingDown)
            {
                return;
            }

            _settingsService.SettingChanged += OnSettingChanged;
            _isInitialized = true;
            readVersion = ++_settingsReadVersion;
        }

        var isEnabled = await _settingsService.ReadSettingAsync<bool?>(CaptureEnabledKey) ?? true;
        ApplyCaptureState(isEnabled, readVersion);
    }

    private void StartListening()
    {
        if (!_isListening)
        {
            // 把当前采集代次绑定到订阅处理器：服务端可能在取消订阅前已经捕获了旧委托，
            // 旧委托在重新开启后到达时必须被代次检查拒绝，不能借用新代次生效。
            var session = _captureSession;
            var handler = new EventHandler<ClipboardSnapshot>(
                (sender, snapshot) => OnClipboardContentChanged(session, snapshot));
            _contentChangedHandler = handler;
            _clipboardService.ContentChanged += handler;
            _isListening = true;
        }

        EnsureConsumerStarted();
    }

    private void StopListening()
    {
        if (!_isListening)
        {
            return;
        }

        var handler = _contentChangedHandler;
        _contentChangedHandler = null;
        _isListening = false;
        if (handler != null)
        {
            _clipboardService.ContentChanged -= handler;
        }
    }

    private void EnsureConsumerStarted()
    {
        if (_isShuttingDown || _consumerTask is { IsCompleted: false })
        {
            return;
        }

        _consumerTask = Task.Run(ConsumeAsync);
    }

    /// <summary>
    /// 事件处理器只做入队，不读剪贴板、不做防抖延迟。
    /// 来自任意线程的事件在这里通过同一把锁与开关/代次同步。
    /// </summary>
    private void OnClipboardContentChanged(long session, ClipboardSnapshot snapshot)
    {
        var rejectedCount = 0;
        lock (_sync)
        {
            // 旧订阅委托可能在取消订阅之后才被服务端调用：代次不匹配时直接忽略。
            if (_isShuttingDown || !_isCaptureEnabled || session != _captureSession)
            {
                return;
            }

            var item = new QueuedSnapshot(snapshot, session);
            if (_queue.Writer.TryWrite(item))
            {
                return;
            }

            // 队列满：拒绝最新快照，已排队的 A/B 不被覆盖。
            _overflowCount++;
            rejectedCount = _overflowCount;
        }

        _logger?.LogWarning(
            "Clipboard ingest queue is full (capacity {Capacity}); rejected newest snapshot. Total rejected snapshots: {RejectedCount}",
            MaxQueuedSnapshots,
            rejectedCount);
        System.Diagnostics.Debug.WriteLine(
            $"[ClipboardWatcher] ingest queue full (capacity {MaxQueuedSnapshots}); rejected newest snapshot (total rejected: {rejectedCount})");
    }

    private async Task ConsumeAsync()
    {
        while (true)
        {
            QueuedSnapshot item;
            try
            {
                if (!await _queue.Reader.WaitToReadAsync().ConfigureAwait(false))
                {
                    return;
                }

                if (!_queue.Reader.TryRead(out item))
                {
                    continue;
                }
            }
            catch (ChannelClosedException)
            {
                return;
            }

            try
            {
                await ProcessQueuedSnapshotAsync(item).ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                _logger?.LogError(ex, "Failed to process clipboard change");
            }
        }
    }

    private async Task ProcessQueuedSnapshotAsync(QueuedSnapshot item)
    {
        long session;
        lock (_sync)
        {
            // 开关关闭、已 Shutdown 或属于旧会话的排队项直接丢弃。
            if (_isShuttingDown || !_isCaptureEnabled || item.Session != _captureSession)
            {
                return;
            }

            session = _captureSession;
        }

        // 确保 Core 准备好了
        if (_coreHostService.State != CoreState.Ready)
        {
            return;
        }

        var snapshot = item.Snapshot;

        // 策略判断
        var decision = _policy.Decide(snapshot);
        if (decision.Type != IngestDecisionType.Allow)
        {
            _logger?.LogWarning("Clipboard ingest denied by policy: {Reason}", decision.Reason);
            return;
        }

        var json = snapshot.ToJson();

        // 启动 Core 调用前必须在同一把锁内再次确认代次：上面的判断和这里的调用之间
        // 可能发生关闭/重新开启。调用本身只返回 Task（CoreHostService 内部用 Task.Run），
        // 绝对不能把 await 放进锁里。
        Task<IngestAck> ingestTask;
        lock (_sync)
        {
            if (_isShuttingDown
                || !_isCaptureEnabled
                || session != _captureSession)
            {
                return;
            }

            ingestTask = _coreHostService.IngestLocalCopy(json);
        }

        var ack = await ingestTask.ConfigureAwait(false);

        // 命令被接受：只登记 pending（request_id → fingerprint）。
        // 去重状态由 ITEM_META_ADDED(origin=local) / INGEST_REJECTED 事件推进：
        // 命令应答只说明“已入队”，不代表已经落库（核心文档 4.5.1）。
        // 必须在会话检查之前登记：即使采集已关闭，已接受的命令仍会产生事件，
        // 少登记一条会让后续事件与 pending 错位。
        if (ack.Accepted)
        {
            _policy.OnCommandAccepted(snapshot, ack.RequestId);
        }

        var applied = false;
        lock (_sync)
        {
            // 结果应用与代次检查必须在同一把锁内：旧会话的结果不得影响新会话的日志/状态。
            if (!_isShuttingDown && _isCaptureEnabled && session == _captureSession)
            {
                applied = true;
            }
        }

        if (!applied)
        {
            // 已经开始的 Core 调用允许完成；旧会话不参与新会话的去重推进。
            _logger?.LogInformation(
                "Clipboard ingest finished after capture session changed; result ignored, type: {Type}",
                snapshot.MimeType);
            return;
        }

        if (ack.Accepted)
        {
            _logger?.LogInformation(
                "Clipboard ingest command accepted (request_id={RequestId}); dedup advances on ITEM_META_ADDED, type: {Type}",
                ack.RequestId ?? "(none)",
                snapshot.MimeType);
        }
        else if (ack.IsShuttingDown)
        {
            _logger?.LogWarning(
                "Clipboard ingest rejected: core is shutting down ({Code}), type: {Type}",
                ack.ErrorCode,
                snapshot.MimeType);
        }
        else
        {
            _logger?.LogWarning(
                "Clipboard ingest rejected by core ({Code}: {Message}), dedup state not advanced, type: {Type}",
                ack.ErrorCode,
                ack.Message,
                snapshot.MimeType);
        }
    }

    private void ClearQueuedSnapshots()
    {
        while (_queue.Reader.TryRead(out _))
        {
        }
    }

    private async void OnSettingChanged(object? sender, string key)
    {
        // 只关心我们要的 Key
        if (key != CaptureEnabledKey)
        {
            return;
        }

        long readVersion;
        lock (_sync)
        {
            if (_isShuttingDown)
            {
                return;
            }

            readVersion = ++_settingsReadVersion;
        }

        // 重新读取最新值；若读取期间又发生更新的读取或关闭，ApplyCaptureState 会丢弃旧值。
        var isEnabled = await _settingsService.ReadSettingAsync<bool?>(CaptureEnabledKey) ?? true;
        if (ApplyCaptureState(isEnabled, readVersion))
        {
#if DEBUG
            ShowDebugPopup(isEnabled);
#endif
        }
    }

    // --- 调试辅助方法 ---
    private void ShowDebugPopup(bool isEnabled)
    {
        // 因为 Watcher 可能在后台线程运行，必须调度到 UI 线程
        App.MainWindow?.DispatcherQueue.TryEnqueue(async () =>
        {
            try
            {
                var dialog = new ContentDialog
                {
                    Title = "Watcher 状态已更新",
                    Content = $"收到回调！\n\n新状态: {(isEnabled ? "✅ 监听开启" : "⛔ 监听暂停")}\n\n(此弹窗仅供调试验证)",
                    CloseButtonText = "我知道了",
                    XamlRoot = App.MainWindow?.Content?.XamlRoot
                };
                await dialog.ShowAsync();
            }
            catch
            {
                // 如果已有弹窗打开，可能会抛异常，忽略即可
            }
        });
    }

    private readonly struct QueuedSnapshot
    {
        public QueuedSnapshot(ClipboardSnapshot snapshot, long session)
        {
            Snapshot = snapshot;
            Session = session;
        }

        public ClipboardSnapshot Snapshot
        {
            get;
        }

        public long Session
        {
            get;
        }
    }
}
