using System;
using System.Collections.ObjectModel;
using System.Linq;
using System.Threading.Tasks;
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Contracts.ViewModels;
using ClipBridgeShell_CS.Core.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Services;
using CommunityToolkit.Mvvm.ComponentModel;
using CommunityToolkit.Mvvm.Input;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;

namespace ClipBridgeShell_CS.ViewModels;

public partial class DevicesViewModel : ObservableRecipient, INavigationAware
{
    private readonly ICoreHostService _coreHost;
    // 本地别名按 device_id 缓存：设备页每 10 s 刷新一次，别名极少变化，避免每轮 N 次设置读取。
    private readonly Dictionary<string, string?> _aliasCache = new();
    private readonly object _aliasCacheGate = new();
    private readonly ILocalSettingsService _localSettings;
    private readonly EventPumpService _eventPump;
    private DispatcherTimer? _refreshTimer;
    private readonly DispatcherTimer? _eventDebounceTimer;
    private bool _isEventPumpSubscribed;
    private bool _isActive;
    private PeerMetaPayload? _selectedDevice;

    // 每次导航/刷新递增：旧页面/旧快照的异步结果不得覆盖新 UI。
    // UI 结果围栏与写入顺序是两件事：写入顺序由 CoreHostService 的 Core 级串行任务尾保证，
    // 这里只负责“这个结果还属于当前这代页面吗”。
    private long _uiGeneration;
    private long _refreshGeneration;

    public ObservableCollection<PeerMetaPayload> Devices { get; } = new();

    [ObservableProperty]
    public partial int OutboundAllowedCount
    {
        get; set;
    }

    [ObservableProperty]
    public partial int InboundAllowedCount
    {
        get; set;
    }

    public PeerMetaPayload? SelectedDevice
    {
        get => _selectedDevice;
        set => SetProperty(ref _selectedDevice, value);
    }

    public DevicesViewModel(ICoreHostService coreHost, ILocalSettingsService localSettings, EventPumpService eventPump)
    {
        _coreHost = coreHost;
        _localSettings = localSettings;
        _eventPump = eventPump;

        // 监听设备相关事件（幂等订阅，避免导航来回时重复订阅）
        SubscribeEventPump();

        // 事件去抖：PEER_ONLINE / PEER_OFFLINE / PEER_CHANGED 可能短时间连续到达，
        // 合并为一次刷新（设备页只按类型过滤，见 OnEventReceived）。
        _eventDebounceTimer = new DispatcherTimer
        {
            Interval = TimeSpan.FromMilliseconds(300)
        };
        _eventDebounceTimer.Tick += OnEventDebounceTick;
    }

    public async void OnNavigatedTo(object parameter)
    {
        // 进入新一页：旧页面仍在途的刷新/策略回调会因 generation 不匹配而被丢弃。
        var generation = Interlocked.Increment(ref _uiGeneration);
        _isActive = true;
        SubscribeEventPump();

        // 对称订阅：任何异常路径下重复进入也不会叠加 Handler。
        _eventDebounceTimer.Tick -= OnEventDebounceTick;
        _eventDebounceTimer.Tick += OnEventDebounceTick;

        await RefreshDevicesAsync();

        // 首次刷新期间用户可能已经离开页面：不要在已离开的页面上重建定时器。
        if (generation != Volatile.Read(ref _uiGeneration))
        {
            return;
        }

        // 启动定时刷新（每10秒）。替换前先摘掉旧 Handler，避免重复进入时叠加订阅。
        if (_refreshTimer is { } previousTimer)
        {
            previousTimer.Stop();
            previousTimer.Tick -= OnRefreshTimerTick;
        }

        _refreshTimer = new DispatcherTimer
        {
            Interval = TimeSpan.FromSeconds(10)
        };
        _refreshTimer.Tick += OnRefreshTimerTick;
        _refreshTimer.Start();
    }

    public void OnNavigatedFrom()
    {
        // 注意：不要取消已经提交的策略写入。FFI 是同步调用，取消只会误导 UI；
        // 写入由 CoreHostService 的串行任务尾继续完成，页面只负责让旧结果不再回写。
        _isActive = false;
        Interlocked.Increment(ref _uiGeneration);

        // Timer 与 Handler 必须成对解除：页面/VM 可能被复用，只 Stop 会留下旧订阅。
        if (_refreshTimer is { } refreshTimer)
        {
            refreshTimer.Stop();
            refreshTimer.Tick -= OnRefreshTimerTick;
            _refreshTimer = null;
        }

        _eventDebounceTimer.Stop();
        _eventDebounceTimer.Tick -= OnEventDebounceTick;

        UnsubscribeEventPump();
    }

    private void OnRefreshTimerTick(object? sender, object e)
    {
        _ = RefreshDevicesAsync();
    }

    private void SubscribeEventPump()
    {
        if (_isEventPumpSubscribed) return;

        _eventPump.EventReceived += OnEventReceived;
        _isEventPumpSubscribed = true;
    }

    private void UnsubscribeEventPump()
    {
        if (!_isEventPumpSubscribed) return;

        _eventPump.EventReceived -= OnEventReceived;
        _isEventPumpSubscribed = false;
    }

    private void RequestDebouncedRefresh()
    {
        if (!_isEventPumpSubscribed) return;

        var timer = _eventDebounceTimer;
        if (timer == null) return;

        // Stop + Start 重新计时，实现 300ms 去抖
        timer.Stop();
        timer.Start();
    }

    /// <summary>
    /// 快照过期时复用现有的事件去抖刷新，而不是在刷新内部递归重试。
    /// 由 UI 线程或 DispatcherQueue 调用；页面已离开时 RequestDebouncedRefresh 会自行忽略。
    /// </summary>
    private void RequestSnapshotRefresh()
    {
        var dispatcher = App.MainWindow?.DispatcherQueue;
        if (dispatcher == null || dispatcher.HasThreadAccess)
        {
            RequestDebouncedRefresh();
        }
        else
        {
            dispatcher.TryEnqueue(RequestDebouncedRefresh);
        }
    }

    private void OnEventDebounceTick(object? sender, object e)
    {
        _eventDebounceTimer?.Stop();
        _ = RefreshDevicesAsync();
    }

    private void OnEventReceived(CoreEvent coreEvent)
    {
        // 强类型事件（核心文档 4.5.6）：只有 PEER_* 需要刷新设备列表，其余事件忽略。
        switch (coreEvent.Type)
        {
            case CoreEventType.PeerChanged:
            case CoreEventType.PeerOnline:
            case CoreEventType.PeerOffline:
            case CoreEventType.PeerRequiresAttention:
                break;
            default:
                return;
        }

        // 事件来自 EventPump 后台线程：DispatcherTimer 必须在 UI 线程操作。
        // 没有窗口（单测/退出中）时不要再从后台线程碰 DispatcherTimer。
        var dispatcher = App.MainWindow?.DispatcherQueue;
        if (dispatcher == null)
        {
            return;
        }

        if (dispatcher.HasThreadAccess)
        {
            RequestDebouncedRefresh();
        }
        else
        {
            dispatcher.TryEnqueue(RequestDebouncedRefresh);
        }
    }

    private async Task RefreshDevicesAsync()
    {
        // 页面离开后不再发起/应用刷新；已经 await 在途的旧快照会在下面按 generation 丢弃。
        if (!_isActive)
        {
            return;
        }

        // 只允许最后一次发起的刷新落地：定时器/事件去抖/失败回读可能重叠。
        var refreshGeneration = Interlocked.Increment(ref _refreshGeneration);
        var uiGeneration = Volatile.Read(ref _uiGeneration);
        // 读快照之前捕获策略版本：若期间有入队/结算，旧快照不能覆盖新状态。
        var mutationVersion = _coreHost.PeerPolicyMutationVersion;

        try
        {
            // ListPeersAsync 内部已把 FFI + JSON 解析放到线程池；这里不要再用 Task.Run 包一层。
            var peers = await _coreHost.ListPeersAsync();

            // 本地别名：命中缓存直接赋值；只对未知设备读设置（首次/新增对端）。
            var missing = new List<PeerMetaPayload>();
            lock (_aliasCacheGate)
            {
                foreach (var peer in peers)
                {
                    if (_aliasCache.TryGetValue(peer.DeviceId, out var cachedAlias))
                    {
                        peer.LocalAlias = cachedAlias;
                    }
                    else
                    {
                        missing.Add(peer);
                    }
                }
            }

            if (missing.Count > 0)
            {
                var aliasTasks = missing.Select(async peer =>
                {
                    var alias = await _localSettings.ReadSettingAsync<string>($"DeviceAlias_{peer.DeviceId}");
                    lock (_aliasCacheGate)
                    {
                        _aliasCache[peer.DeviceId] = alias;
                    }

                    peer.LocalAlias = alias;
                }).ToArray();

                await Task.WhenAll(aliasTasks);
            }

            if (refreshGeneration != Volatile.Read(ref _refreshGeneration)
                || uiGeneration != Volatile.Read(ref _uiGeneration))
            {
                return;
            }

            // 别名加载期间策略可能已提交/结算；这份快照已经过期，不应用它，
            // 交给现有 300ms 去抖刷新重新读（不再递归重试）。
            if (mutationVersion != _coreHost.PeerPolicyMutationVersion)
            {
                RequestSnapshotRefresh();
                return;
            }

            var dispatcher = App.MainWindow?.DispatcherQueue;
            if (dispatcher == null || dispatcher.HasThreadAccess)
            {
                ApplyPeerSnapshot(peers, refreshGeneration, uiGeneration, mutationVersion);
            }
            else
            {
                dispatcher.TryEnqueue(() => ApplyPeerSnapshot(peers, refreshGeneration, uiGeneration, mutationVersion));
            }
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"RefreshDevicesAsync failed: {ex}");
        }
    }

    /// <summary>
    /// 把一次核心快照应用到 UI。核心返回的是“已确认状态”，可能落后于用户刚点的开关；
    /// 先用 CoreHostService 中尚未结算的意图覆盖，避免刷新把新状态刷回旧值。
    /// </summary>
    private void ApplyPeerSnapshot(
        List<PeerMetaPayload> peers,
        long refreshGeneration,
        long uiGeneration,
        long mutationVersion)
    {
        if (refreshGeneration != Volatile.Read(ref _refreshGeneration)
            || uiGeneration != Volatile.Read(ref _uiGeneration))
        {
            return;
        }

        foreach (var peer in peers)
        {
            if (!_coreHost.TryGetPendingPeerPolicy(peer.DeviceId, out var shareTo, out var acceptFrom))
            {
                continue;
            }

            if (shareTo.HasValue)
            {
                peer.ShareToPeer = shareTo.Value;
            }

            if (acceptFrom.HasValue)
            {
                peer.AcceptFromPeer = acceptFrom.Value;
            }
        }

        // overlay 读取之后、真正改动集合之前的最后一次校验：
        // 若策略已结算并移除 overlay，这份旧快照会把用户刚提交的状态刷回去。
        if (mutationVersion != _coreHost.PeerPolicyMutationVersion)
        {
            RequestSnapshotRefresh();
            return;
        }

        Devices.Clear();

        foreach (var peer in peers)
        {
            Devices.Add(peer);
        }

        UpdateAllowedCounts();
    }

    private void UpdateAllowedCounts()
    {
        var outboundCount = 0;
        var inboundCount = 0;
        foreach (var peer in Devices)
        {
            if (peer.ShareToPeer) outboundCount++;
            if (peer.AcceptFromPeer) inboundCount++;
        }

        OutboundAllowedCount = outboundCount;
        InboundAllowedCount = inboundCount;
    }

    [RelayCommand]
    private void SetShareToDevice((PeerMetaPayload device, bool newValue)? param)
    {
        if (param == null) return;
        var (device, newValue) = param.Value;

        // 立即反馈：TwoWay 绑定通常已经改过模型，这里再显式写一次，
        // 保证菜单项/程序化调用与 Switch 走同一条路径，不等核心往返。
        var current = FindDevice(device.DeviceId) ?? device;
        current.ShareToPeer = newValue;
        UpdateAllowedCounts();

        // 不 await：命令立即返回。写入顺序由 CoreHostService 的 Core 级串行任务尾保证；
        // 最新的未结算意图也由 CoreHostService 统一保存，刷新时覆盖旧快照。
        _ = ApplyShareToAsync(device.DeviceId, newValue, Volatile.Read(ref _uiGeneration));
    }

    [RelayCommand]
    private void SetAcceptFromDevice((PeerMetaPayload device, bool newValue)? param)
    {
        if (param == null) return;
        var (device, newValue) = param.Value;

        var current = FindDevice(device.DeviceId) ?? device;
        current.AcceptFromPeer = newValue;
        UpdateAllowedCounts();

        _ = ApplyAcceptFromAsync(device.DeviceId, newValue, Volatile.Read(ref _uiGeneration));
    }

    private async Task ApplyShareToAsync(string peerId, bool newValue, long generation)
    {
        try
        {
            await _coreHost.SetPeerPolicyAsync(peerId, newValue, null);
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"SetShareToDevice failed: {ex}");
            await RevertAfterPolicyFailureAsync(generation);
        }
    }

    private async Task ApplyAcceptFromAsync(string peerId, bool newValue, long generation)
    {
        try
        {
            await _coreHost.SetPeerPolicyAsync(peerId, null, newValue);
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"SetAcceptFromDevice failed: {ex}");
            await RevertAfterPolicyFailureAsync(generation);
        }
    }

    /// <summary>
    /// 写入失败后回读核心的已确认状态。即使这次失败时已经有更新的用户意图，刷新也是安全的：
    /// 更新的意图保存在 CoreHostService 的 pending registry 里，ApplyPeerSnapshot 会用它覆盖快照，
    /// 因此不会把用户刚切的新状态刷回旧值。
    /// </summary>
    private async Task RevertAfterPolicyFailureAsync(long generation)
    {
        if (generation != Volatile.Read(ref _uiGeneration))
        {
            // 页面已离开：写入已经交给 Core 级队列继续完成，不在旧页面回写。
            return;
        }

        if (_coreHost.State != CoreState.Ready)
        {
            // 核心不可用时 ListPeers 只会返回空列表；不要用它把设备页清空。
            return;
        }

        await RefreshDevicesAsync();
    }

    private PeerMetaPayload? FindDevice(string deviceId)
    {
        return Devices.FirstOrDefault(d => string.Equals(d.DeviceId, deviceId, StringComparison.Ordinal));
    }

    [RelayCommand]
    private void CopyDeviceInfo(PeerMetaPayload? device)
    {
        if (device == null) return;

        var info = $"Device ID: {device.DeviceId}\n" +
                   $"Name: {device.Name}\n" +
                   $"State: {device.ConnectionState}\n" +
                   $"Last Seen: {DateTimeOffset.FromUnixTimeMilliseconds(device.LastSeen):yyyy-MM-dd HH:mm:ss}\n" +
                   $"Share To: {device.ShareToPeer}\n" +
                   $"Accept From: {device.AcceptFromPeer}";

        var package = new DataPackage();
        package.SetText(info);
        Clipboard.SetContent(package);
    }

    [RelayCommand]
    private async Task SetDeviceAlias(PeerMetaPayload? device)
    {
        if (device == null) return;

        // 显示 ContentDialog 让用户输入别名
        var dialog = new Microsoft.UI.Xaml.Controls.ContentDialog
        {
            Title = "Set Device Alias",
            PrimaryButtonText = "Save",
            SecondaryButtonText = "Cancel",
            DefaultButton = Microsoft.UI.Xaml.Controls.ContentDialogButton.Primary,
            XamlRoot = App.MainWindow?.Content.XamlRoot
        };

        var textBox = new Microsoft.UI.Xaml.Controls.TextBox
        {
            PlaceholderText = "Enter alias (leave empty to remove)",
            Text = device.LocalAlias ?? string.Empty,
            Margin = new Microsoft.UI.Xaml.Thickness(0, 12, 0, 0)
        };

        dialog.Content = textBox;

        var result = await dialog.ShowAsync();
        if (result == Microsoft.UI.Xaml.Controls.ContentDialogResult.Primary)
        {
            var aliasKey = $"DeviceAlias_{device.DeviceId}";
            var newAlias = textBox.Text?.Trim();

            if (string.IsNullOrEmpty(newAlias))
            {
                // 删除别名
                await _localSettings.SaveSettingAsync<string>(aliasKey, null!);
                lock (_aliasCacheGate)
                {
                    _aliasCache[device.DeviceId] = null;
                }

                device.LocalAlias = null;
            }
            else
            {
                // 保存别名
                await _localSettings.SaveSettingAsync<string>(aliasKey, newAlias);
                lock (_aliasCacheGate)
                {
                    _aliasCache[device.DeviceId] = newAlias;
                }

                device.LocalAlias = newAlias;
            }
        }
    }

    [RelayCommand]
    private async Task RefreshDevices()
    {
        await RefreshDevicesAsync();
    }

    [RelayCommand]
    private async Task ClearPeerFingerprint(PeerMetaPayload? device)
    {
        if (device == null) return;

        try
        {
            // 显示确认对话框
            var dialog = new Microsoft.UI.Xaml.Controls.ContentDialog
            {
                Title = "清除设备指纹",
                Content = $"确定要清除设备 \"{GetDeviceDisplayName(device)}\" 的指纹吗？\n\n这将允许该设备重新配对，但需要重新建立信任关系。",
                PrimaryButtonText = "确定",
                SecondaryButtonText = "取消",
                XamlRoot = App.MainWindow?.Content.XamlRoot
            };

            var result = await dialog.ShowAsync();
            if (result != Microsoft.UI.Xaml.Controls.ContentDialogResult.Primary)
            {
                return;
            }

            // 调用清除指纹（异步桥接：FFI 不回到 UI 线程）
            await _coreHost.ClearPeerFingerprintAsync(device.DeviceId);

            // 刷新设备列表
            await RefreshDevicesAsync();
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"ClearPeerFingerprint failed: {ex}");
            // TODO: 显示错误提示
        }
    }

    /// <summary>
    /// 获取设备显示名称（优先使用本地别名）
    /// </summary>
    public string GetDeviceDisplayName(PeerMetaPayload device)
    {
        return !string.IsNullOrEmpty(device.LocalAlias) ? device.LocalAlias : device.Name;
    }
}
