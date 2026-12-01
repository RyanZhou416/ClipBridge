using System;
using System.Threading;
using System.Threading.Tasks;

using ClipBridgeShell_CS.Contracts.Services;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// 日志页可用性开关（设置键 <c>EnableLogsPage</c>，默认开启）。
///
/// 为什么需要缓存值：导航拦截与导航项可见性都是同步路径，而设置读取是异步的。
/// 这里在启动时读一次、并在 <see cref="ILocalSettingsService.SettingChanged"/> 时刷新，
/// 对外只暴露同步的 <see cref="IsEnabled"/> 与变更事件。
///
/// 关闭时的行为（由各消费者实现）：
/// - 导航项隐藏、<see cref="NavigationService.NavigateTo"/> 拒绝进入日志页；
/// - 已常驻的日志页停止后台读取并释放 WebView2（页面实例保留，重新开启后按需重建）。
/// </summary>
public sealed class LogsPageGate
{
    public const string SettingKey = "EnableLogsPage";

    private readonly ILocalSettingsService _settings;
    private volatile bool _isEnabled = true;
    private int _initialized;

    public LogsPageGate(ILocalSettingsService settings)
    {
        _settings = settings ?? throw new ArgumentNullException(nameof(settings));
    }

    /// <summary>缓存的当前值：设置文件缺失/损坏时按开启处理。</summary>
    public bool IsEnabled => _isEnabled;

    /// <summary>值发生变化时触发（参数为新值）。可能在任意线程触发，UI 消费者自行切换线程。</summary>
    public event EventHandler<bool>? Changed;

    public async Task InitializeAsync()
    {
        if (Interlocked.Exchange(ref _initialized, 1) != 0)
        {
            return;
        }

        _settings.SettingChanged += OnSettingChanged;
        try
        {
            Apply(await _settings.ReadSettingAsync<bool?>(SettingKey) ?? true);
        }
        catch
        {
            // 读设置失败按默认开启处理，不能因为设置文件问题让日志页不可用。
            Apply(true);
        }
    }

    /// <summary>写入设置并立即生效（<see cref="Changed"/> 只在新旧值不同时触发）。</summary>
    public async Task SetEnabledAsync(bool enabled)
    {
        await _settings.SaveSettingAsync(SettingKey, enabled);
        Apply(enabled);
    }

    private void OnSettingChanged(object? sender, string key)
    {
        if (!string.Equals(key, SettingKey, StringComparison.Ordinal))
        {
            return;
        }

        _ = RefreshAsync();
    }

    private async Task RefreshAsync()
    {
        try
        {
            Apply(await _settings.ReadSettingAsync<bool?>(SettingKey) ?? true);
        }
        catch
        {
            // 忽略：保持上一个已知值。
        }
    }

    private void Apply(bool enabled)
    {
        if (_isEnabled == enabled)
        {
            return;
        }

        _isEnabled = enabled;
        Changed?.Invoke(this, enabled);
    }
}
