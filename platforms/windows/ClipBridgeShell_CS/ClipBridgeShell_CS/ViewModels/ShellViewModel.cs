using System.Diagnostics;
using System.Text;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Services;

using CommunityToolkit.Mvvm.Input;

using Microsoft.UI.Xaml;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Shell chrome state: the Core-degraded InfoBar, the workspace/auth-gate
/// visibility switch and the retry / diagnostics actions. Navigation itself
/// stays in <see cref="Views.ShellPage"/>.
/// </summary>
public sealed class ShellViewModel : CoreAwareViewModel
{
    private readonly ProfileUnlockOrchestrator _orchestrator;
    private readonly ClipboardAdapter _clipboard;
    private string _degradedMessage = string.Empty;
    private bool _isBackEnabled;

    public ShellViewModel(
        CoreLifecycleHost core,
        ProfileUnlockOrchestrator orchestrator,
        ClipboardAdapter clipboard)
        : base(core)
    {
        _orchestrator = orchestrator ?? throw new ArgumentNullException(nameof(orchestrator));
        _clipboard = clipboard ?? throw new ArgumentNullException(nameof(clipboard));

        RetryCoreInitCommand = new AsyncRelayCommand(RetryCoreInitAsync, () => Core.State == CoreState.Degraded);
        CopyDiagnosticsCommand = new AsyncRelayCommand(CopyDiagnosticsAsync);
        OpenLogsCommand = new RelayCommand(OpenLogsFolder);

        core.StateChanged += OnCoreStateChanged;
        SyncDegradedState();
    }

    public IAsyncRelayCommand RetryCoreInitCommand
    {
        get;
    }

    public IAsyncRelayCommand CopyDiagnosticsCommand
    {
        get;
    }

    public IRelayCommand OpenLogsCommand
    {
        get;
    }

    public bool IsBackEnabled
    {
        get => _isBackEnabled;
        set
        {
            if (_isBackEnabled == value)
            {
                return;
            }

            _isBackEnabled = value;
            OnPropertyChanged();
        }
    }

    public Visibility WorkspaceVisibility =>
        Core.State is CoreState.Ready or CoreState.Degraded
            ? Visibility.Visible
            : Visibility.Collapsed;

    public Visibility AuthGateVisibility =>
        Core.State is CoreState.SetupRequired or CoreState.Locked
            ? Visibility.Visible
            : Visibility.Collapsed;

    public bool IsCoreDegraded => Core.State == CoreState.Degraded;

    public string CoreDegradedMessage => _degradedMessage;

    protected override void DisposeCore()
    {
        Core.StateChanged -= OnCoreStateChanged;
        base.DisposeCore();
    }

    private void OnCoreStateChanged(CoreState state)
    {
        RunOnUi(SyncDegradedState);
    }

    private void SyncDegradedState()
    {
        _degradedMessage = IsCoreDegraded
            ? Core.Diagnostics.LastErrorMessage is { Length: > 0 } message
                ? message
                : "Core unavailable. Retry initialization or copy diagnostics."
            : string.Empty;

        OnPropertyChanged(nameof(WorkspaceVisibility));
        OnPropertyChanged(nameof(AuthGateVisibility));
        OnPropertyChanged(nameof(IsCoreDegraded));
        OnPropertyChanged(nameof(CoreDegradedMessage));
        RetryCoreInitCommand.NotifyCanExecuteChanged();
    }

    private async Task RetryCoreInitAsync()
    {
        try
        {
            await _orchestrator.TryAutoStartAsync(Environment.MachineName);
        }
        catch (Exception)
        {
        }

        RunOnUi(SyncDegradedState);
    }

    private async Task CopyDiagnosticsAsync()
    {
        try
        {
            await _clipboard.WriteInternalTextAsync(BuildDiagnosticsText());
        }
        catch (Exception)
        {
        }
    }

    private string BuildDiagnosticsText()
    {
        var diagnostics = Diagnostics;
        var builder = new StringBuilder();
        builder.AppendLine("ClipBridge diagnostics");
        builder.Append("core_state: ").AppendLine(diagnostics.State.ToString());
        builder.Append("core_version: ").AppendLine(string.IsNullOrWhiteSpace(diagnostics.CoreVersion)
            ? "(not loaded)"
            : diagnostics.CoreVersion);
        builder.Append("profile_id: ").AppendLine(diagnostics.ProfileId ?? "(none)");
        builder.Append("endpoint_id: ").AppendLine(diagnostics.EndpointId ?? "(none)");
        builder.Append("data_root: ").AppendLine(diagnostics.DataRoot);
        builder.Append("log_dir: ").AppendLine(diagnostics.LogDir);
        builder.Append("log_store: ").AppendLine(diagnostics.LogStoreAvailable ? "available" : "unavailable");
        if (diagnostics.LastErrorCode is { } errorCode)
        {
            builder.Append("last_error: ").Append(errorCode).Append(": ").AppendLine(diagnostics.LastErrorMessage ?? string.Empty);
        }

        return builder.ToString();
    }

    private void OpenLogsFolder()
    {
        try
        {
            var logDir = Diagnostics.LogDir;
            if (string.IsNullOrWhiteSpace(logDir))
            {
                return;
            }

            Process.Start(new ProcessStartInfo
            {
                FileName = "explorer.exe",
                Arguments = $"\"{logDir}\"",
                UseShellExecute = true,
            });
        }
        catch (Exception)
        {
        }
    }
}
