using System.Security;

using Microsoft.Win32;

namespace ClipBridgeShell_CS.Services;

public enum StartupState
{
    Enabled,
    Disabled,
    DisabledByUser,
    NotSupported,
    Unknown,
}

/// <summary>
/// Unpackaged startup registration through the single
/// <c>HKCU\Software\Microsoft\Windows\CurrentVersion\Run</c> value. A user disable
/// recorded in <c>Explorer\StartupApproved\Run</c> (odd first byte) is never
/// overwritten; the caller must direct the user to Windows' Startup apps page.
/// </summary>
/// <remarks>The Run value stores the quoted executable followed by <c>--background</c>.</remarks>
public sealed class StartupService
{
    private const string DefaultRunSubKeyPath = @"Software\Microsoft\Windows\CurrentVersion\Run";
    private const string DefaultApprovedSubKeyPath =
        @"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    private const string DefaultValueName = "ClipBridge";
    private const string DisabledByUserMessage =
        "已在系统“启动应用/任务管理器”中被禁用，请先在系统设置中重新启用。";

    private readonly string _runSubKeyPath;
    private readonly string _approvedSubKeyPath;
    private readonly string _valueName;
    private readonly string? _executablePath;

    public StartupService(
        string? runSubKeyPath = null,
        string? approvedSubKeyPath = null,
        string? valueName = null,
        string? executablePath = null)
    {
        _runSubKeyPath = string.IsNullOrWhiteSpace(runSubKeyPath) ? DefaultRunSubKeyPath : runSubKeyPath;
        _approvedSubKeyPath = string.IsNullOrWhiteSpace(approvedSubKeyPath)
            ? DefaultApprovedSubKeyPath
            : approvedSubKeyPath;
        _valueName = string.IsNullOrWhiteSpace(valueName) ? DefaultValueName : valueName;
        _executablePath = string.IsNullOrWhiteSpace(executablePath) ? Environment.ProcessPath : executablePath;
    }

    public StartupState GetState()
    {
        if (!OperatingSystem.IsWindows())
        {
            return StartupState.NotSupported;
        }

        try
        {
            using var run = Registry.CurrentUser.OpenSubKey(_runSubKeyPath, writable: false);
            if (run?.GetValue(_valueName) is null)
            {
                return StartupState.Disabled;
            }

            using var approved = Registry.CurrentUser.OpenSubKey(_approvedSubKeyPath, writable: false);
            if (approved?.GetValue(_valueName) is byte[] bytes && bytes.Length >= 12)
            {
                // StartupApproved Run records: even first byte = enabled, odd = disabled by
                // the user in Task Manager / Startup apps. Preserve that decision.
                return (bytes[0] & 1) == 1
                    ? StartupState.DisabledByUser
                    : StartupState.Enabled;
            }

            return StartupState.Enabled;
        }
        catch (UnauthorizedAccessException)
        {
            return StartupState.NotSupported;
        }
        catch (SecurityException)
        {
            return StartupState.NotSupported;
        }
        catch (Exception)
        {
            return StartupState.Unknown;
        }
    }

    public (bool Success, StartupState State, string? Error) SetEnabled(bool enabled)
    {
        if (!OperatingSystem.IsWindows())
        {
            return (false, StartupState.NotSupported, "当前平台不支持开机自启。");
        }

        if (enabled)
        {
            if (GetState() == StartupState.DisabledByUser)
            {
                return (false, StartupState.DisabledByUser, DisabledByUserMessage);
            }

            if (string.IsNullOrWhiteSpace(_executablePath))
            {
                return (false, StartupState.NotSupported, "无法确定可执行文件路径，开机自启未更新。");
            }
        }

        try
        {
            if (enabled)
            {
                using var run = Registry.CurrentUser.OpenSubKey(_runSubKeyPath, writable: true)
                    ?? Registry.CurrentUser.CreateSubKey(_runSubKeyPath);
                run?.SetValue(
                    _valueName,
                    $"\"{_executablePath}\" --background",
                    RegistryValueKind.String);
            }
            else
            {
                using var run = Registry.CurrentUser.OpenSubKey(_runSubKeyPath, writable: true);
                run?.DeleteValue(_valueName, throwOnMissingValue: false);
            }

            var state = GetState();
            if (enabled && state == StartupState.DisabledByUser)
            {
                return (false, StartupState.DisabledByUser, DisabledByUserMessage);
            }

            var success = enabled
                ? state == StartupState.Enabled
                : state == StartupState.Disabled;
            if (success)
            {
                return (true, state, null);
            }

            return (
                false,
                state,
                enabled ? "开机自启写入后回读状态异常。" : "开机自启关闭后回读状态仍为启用。");
        }
        catch (UnauthorizedAccessException)
        {
            return (false, StartupState.NotSupported, "没有写入开机自启注册表的权限（可能被系统策略限制）。");
        }
        catch (SecurityException)
        {
            return (false, StartupState.NotSupported, "没有写入开机自启注册表的权限（可能被系统策略限制）。");
        }
        catch (Exception error)
        {
            return (false, StartupState.Unknown, $"更新开机自启失败（{error.GetType().Name}）。");
        }
    }
}
