using System.Collections.ObjectModel;
using System.Diagnostics;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

using NativeCore = global::ClipBridge.Native.Core;
using TransferState = global::ClipBridge.Native.Core.TransferTaskState;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Transfers page ViewModel: Trusted/ShareTo target list, directed task creation,
/// all six control actions, filters and the inbound approval prompt. Business
/// truth stays in <c>TransferStore</c>/Core; no task state is mirrored locally.
/// </summary>
public sealed partial class TransfersViewModel : CoreAwareViewModel
{
    private readonly TransferStore _transfers;
    private readonly PeerStore _peers;
    private readonly ObservableCollection<TransferTaskItemView> _tasks = new();
    private readonly ObservableCollection<PeerItemView> _targets = new();
    private readonly HashSet<string> _prompted = new(StringComparer.Ordinal);
    private readonly HashSet<string> _busyTasks = new(StringComparer.Ordinal);

    private PeerItemView? _selectedTarget;
    private int _statusFilterIndex;
    private int _directionFilterIndex;
    private bool _isRefreshing;
    private bool _isSending;
    private bool _isBannerOpen;
    private string _bannerTitle = string.Empty;
    private string _bannerMessage = string.Empty;
    private InfoBarSeverity _bannerSeverity = InfoBarSeverity.Informational;
    private int _disposed;

    public TransfersViewModel(CoreLifecycleHost core, TransferStore transfers, PeerStore peers)
        : base(core)
    {
        _transfers = transfers ?? throw new ArgumentNullException(nameof(transfers));
        _peers = peers ?? throw new ArgumentNullException(nameof(peers));
        Core.StateChanged += OnCoreStateChanged;
        _transfers.Changed += OnTransfersChanged;
        _transfers.IncomingApprovalRequested += OnIncomingApprovalRequested;
        _peers.Changed += OnPeersChanged;
        RefreshTargets();
        RefreshTasks();
    }

    /// <summary>Raised on the UI thread when an inbound task needs Accept/Reject.</summary>
    public event EventHandler<TransferTaskItemView>? ApprovalPromptRequested;

    public string Title => "Transfers";

    public ObservableCollection<TransferTaskItemView> Tasks => _tasks;

    public ObservableCollection<PeerItemView> Targets => _targets;

    public bool IsCoreReady => Core.State == CoreState.Ready;

    public bool CanRefresh => IsCoreReady && !_isRefreshing;

    public bool CanSend => IsCoreReady && !_isSending && _selectedTarget is not null;

    public bool IsRefreshing
    {
        get => _isRefreshing;
        private set
        {
            if (!SetProperty(ref _isRefreshing, value)) return;
            OnPropertyChanged(nameof(CanRefresh));
        }
    }

    public PeerItemView? SelectedTarget
    {
        get => _selectedTarget;
        set
        {
            if (!SetProperty(ref _selectedTarget, value)) return;
            OnPropertyChanged(nameof(CanSend));
        }
    }

    public int StatusFilterIndex
    {
        get => _statusFilterIndex;
        set
        {
            if (!SetProperty(ref _statusFilterIndex, value)) return;
            RefreshTasks();
        }
    }

    public int DirectionFilterIndex
    {
        get => _directionFilterIndex;
        set
        {
            if (!SetProperty(ref _directionFilterIndex, value)) return;
            RefreshTasks();
        }
    }

    public bool IsBannerOpen
    {
        get => _isBannerOpen;
        private set => SetProperty(ref _isBannerOpen, value);
    }

    public string BannerTitle
    {
        get => _bannerTitle;
        private set => SetProperty(ref _bannerTitle, value);
    }

    public string BannerMessage
    {
        get => _bannerMessage;
        private set => SetProperty(ref _bannerMessage, value);
    }

    public InfoBarSeverity BannerSeverity
    {
        get => _bannerSeverity;
        private set => SetProperty(ref _bannerSeverity, value);
    }

    public Visibility EmptyVisibility => _tasks.Count == 0 ? Visibility.Visible : Visibility.Collapsed;

    public string TargetHint => _targets.Count == 0
        ? "没有可发送的已信任设备（请先在 Devices 页信任设备并启用 Share）。"
        : "选择目标设备，然后选择文件或直接拖入本地文件。";

    public string TaskCountText
    {
        get
        {
            var total = 0;
            var active = 0;
            var pending = 0;
            foreach (var task in _transfers.GetSnapshot())
            {
                total++;
                if (task.State is TransferState.Queued or TransferState.Running or TransferState.Paused) active++;
                if (IsApproval(task)) pending++;
            }

            return $"进行中 {active} · 待确认 {pending} · 共 {total}";
        }
    }

    public TransferTaskItemView? FirstPendingApproval
    {
        get
        {
            var pending = _transfers.GetPendingIncomingApprovals();
            return pending.Count > 0 ? BuildItem(pending[0]) : null;
        }
    }

    public bool HasPendingApproval => FirstPendingApproval is not null;

    public Visibility PendingApprovalVisibility => HasPendingApproval ? Visibility.Visible : Visibility.Collapsed;

    public string PendingApprovalText
    {
        get
        {
            var item = FirstPendingApproval;
            if (item is null) return string.Empty;
            var bytes = TransferTaskItemView.FormatBytes(item.Task.BytesTotal);
            return $"来自 {item.PeerName} 的 {item.Task.FilesTotal} 个文件（{bytes}）等待确认。";
        }
    }

    public async Task InitializeAsync()
    {
        RefreshTargets();
        RefreshTasks();
        await RefreshAsync();
        PromptPendingApprovals();
    }

    public async Task RefreshAsync()
    {
        if (!IsCoreReady || _isRefreshing) return;
        IsRefreshing = true;
        try
        {
            await _transfers.ReconcileAsync(Core).ConfigureAwait(true);
        }
        catch (Exception error)
        {
            SetBanner("刷新失败", DevicesViewModel.DescribeCoreError(error), InfoBarSeverity.Warning);
        }
        finally
        {
            IsRefreshing = false;
            RefreshTasks();
        }
    }

    public async Task<string?> CreateTaskAsync(IReadOnlyList<string> paths)
    {
        if (!IsCoreReady)
        {
            SetBanner("Core 未就绪", "Core 尚未准备好，无法发送文件。", InfoBarSeverity.Warning);
            return null;
        }

        if (_isSending) return null;
        var target = SelectedTarget;
        if (target is null)
        {
            SetBanner("选择目标设备", "请先选择一个已信任并允许共享的设备。", InfoBarSeverity.Warning);
            return null;
        }

        var files = paths.Where(path => !string.IsNullOrWhiteSpace(path))
            .Distinct(StringComparer.OrdinalIgnoreCase)
            .ToArray();
        if (files.Length == 0)
        {
            SetBanner("没有可发送的文件", "请选择或拖入至少一个本地文件。", InfoBarSeverity.Warning);
            return null;
        }

        _isSending = true;
        OnPropertyChanged(nameof(CanSend));
        try
        {
            var sources = new NativeCore.TransferSource[files.Length];
            for (var index = 0; index < files.Length; index++)
            {
                sources[index] = new NativeCore.TransferSource(files[index], null);
            }

            var taskId = await Core.CreateTransferTaskAsync(
                new NativeCore.CreateTransferTaskRequest(target.EndpointId, sources)).ConfigureAwait(true);
            SetBanner(
                "已提交发送任务",
                $"已向 {target.DisplayTitle} 提交 {files.Length} 个文件；哈希与传输由 Core 调度。",
                InfoBarSeverity.Success);
            try
            {
                await _transfers.ReconcileAsync(Core).ConfigureAwait(true);
            }
            catch (Exception)
            {
                // The task id already exists; the next event or refresh will project it.
            }

            return taskId;
        }
        catch (Exception error)
        {
            SetBanner("发送失败", DevicesViewModel.DescribeCoreError(error), InfoBarSeverity.Error);
            return null;
        }
        finally
        {
            _isSending = false;
            OnPropertyChanged(nameof(CanSend));
        }
    }

    public Task AcceptAsync(TransferTaskItemView item) =>
        ControlAsync(item, NativeCore.TransferControlAction.Accept);

    public Task RejectAsync(TransferTaskItemView item) =>
        ControlAsync(item, NativeCore.TransferControlAction.Reject);

    public Task PauseAsync(TransferTaskItemView item) =>
        ControlAsync(item, NativeCore.TransferControlAction.Pause);

    public Task ResumeAsync(TransferTaskItemView item) =>
        ControlAsync(item, NativeCore.TransferControlAction.Resume);

    public Task CancelAsync(TransferTaskItemView item) =>
        ControlAsync(item, NativeCore.TransferControlAction.Cancel);

    public Task RetryAsync(TransferTaskItemView item) =>
        ControlAsync(item, NativeCore.TransferControlAction.Retry);

    public void OpenDestination(TransferTaskItemView item)
    {
        if (!item.CanOpenDestination || string.IsNullOrWhiteSpace(item.Task.DestinationRoot)) return;
        try
        {
            var directory = Path.GetFullPath(item.Task.DestinationRoot);
            if (!Directory.Exists(directory))
            {
                SetBanner("目标目录不存在", "Core 报告的保存目录当前不可访问。", InfoBarSeverity.Warning);
                return;
            }

            var startInfo = new ProcessStartInfo
            {
                FileName = "explorer.exe",
                Arguments = $"\"{directory}\"",
                UseShellExecute = true,
            };
            Process.Start(startInfo);
        }
        catch (Exception error)
        {
            SetBanner("打开目录失败", $"无法打开目标目录（{error.GetType().Name}）。", InfoBarSeverity.Warning);
        }
    }

    public TransferTaskItemView? TakeFirstPendingApproval()
    {
        var item = FirstPendingApproval;
        if (item is null) return null;
        _prompted.Add(item.TaskId);
        return item;
    }

    public void PromptPendingApprovals()
    {
        foreach (var task in _transfers.GetPendingIncomingApprovals())
        {
            if (!_prompted.Add(task.TaskId)) continue;
            ApprovalPromptRequested?.Invoke(this, BuildItem(task));
        }
    }

    public void DismissBanner() => IsBannerOpen = false;

    protected override void DisposeCore()
    {
        Interlocked.Exchange(ref _disposed, 1);
        Core.StateChanged -= OnCoreStateChanged;
        _transfers.Changed -= OnTransfersChanged;
        _transfers.IncomingApprovalRequested -= OnIncomingApprovalRequested;
        _peers.Changed -= OnPeersChanged;
        base.DisposeCore();
    }
}
