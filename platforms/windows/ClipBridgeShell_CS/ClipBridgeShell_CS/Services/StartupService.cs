using System.Diagnostics;
using System.Linq;
using System.Security;

using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Helpers;

using Microsoft.Win32;

using Windows.ApplicationModel;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// 自启状态/设置。所有同步系统调用（HKCU Run 键、schtasks 进程）都必须离开 UI 线程：
/// 注册表访问可能等待配置管理器，schtasks 进程最长可阻塞 10 秒。MSIX 的
/// <see cref="StartupTask"/> 本身是 WinRT 异步 API（元数据 Agile/Both），保持直接 await。
/// </summary>
public class StartupService : IStartupService
{
    private const string RegistryRunPath = @"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
    private const string RegistryKeyName = "ClipBridge";
    private const string MsixTaskId = "ClipBridgeStartupTask";
    private const string ScheduledTaskName = "ClipBridge_AutoStart";

    /// <summary>自启时传入，用于启动后直接最小化到托盘。</summary>
    public const string StartupToTrayArgument = "--startup-to-tray";

    /// <summary>当前进程是否带有“自启到托盘”参数（由注册表/计划任务传入）。</summary>
    public static bool IsStartupToTrayRequested()
    {
        var args = Environment.GetCommandLineArgs();
        return args.Any(a => string.Equals(a, StartupToTrayArgument, StringComparison.Ordinal));
    }

    public IReadOnlyList<StartupMethod> GetAvailableMethods()
    {
        // 说明：这里刻意不再提供 StartupMethod.ScheduledTask。
        // 该方式需要 schtasks /Create /SC ONLOGON，而它在非提权进程下必然返回
        // "Access is denied"，旧实现因此回落到 Verb="runas" 强制弹 UAC。
        // 一个常驻托盘、按用户登录自启的应用完全不需要管理员权限，
        // 注册表 Run 键（HKCU）足以实现同样的效果且零提权。
        // 枚举值保留仅用于兼容历史设置里可能持久化的字符串。
        var methods = new List<StartupMethod> { StartupMethod.Registry };
#if !DEBUG
        if (RuntimeHelper.IsMSIX)
        {
            methods.Insert(0, StartupMethod.MsixStartupTask);
        }
#endif
        return methods;
    }

    public async Task<StartupState> GetStateAsync(StartupMethod method)
    {
        return method switch
        {
            // HKCU Run 键读取是同步注册表 IO：排到线程池，避免 Settings 页在 UI 线程等待。
            StartupMethod.Registry => await Task.Run(GetRegistryState),
            // 计划任务方式已废弃：不再查询，避免任何 schtasks 调用。
            StartupMethod.ScheduledTask => StartupState.NotSupported,
            StartupMethod.MsixStartupTask => await GetMsixStateAsync(),
            _ => StartupState.NotSupported,
        };
    }

    public async Task<StartupState> SetEnabledAsync(StartupMethod method, bool enable)
    {
        if (enable)
        {
            // 只禁用其他方式，不碰即将启用的目标方式
            await DisableMethodsExceptAsync(method);
        }

        return method switch
        {
            StartupMethod.Registry => await Task.Run(() => SetRegistryEnabled(enable)),
            // 计划任务方式已废弃：明确返回不支持，绝不提权。
            StartupMethod.ScheduledTask => StartupState.NotSupported,
            StartupMethod.MsixStartupTask => await SetMsixEnabledAsync(enable),
            _ => StartupState.NotSupported,
        };
    }

    public async Task DisableAllAsync()
    {
        await Task.Run(() => SetRegistryEnabled(false));
        await TryDeleteLegacyScheduledTaskAsync();
        if (RuntimeHelper.IsMSIX)
        {
            await SetMsixEnabledAsync(false);
        }
    }

    private async Task DisableMethodsExceptAsync(StartupMethod except)
    {
        if (except != StartupMethod.Registry)
        {
            await Task.Run(() => SetRegistryEnabled(false));
        }
        if (except != StartupMethod.ScheduledTask)
        {
            await TryDeleteLegacyScheduledTaskAsync();
        }
        if (except != StartupMethod.MsixStartupTask && RuntimeHelper.IsMSIX)
        {
            await SetMsixEnabledAsync(false);
        }
    }

    /// <summary>
    /// 尽力清理旧版本创建的计划任务（历史遗留）。
    /// 刻意只用非提权方式：删不掉就算了，绝不为清理旧数据弹 UAC。
    /// 该任务只会按用户登录启动 ClipBridge，不删也不影响功能或安全。
    /// </summary>
    private static async Task TryDeleteLegacyScheduledTaskAsync()
    {
        try
        {
            await RunSchtasksAsync($"/Delete /TN \"{ScheduledTaskName}\" /F");
        }
        catch
        {
            // 忽略：无权限/不存在都无需处理
        }
    }

    #region Registry Run Key

    private static StartupState GetRegistryState()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RegistryRunPath, false);
            var value = key?.GetValue(RegistryKeyName);
            return value != null ? StartupState.Enabled : StartupState.Disabled;
        }
        catch (SecurityException)
        {
            return StartupState.NotSupported;
        }
        catch
        {
            return StartupState.Unknown;
        }
    }

    private static StartupState SetRegistryEnabled(bool enable)
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RegistryRunPath, true);
            if (key == null)
            {
                return StartupState.NotSupported;
            }

            if (enable)
            {
                var exePath = Environment.ProcessPath;
                if (string.IsNullOrEmpty(exePath))
                {
                    return StartupState.NotSupported;
                }
                key.SetValue(RegistryKeyName, $"\"{exePath}\" {StartupToTrayArgument}");
                return StartupState.Enabled;
            }
            else
            {
                if (key.GetValue(RegistryKeyName) != null)
                {
                    key.DeleteValue(RegistryKeyName, false);
                }
                return StartupState.Disabled;
            }
        }
        catch (SecurityException)
        {
            return StartupState.NotSupported;
        }
        catch
        {
            return StartupState.Unknown;
        }
    }

    #endregion

    #region Legacy scheduled-task cleanup (best effort, never elevated)

    /// <summary>
    /// 在后台启动 schtasks 并异步等待（硬超时 10 秒）。原实现是
    /// <c>ReadToEnd() + WaitForExit(10_000)</c>，会同步占住调用线程最长 10 秒；
    /// 这里整个进程生命周期都排在线程池，同时读取 stdout/stderr 避免管道写满互相等待。
    /// </summary>
    private static Task<(int ExitCode, string Output)> RunSchtasksAsync(string arguments)
    {
        return Task.Run(async () =>
        {
            var psi = new ProcessStartInfo
            {
                FileName = "schtasks.exe",
                Arguments = arguments,
                UseShellExecute = false,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                CreateNoWindow = true,
            };

            using var proc = Process.Start(psi);
            if (proc == null)
            {
                return (-1, string.Empty);
            }

            var outputTask = proc.StandardOutput.ReadToEndAsync();
            var errorTask = proc.StandardError.ReadToEndAsync();

            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(10));
            try
            {
                await proc.WaitForExitAsync(timeout.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                // 与原实现一致：超时视为清理失败（调用方本来就忽略结果），绝不等待到死。
                try
                {
                    proc.Kill(entireProcessTree: true);
                }
                catch
                {
                }

                // 已超时：输出读取最多再等 1 秒收尾（kill 失败时也不能无限挂住调用方）。
                await WaitQuietlyAsync(outputTask).ConfigureAwait(false);
                await WaitQuietlyAsync(errorTask).ConfigureAwait(false);
                return (-1, string.Empty);
            }

            var output = await outputTask.ConfigureAwait(false);
            _ = await errorTask.ConfigureAwait(false);
            return (proc.ExitCode, output);
        });
    }

    private static async Task WaitQuietlyAsync(Task task)
    {
        try
        {
            await task.WaitAsync(TimeSpan.FromSeconds(1)).ConfigureAwait(false);
        }
        catch
        {
            // 超时/读取失败都无需处理：调用方只关心清理结果（本来就被忽略）。
        }
    }

    #endregion

    #region MSIX StartupTask

    private static async Task<StartupState> GetMsixStateAsync()
    {
        if (!RuntimeHelper.IsMSIX)
        {
            return StartupState.NotSupported;
        }

        try
        {
            var task = await StartupTask.GetAsync(MsixTaskId);
            return MapMsixState(task.State);
        }
        catch
        {
            return StartupState.NotSupported;
        }
    }

    private static async Task<StartupState> SetMsixEnabledAsync(bool enable)
    {
        if (!RuntimeHelper.IsMSIX)
        {
            return StartupState.NotSupported;
        }

        try
        {
            var task = await StartupTask.GetAsync(MsixTaskId);

            if (enable)
            {
                var newState = await task.RequestEnableAsync();
                return MapMsixState(newState);
            }
            else
            {
                // StartupTask 是 Agile/Both 的 WinRT 类型；Disable 可能同步更新包状态，
                // 与其它自启设置一样离开 UI 线程执行。
                await Task.Run(task.Disable);
                return StartupState.Disabled;
            }
        }
        catch
        {
            return StartupState.NotSupported;
        }
    }

    private static StartupState MapMsixState(StartupTaskState state)
    {
        return state switch
        {
            StartupTaskState.Enabled => StartupState.Enabled,
            StartupTaskState.Disabled => StartupState.Disabled,
            StartupTaskState.DisabledByUser => StartupState.DisabledByUser,
            StartupTaskState.DisabledByPolicy => StartupState.DisabledByUser,
            StartupTaskState.EnabledByPolicy => StartupState.Enabled,
            _ => StartupState.Unknown,
        };
    }

    #endregion
}
