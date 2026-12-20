using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;

using Microsoft.UI.Xaml.Controls;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Settings ViewModel. Core-owned policy is read only from <c>PolicyStore</c> and
/// written only through <c>update_policy</c>; shell preferences go through
/// <c>LocalSettingsService</c>. No policy value is mirrored as local truth.
/// </summary>
public sealed partial class SettingsViewModel : CoreAwareViewModel
{
    private readonly PolicyStore _policyStore;
    private readonly ProfileUnlockOrchestrator _orchestrator;
    private readonly LocalSettingsService _settings;
    private readonly ILocalUnlockStore _unlockStore;
    private readonly ThemeSelectorService _themeSelector;
    private readonly LocalizationService _localization;
    private double _softTextMiB, _softImageMiB, _softFilesMiB;
    private double _hardTextMiB, _hardImageMiB, _hardFilesMiB;
    private double _cacheMaxMiB, _historyMaxAgeDays, _historyMaxItems;
    private string _hotkeyInput = string.Empty;
    private bool _mdnsEnabled;
    private int _relayModeIndex;
    private string _relayUrlsText = string.Empty;
    private bool _isApplyingPolicy;
    private bool _isBannerOpen;
    private string _bannerTitle = string.Empty;
    private string _bannerMessage = string.Empty;
    private InfoBarSeverity _bannerSeverity = InfoBarSeverity.Informational;
    private int _disposed;
    public SettingsViewModel(
        CoreLifecycleHost core,
        PolicyStore policyStore,
        ProfileUnlockOrchestrator orchestrator,
        LocalSettingsService settings,
        ILocalUnlockStore unlockStore,
        StartupService startup,
        ClipboardAdapter clipboard,
        LogStoreBridge logStore,
        AppPaths paths,
        QuickPasteCoordinator quickPaste,
        ThemeSelectorService themeSelector,
        LocalizationService localization)
        : base(core)
    {
        _policyStore = policyStore ?? throw new ArgumentNullException(nameof(policyStore));
        _orchestrator = orchestrator ?? throw new ArgumentNullException(nameof(orchestrator));
        _settings = settings ?? throw new ArgumentNullException(nameof(settings));
        _unlockStore = unlockStore ?? throw new ArgumentNullException(nameof(unlockStore));
        _startup = startup ?? throw new ArgumentNullException(nameof(startup));
        _clipboard = clipboard ?? throw new ArgumentNullException(nameof(clipboard));
        _logStore = logStore ?? throw new ArgumentNullException(nameof(logStore));
        _paths = paths ?? throw new ArgumentNullException(nameof(paths));
        _quickPaste = quickPaste ?? throw new ArgumentNullException(nameof(quickPaste));
        _themeSelector = themeSelector ?? throw new ArgumentNullException(nameof(themeSelector));
        _localization = localization ?? throw new ArgumentNullException(nameof(localization));
        Core.StateChanged += OnCoreStateChanged;
        _policyStore.Changed += OnPolicyChanged;
        _settings.Changed += OnSettingsChanged;
        _localization.LanguageChanged += OnLanguageChanged;
        RefreshLocalizedText();
        RefreshPolicyProperties();
        RefreshPreferenceProperties();
        RefreshDiagnostics();
    }
    public string Title => "Settings";
    public bool IsCoreReady => Core.State == CoreState.Ready;
    public bool CanEditPolicy => IsCoreReady && !_isApplyingPolicy;
    public bool CaptureEnabled
    {
        get => _policyStore.Current?.Capture.Enabled ?? false;
        set
        {
            if (value == CaptureEnabled) return;
            _ = ApplyCaptureAsync(value);
        }
    }
    public bool SyncEnabled
    {
        get => _policyStore.Current?.Sync.Enabled ?? false;
        set
        {
            if (value == SyncEnabled) return;
            _ = ApplySyncAsync(value);
        }
    }
    public bool AutoAcceptFromTrusted
    {
        get => _policyStore.Current?.Transfer.AcceptPolicy == NativeCore.TransferAcceptPolicy.AutoAcceptTrusted;
        set
        {
            if (value == AutoAcceptFromTrusted) return;
            _ = ApplyTransferAcceptAsync(value);
        }
    }
    public double SoftTextMiB
    {
        get => _softTextMiB; set => SetProperty(ref _softTextMiB, value);
    }
    public double SoftImageMiB
    {
        get => _softImageMiB; set => SetProperty(ref _softImageMiB, value);
    }
    public double SoftFilesMiB
    {
        get => _softFilesMiB; set => SetProperty(ref _softFilesMiB, value);
    }
    public double HardTextMiB
    {
        get => _hardTextMiB; set => SetProperty(ref _hardTextMiB, value);
    }
    public double HardImageMiB
    {
        get => _hardImageMiB; set => SetProperty(ref _hardImageMiB, value);
    }
    public double HardFilesMiB
    {
        get => _hardFilesMiB; set => SetProperty(ref _hardFilesMiB, value);
    }
    public double CacheMaxMiB
    {
        get => _cacheMaxMiB; set => SetProperty(ref _cacheMaxMiB, value);
    }
    public double HistoryMaxAgeDays
    {
        get => _historyMaxAgeDays; set => SetProperty(ref _historyMaxAgeDays, value);
    }
    public double HistoryMaxItems
    {
        get => _historyMaxItems; set => SetProperty(ref _historyMaxItems, value);
    }
    public string HotkeyInput
    {
        get => _hotkeyInput; set => SetProperty(ref _hotkeyInput, value);
    }
    public string DownloadDirText => _policyStore.Current?.Transfer.DownloadDir ?? "(Core 未就绪)";
    public bool MdnsEnabled
    {
        get => _mdnsEnabled; set => SetProperty(ref _mdnsEnabled, value);
    }
    public int RelayModeIndex
    {
        get => _relayModeIndex; set => SetProperty(ref _relayModeIndex, value);
    }
    public string RelayUrlsText
    {
        get => _relayUrlsText; set => SetProperty(ref _relayUrlsText, value);
    }
    public bool QuickPasteAutoPaste
    {
        get => _settings.Current.QuickPasteAutoPaste;
        set
        {
            if (value == QuickPasteAutoPaste) return;
            _ = SaveAutoPasteAsync(value);
        }
    }
    public bool IsBannerOpen
    {
        get => _isBannerOpen; private set => SetProperty(ref _isBannerOpen, value);
    }
    public string BannerTitle
    {
        get => _bannerTitle; private set => SetProperty(ref _bannerTitle, value);
    }
    public string BannerMessage
    {
        get => _bannerMessage; private set => SetProperty(ref _bannerMessage, value);
    }
    public InfoBarSeverity BannerSeverity
    {
        get => _bannerSeverity; private set => SetProperty(ref _bannerSeverity, value);
    }
    public Task LockAsync() => _orchestrator.LockAsync(clearSavedCredential: true);
    public async Task ApplyLimitsAsync()
    {
        var policy = _policyStore.Current;
        if (!CanEditPolicy || policy is null) return;
        var limits = new NativeCore.LimitsPolicy(
            ToBytes(_softTextMiB), ToBytes(_softImageMiB), ToBytes(_softFilesMiB),
            ToBytes(_hardTextMiB), ToBytes(_hardImageMiB), ToBytes(_hardFilesMiB));
        await ApplyPatchAsync(
            new NativeCore.PolicyPatch(null, limits, null, null, null, null, null, null, null, null, null),
            "剪贴板大小限额已更新。");
    }
    public async Task ApplyLimitsAndRetentionAsync()
    {
        var policy = _policyStore.Current;
        if (!CanEditPolicy || policy is null) return;
        var limits = new NativeCore.LimitsPolicy(
            ToBytes(_softTextMiB), ToBytes(_softImageMiB), ToBytes(_softFilesMiB),
            ToBytes(_hardTextMiB), ToBytes(_hardImageMiB), ToBytes(_hardFilesMiB));
        var history = policy.History with
        {
            MaxItems = ToCount(_historyMaxItems),
            MaxAgeDays = ToCount(_historyMaxAgeDays),
        };
        var cache = policy.Cache with { MaxBytes = ToBytes(_cacheMaxMiB) };
        await ApplyPatchAsync(
            new NativeCore.PolicyPatch(null, limits, history, cache, null, null, null, null, null, null, null),
            "剪贴板大小限额、历史保留与缓存上限已更新。");
    }
    public async Task ApplyStorageAsync()
    {
        var policy = _policyStore.Current;
        if (!CanEditPolicy || policy is null) return;
        var cache = policy.Cache with { MaxBytes = ToBytes(_cacheMaxMiB) };
        var history = policy.History with
        {
            MaxItems = ToCount(_historyMaxItems),
            MaxAgeDays = ToCount(_historyMaxAgeDays),
        };
        await ApplyPatchAsync(
            new NativeCore.PolicyPatch(null, null, history, cache, null, null, null, null, null, null, null),
            "存储缓存与历史保留策略已更新。");
    }
    public async Task SetDownloadDirAsync(string path)
    {
        var policy = _policyStore.Current;
        if (!CanEditPolicy || policy is null || string.IsNullOrWhiteSpace(path)) return;
        var transfer = policy.Transfer with { DownloadDir = path };
        await ApplyPatchAsync(
            new NativeCore.PolicyPatch(null, null, null, null, null, transfer, null, null, null, null, null),
            "传输下载目录已更新。");
    }
    public async Task ApplyNetworkAsync()
    {
        var policy = _policyStore.Current;
        if (!CanEditPolicy || policy is null) return;
        var urls = _relayUrlsText
            .Split('\r', '\n')
            .Select(line => line.Trim())
            .Where(line => line.Length > 0)
            .ToArray();
        NativeCore.RelayConfig relay = _relayModeIndex switch
        {
            0 => new NativeCore.RelayConfig.Disabled(),
            1 => new NativeCore.RelayConfig.Custom(urls),
            _ => new NativeCore.RelayConfig.Default(),
        };
        var network = new NativeCore.NetworkPolicy(_mdnsEnabled, relay);
        await ApplyPatchAsync(
            new NativeCore.PolicyPatch(null, null, null, null, null, null, null, null, null, network, null),
            "网络策略已通过 Core 热生效。");
    }
    public void DismissBanner() => IsBannerOpen = false;
    protected override void DisposeCore()
    {
        Interlocked.Exchange(ref _disposed, 1);
        Core.StateChanged -= OnCoreStateChanged;
        _policyStore.Changed -= OnPolicyChanged;
        _settings.Changed -= OnSettingsChanged;
        _localization.LanguageChanged -= OnLanguageChanged;
        base.DisposeCore();
    }
    private async Task ApplyCaptureAsync(bool enabled)
    {
        var policy = _policyStore.Current;
        if (!CanEditPolicy || policy is null)
        {
            OnPropertyChanged(nameof(CaptureEnabled));
            return;
        }
        var capture = new NativeCore.CapturePolicy(enabled, policy.Capture.MaxFilesPerList);
        await ApplyPatchAsync(
            new NativeCore.PolicyPatch(capture, null, null, null, null, null, null, null, null, null, null),
            enabled ? "剪贴板采集已开启（Core 生效）。" : "剪贴板采集已关闭（Core 生效）。");
        OnPropertyChanged(nameof(CaptureEnabled));
    }
    private async Task ApplySyncAsync(bool enabled)
    {
        var policy = _policyStore.Current;
        if (!CanEditPolicy || policy is null)
        {
            OnPropertyChanged(nameof(SyncEnabled));
            return;
        }
        await ApplyPatchAsync(
            new NativeCore.PolicyPatch(null, null, null, null, null, null, null, new NativeCore.SyncPolicy(enabled), null, null, null),
            enabled ? "跨设备同步共享已开启（Core 生效）。" : "跨设备同步共享已关闭（Core 生效）。");
        OnPropertyChanged(nameof(SyncEnabled));
    }
    private async Task ApplyTransferAcceptAsync(bool autoAccept)
    {
        var policy = _policyStore.Current;
        if (!CanEditPolicy || policy is null)
        {
            OnPropertyChanged(nameof(AutoAcceptFromTrusted));
            return;
        }
        var transfer = policy.Transfer with
        {
            AcceptPolicy = autoAccept
                ? NativeCore.TransferAcceptPolicy.AutoAcceptTrusted
                : NativeCore.TransferAcceptPolicy.ManualApprove,
        };
        await ApplyPatchAsync(
            new NativeCore.PolicyPatch(null, null, null, null, null, transfer, null, null, null, null, null),
            autoAccept ? "已信任设备的传入任务将自动接受。" : "传入任务需要手动确认。");
        OnPropertyChanged(nameof(AutoAcceptFromTrusted));
    }
    private async Task SaveAutoPasteAsync(bool enabled)
    {
        try
        {
            await _settings.SaveAsync(_settings.Current with { QuickPasteAutoPaste = enabled });
        }
        catch (Exception error)
        {
            SetBanner("保存失败", $"无法保存 QuickPaste 偏好（{error.GetType().Name}）。", InfoBarSeverity.Warning);
        }
        RefreshPreferenceProperties();
    }
    private async Task<bool> ApplyPatchAsync(NativeCore.PolicyPatch patch, string successMessage)
    {
        if (!IsCoreReady)
        {
            SetBanner("Core 未就绪", "Core 尚未准备好，无法更新策略。", InfoBarSeverity.Warning);
            return false;
        }
        if (_isApplyingPolicy) return false;
        _isApplyingPolicy = true;
        OnPropertyChanged(nameof(CanEditPolicy));
        try
        {
            var updated = await Core.UpdatePolicyAsync(patch).ConfigureAwait(true);
            _policyStore.Apply(updated);
            SetBanner("策略已更新", successMessage, InfoBarSeverity.Informational);
            return true;
        }
        catch (Exception error)
        {
            SetBanner("策略更新失败", DevicesViewModel.DescribeCoreError(error), InfoBarSeverity.Error);
            return false;
        }
        finally
        {
            _isApplyingPolicy = false;
            OnPropertyChanged(nameof(CanEditPolicy));
            RefreshPolicyProperties();
        }
    }
    private void OnCoreStateChanged(CoreState state) => RunOnUi(() =>
    {
        OnPropertyChanged(nameof(IsCoreReady));
        OnPropertyChanged(nameof(CanEditPolicy));
        OnPropertyChanged(nameof(CanRunMaintenance));
        RefreshPolicyProperties();
        RefreshDiagnostics();
    });
    private void OnPolicyChanged(object? sender, EventArgs e) => RunOnUi(RefreshPolicyProperties);
    private void OnSettingsChanged(object? sender, HostPreferences preferences) =>
        RunOnUi(RefreshPreferenceProperties);
    private void RefreshPolicyProperties()
    {
        var policy = _policyStore.Current;
        if (policy is not null)
        {
            _softTextMiB = ToMiB(policy.Limits.SoftTextBytes);
            _softImageMiB = ToMiB(policy.Limits.SoftImageBytes);
            _softFilesMiB = ToMiB(policy.Limits.SoftFileTotalBytes);
            _hardTextMiB = ToMiB(policy.Limits.HardTextBytes);
            _hardImageMiB = ToMiB(policy.Limits.HardImageBytes);
            _hardFilesMiB = ToMiB(policy.Limits.HardFileTotalBytes);
            _cacheMaxMiB = ToMiB(policy.Cache.MaxBytes);
            _historyMaxAgeDays = policy.History.MaxAgeDays;
            _historyMaxItems = policy.History.MaxItems;
        }
        OnPropertyChanged(nameof(CaptureEnabled));
        OnPropertyChanged(nameof(SyncEnabled));
        OnPropertyChanged(nameof(AutoAcceptFromTrusted));
        OnPropertyChanged(nameof(SoftTextMiB));
        OnPropertyChanged(nameof(SoftImageMiB));
        OnPropertyChanged(nameof(SoftFilesMiB));
        OnPropertyChanged(nameof(HardTextMiB));
        OnPropertyChanged(nameof(HardImageMiB));
        OnPropertyChanged(nameof(HardFilesMiB));
        OnPropertyChanged(nameof(CacheMaxMiB));
        OnPropertyChanged(nameof(HistoryMaxAgeDays));
        OnPropertyChanged(nameof(HistoryMaxItems));
        OnPropertyChanged(nameof(CanEditPolicy));
        RefreshNetworkPolicyProperties(policy);
    }
    private void RefreshPreferenceProperties()
    {
        _hotkeyInput = _settings.Current.HotkeyToggleQuickPaste;
        OnPropertyChanged(nameof(HotkeyInput));
        OnPropertyChanged(nameof(EnableLocalMcp));
        OnPropertyChanged(nameof(LocalMcpAllowWrite));
        RefreshSystemProperties();
    }
    private void RefreshNetworkPolicyProperties(NativeCore.ProfilePolicy? policy)
    {
        if (policy is not null)
        {
            _mdnsEnabled = policy.Network.MdnsEnabled;
            _relayModeIndex = policy.Network.Relay switch
            {
                NativeCore.RelayConfig.Disabled => 0,
                NativeCore.RelayConfig.Custom => 1,
                _ => 2,
            };
            _relayUrlsText = policy.Network.Relay is NativeCore.RelayConfig.Custom custom
                ? string.Join(Environment.NewLine, custom.Urls)
                : string.Empty;
        }
        OnPropertyChanged(nameof(DownloadDirText));
        OnPropertyChanged(nameof(MdnsEnabled));
        OnPropertyChanged(nameof(RelayModeIndex));
        OnPropertyChanged(nameof(RelayUrlsText));
    }
    private static double ToMiB(ulong bytes) => bytes / (1024.0 * 1024.0);
    private static ulong ToBytes(double mib)
    {
        if (double.IsNaN(mib) || double.IsInfinity(mib) || mib <= 0) return 0;
        return (ulong)Math.Round(mib * 1024.0 * 1024.0);
    }
    private static uint ToCount(double value)
    {
        if (double.IsNaN(value) || double.IsInfinity(value) || value <= 0) return 0;
        return (uint)Math.Min(Math.Round(value), uint.MaxValue);
    }
    private void SetBanner(string title, string message, InfoBarSeverity severity)
    {
        BannerTitle = title;
        BannerMessage = message;
        BannerSeverity = severity;
        IsBannerOpen = true;
    }
}
