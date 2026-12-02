using System;
using System.Threading;
using System.Threading.Tasks;

using ClipBridgeShell_CS.Views;

using Microsoft.UI.Dispatching;

namespace ClipBridgeShell_CS.Helpers;

/// <summary>
/// 启动后空闲时预热未打开过的页面（只构建并立即丢弃，用于预热 XAML 类型/JIT/模板解析）。
///
/// 为什么不“直接留存页面实例”：WinUI 的 <c>Frame</c> 只会缓存它真正导航过的页面
/// （NavigationCacheMode），自行 new 出来的页面无法塞进 Frame；而启动阶段导航一遍会让
/// 用户看到页面闪切。因此这里只付一次“首次构造”的代价，把首次点击从 ~115 ms 降到
/// 热构造水平；页面本体仍由 Frame 按需创建/缓存（Main/Settings 已是 Required）。
///
/// 关闭方式：CB_DISABLE_PAGE_WARMUP=1（用于 A/B 测量）。
/// </summary>
internal static class PageWarmup
{
    private static readonly bool Disabled =
        string.Equals(Environment.GetEnvironmentVariable("CB_DISABLE_PAGE_WARMUP"), "1", StringComparison.Ordinal);

    private static int _scheduled;

    /// <summary>首帧之后调用；进程内只调度一次。</summary>
    internal static void Schedule()
    {
        if (Disabled) return;
        if (Interlocked.Exchange(ref _scheduled, 1) != 0) return;

        var dispatcher = App.MainWindow?.DispatcherQueue;
        if (dispatcher is null) return;

        _ = RunAsync(dispatcher);
    }

    private static async Task RunAsync(DispatcherQueue dispatcher)
    {
        // 等首屏图表/背景图这些既有延后工作先落地，再开始预热；分帧插入，避免一次大停顿。
        await Task.Delay(1200);

        await WarmAsync(dispatcher, WarmHistoryPage);
        await Task.Delay(120);

        await WarmAsync(dispatcher, WarmSettingsPage);
        await Task.Delay(120);

        await WarmAsync(dispatcher, WarmDevicesPage);

        StartupTrace.Mark("page-warmup-done");
    }

    private static Task WarmAsync(DispatcherQueue dispatcher, Action warmup)
    {
        var tcs = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var enqueued = dispatcher.TryEnqueue(DispatcherQueuePriority.Low, () =>
        {
            try
            {
                warmup();
            }
            catch (Exception ex)
            {
                StartupTrace.Mark($"page-warmup-error {ex.GetType().Name}");
            }
            finally
            {
                tcs.TrySetResult();
            }
        });

        if (!enqueued)
        {
            tcs.TrySetResult();
        }

        return tcs.Task;
    }

    private static void WarmHistoryPage()
    {
        var page = new HistoryPage();
        page.ViewModel.Dispose();
        StartupTrace.Mark("page-warmup history");
    }

    private static void WarmSettingsPage()
    {
        _ = new SettingsPage();
        StartupTrace.Mark("page-warmup settings");
    }

    private static void WarmDevicesPage()
    {
        var page = new DevicesPage();
        // DevicesViewModel 在构造时订阅 EventPump；丢弃前按“离开页面”的同一路径退订。
        page.ViewModel.OnNavigatedFrom();
        StartupTrace.Mark("page-warmup devices");
    }
}
