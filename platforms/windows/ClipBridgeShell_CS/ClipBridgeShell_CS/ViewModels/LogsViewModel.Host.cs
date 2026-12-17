using System.Globalization;

using ClipBridgeShell_CS.Services;

using Microsoft.UI.Xaml;

namespace ClipBridgeShell_CS.ViewModels;

// WebView2 host event handling, locale/theme selection and the read-only fallback
// state. All handlers marshal to the UI dispatcher before touching the projection.
public sealed partial class LogsViewModel
{
    private string Locale()
    {
        var language = _settings.Current.Language;
        if (language.StartsWith("zh", StringComparison.OrdinalIgnoreCase)) return "zh-CN";
        if (language.StartsWith("en", StringComparison.OrdinalIgnoreCase)) return "en-US";
        return CultureInfo.CurrentUICulture.Name.StartsWith("zh", StringComparison.OrdinalIgnoreCase)
            ? "zh-CN"
            : "en-US";
    }

    private string Theme()
    {
        var theme = _settings.Current.Theme;
        if (string.Equals(theme, "Dark", StringComparison.OrdinalIgnoreCase)) return "dark";
        if (string.Equals(theme, "Light", StringComparison.OrdinalIgnoreCase)) return "light";
        return App.MainWindow?.Content is FrameworkElement element && element.ActualTheme == ElementTheme.Dark
            ? "dark"
            : "light";
    }

    private void OnHostPageReady(object? sender, EventArgs e) => RunOnUi(() =>
    {
        _frameKind = FrameKind.None;
        _frameAppend = [];
        _needsResync = false;
        _resyncAttempts = 0;
        OnPropertyChanged(nameof(FollowingText));
        TrySendInit();
    });

    private void OnHostApplied(object? sender, int version) => RunOnUi(() =>
    {
        _resyncAttempts = 0;
        OnPropertyChanged(nameof(FollowingText));
        ProcessBuffer();
        TryFlushView();
        TryResync();
        TryFlushFrame();
    });

    private void OnHostRejected(object? sender, LogHostRejection rejection) => RunOnUi(() =>
    {
        if (rejection.Reason == "not-initialized")
        {
            _frameKind = FrameKind.None;
            TrySendInit();
            return;
        }

        if (!_host.IsInitialized)
        {
            SetStatus("日志编辑器初始化被拒绝: " + rejection.Reason);
            return;
        }

        if (_resyncAttempts >= 2)
        {
            SetStatus("日志编辑器同步失败: " + rejection.Reason);
            return;
        }

        _needsResync = true;
        TryResync();
    });

    private void OnHostInteraction(object? sender, LogHostInteraction interaction) => RunOnUi(() =>
    {
        OnPropertyChanged(nameof(FollowingText));
        if (_needsResync)
        {
            TryResync();
            return;
        }

        ProcessBuffer();
        TryFlushFrame();
    });

    private void OnHostAvailabilityChanged(object? sender, EventArgs e) => RunOnUi(() =>
    {
        _isFallbackVisible = _host.FailureMessage is { Length: > 0 };
        _fallbackNotice = _host.FailureMessage ?? string.Empty;
        if (_isFallbackVisible) UpdateFallback();
        OnPropertyChanged(nameof(FallbackVisibility));
        OnPropertyChanged(nameof(FallbackNotice));
    });

    private void SetFallbackFromHost()
    {
        _isFallbackVisible = true;
        _fallbackNotice = _host.FailureMessage ?? "WebView2 运行时不可用，已切换为只读回退文本。";
        UpdateFallback();
        OnPropertyChanged(nameof(FallbackVisibility));
        OnPropertyChanged(nameof(FallbackNotice));
    }
}
