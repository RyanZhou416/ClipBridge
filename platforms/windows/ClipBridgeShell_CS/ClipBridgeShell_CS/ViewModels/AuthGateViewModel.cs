using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;

using Microsoft.UI.Xaml;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Drives the M5.1 first-run onboarding and unlock card. Passwords and recovery
/// keys stay in memory only and are never logged or written to settings.
/// </summary>
public sealed partial class AuthGateViewModel : CoreAwareViewModel
{
    private readonly ProfileUnlockOrchestrator _orchestrator;
    private string _recoveryKey = string.Empty;
    private string _error = string.Empty;
    private string _notice = string.Empty;
    private bool _recoveryKeyAcknowledged;
    private bool _rememberUnlock = true;
    private bool _isBusy;

    public AuthGateViewModel(CoreLifecycleHost core, ProfileUnlockOrchestrator orchestrator)
        : base(core)
    {
        _orchestrator = orchestrator ?? throw new ArgumentNullException(nameof(orchestrator));
        core.DiagnosticsChanged += OnCoreChanged;
        SyncFromCore();
    }

    public Visibility SetupVisibility =>
        Core.State == CoreState.SetupRequired ? Visibility.Visible : Visibility.Collapsed;

    public Visibility LockedVisibility =>
        Core.State == CoreState.Locked ? Visibility.Visible : Visibility.Collapsed;

    public Visibility RecoveryKeyVisibility =>
        Core.State == CoreState.SetupRequired && _recoveryKey.Length > 0
            ? Visibility.Visible
            : Visibility.Collapsed;

    public Visibility BusyVisibility => _isBusy ? Visibility.Visible : Visibility.Collapsed;

    public string RecoveryKey => _recoveryKey;

    public string ProfileText => _orchestrator.ActiveProfile is { } profile
        ? $"Profile: {profile.ProfileId}"
        : "Profile: (none)";

    public bool RecoveryKeyAcknowledged
    {
        get => _recoveryKeyAcknowledged;
        set
        {
            if (_recoveryKeyAcknowledged == value)
            {
                return;
            }

            _recoveryKeyAcknowledged = value;
            OnPropertyChanged(nameof(RecoveryKeyAcknowledged));
            OnPropertyChanged(nameof(CanCreate));
        }
    }

    public bool RememberUnlock
    {
        get => _rememberUnlock;
        set
        {
            if (_rememberUnlock == value)
            {
                return;
            }

            _rememberUnlock = value;
            OnPropertyChanged(nameof(RememberUnlock));
        }
    }

    public bool IsBusy => _isBusy;

    public bool CanCreate => !_isBusy && _recoveryKeyAcknowledged && _recoveryKey.Length > 0;

    public bool CanSubmit => !_isBusy;

    public string ErrorMessage => _error;

    public bool HasError => _error.Length > 0;

    public string Notice => _notice;

    public bool HasNotice => _notice.Length > 0;

    protected override void DisposeCore()
    {
        Core.DiagnosticsChanged -= OnCoreChanged;
        base.DisposeCore();
    }

    private void OnCoreChanged(CoreDiagnostics diagnostics)
    {
        RunOnUi(SyncFromCore);
    }

    private void SyncFromCore()
    {
        if (Core.State == CoreState.Ready)
        {
            SetError(string.Empty);
        }

        if (Core.State == CoreState.SetupRequired)
        {
            EnsureRecoveryKey();
        }
        else if (Core.State != CoreState.Loading)
        {
            // Keep the one-time key visible across a failed create attempt so the
            // user can retry with the same key after fixing the password.
            ClearRecoveryKey();
        }

        _notice = Core.State == CoreState.Locked
            && _orchestrator.LastStartup?.Notice is { Length: > 0 } notice
                ? notice
                : string.Empty;
        OnPropertyChanged(nameof(Notice));
        OnPropertyChanged(nameof(HasNotice));
        OnPropertyChanged(nameof(SetupVisibility));
        OnPropertyChanged(nameof(LockedVisibility));
        OnPropertyChanged(nameof(RecoveryKeyVisibility));
        OnPropertyChanged(nameof(ProfileText));
    }

    private void EnsureRecoveryKey()
    {
        if (_recoveryKey.Length > 0)
        {
            return;
        }

        try
        {
            _recoveryKey = CoreLifecycleHost.GenerateRecoveryKey();
            _recoveryKeyAcknowledged = false;
            OnPropertyChanged(nameof(RecoveryKey));
            OnPropertyChanged(nameof(RecoveryKeyAcknowledged));
            OnPropertyChanged(nameof(RecoveryKeyVisibility));
            OnPropertyChanged(nameof(CanCreate));
        }
        catch (Exception)
        {
            SetError("Could not generate a recovery key. Check the Core diagnostics.");
        }
    }

    private void ClearRecoveryKey()
    {
        if (_recoveryKey.Length == 0)
        {
            return;
        }

        _recoveryKey = string.Empty;
        _recoveryKeyAcknowledged = false;
        OnPropertyChanged(nameof(RecoveryKey));
        OnPropertyChanged(nameof(RecoveryKeyAcknowledged));
        OnPropertyChanged(nameof(RecoveryKeyVisibility));
        OnPropertyChanged(nameof(CanCreate));
    }

    private void SetError(string message)
    {
        if (_error == message)
        {
            return;
        }

        _error = message;
        OnPropertyChanged(nameof(ErrorMessage));
        OnPropertyChanged(nameof(HasError));
    }

    private void SetBusy(bool busy)
    {
        _isBusy = busy;
        OnPropertyChanged(nameof(IsBusy));
        OnPropertyChanged(nameof(BusyVisibility));
        OnPropertyChanged(nameof(CanCreate));
        OnPropertyChanged(nameof(CanSubmit));
    }
}
