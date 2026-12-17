using System.Globalization;

using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Services;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

// Cross-network cb-pair:// ticket export, local QR rendering, internal clipboard copy,
// verbatim ticket import, and peer helper methods. Tickets stay strictly in memory and
// are never logged or persisted to settings/diagnostics.
public sealed partial class DevicesViewModel
{
    private NativeCore.PairTicket? _activeTicket;
    private WriteableBitmap? _ticketQrBitmap;
    private string _qrTooLargeMessage = string.Empty;
    private string _ticketExpiryText = string.Empty;
    private string _importTicketInput = string.Empty;
    private string _pairingStatusText = string.Empty;
    private bool _isExportingTicket;
    private bool _isImportingTicket;

    public bool CanExportTicket => IsCoreReady && !_isExportingTicket;
    public bool CanImportTicket => IsCoreReady && !_isImportingTicket;
    public bool HasActiveTicket => _activeTicket is not null;
    public Visibility ActiveTicketVisibility => HasActiveTicket ? Visibility.Visible : Visibility.Collapsed;
    public Visibility TicketQrVisibility => _ticketQrBitmap is not null ? Visibility.Visible : Visibility.Collapsed;
    public Visibility QrTooLargeVisibility => _qrTooLargeMessage.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    public string TicketExpiryText
    {
        get => _ticketExpiryText; private set => SetProperty(ref _ticketExpiryText, value);
    }
    public string ImportTicketInput
    {
        get => _importTicketInput; set => SetProperty(ref _importTicketInput, value);
    }
    public string PairingStatusText
    {
        get => _pairingStatusText; private set => SetProperty(ref _pairingStatusText, value);
    }

    public WriteableBitmap? TicketQrBitmap
    {
        get => _ticketQrBitmap;
        private set
        {
            if (SetProperty(ref _ticketQrBitmap, value)) OnPropertyChanged(nameof(TicketQrVisibility));
        }
    }

    public string QrTooLargeMessage
    {
        get => _qrTooLargeMessage;
        private set
        {
            if (SetProperty(ref _qrTooLargeMessage, value)) OnPropertyChanged(nameof(QrTooLargeVisibility));
        }
    }

    public async Task ExportPairTicketAsync()
    {
        if (!CanExportTicket) return;
        _isExportingTicket = true;
        OnPropertyChanged(nameof(CanExportTicket));
        try
        {
            var ticket = await Core.ExportPairTicketAsync();
            _activeTicket = ticket;
            if (QrMatrixEncoder.TryEncode(ticket.Uri, out var matrix) && matrix is not null)
            {
                TicketQrBitmap = QrBitmapRenderer.Render(matrix);
                QrTooLargeMessage = string.Empty;
            }
            else
            {
                // Never truncate the ticket to force QR encoding.
                TicketQrBitmap = null;
                QrTooLargeMessage = "Ticket exceeds QR code capacity. Use Copy Ticket and paste it on the other device.";
            }

            TicketExpiryText = FormatTicketExpiry(ticket.ExpiresMs);
            OnPropertyChanged(nameof(HasActiveTicket));
            OnPropertyChanged(nameof(ActiveTicketVisibility));
            PairingStatusText = "Pairing ticket generated in memory. Share via QR or Copy Ticket (never saved to disk).";
        }
        catch (Exception error)
        {
            PairingStatusText = $"Failed to generate ticket: {DescribeCoreError(error)}";
        }
        finally
        {
            _isExportingTicket = false;
            OnPropertyChanged(nameof(CanExportTicket));
        }
    }

    public async Task CopyPairTicketAsync()
    {
        if (_activeTicket is not { } ticket) return;
        var result = await _adapter.WriteInternalTextAsync(ticket.Uri);
        PairingStatusText = result.Succeeded
            ? "Pairing ticket copied via internal write (excluded from clipboard history)."
            : result.ErrorMessage ?? "Could not copy pairing ticket.";
    }

    public async Task ImportPairTicketAsync(string? uri)
    {
        if (!CanImportTicket) return;
        if (string.IsNullOrWhiteSpace(uri))
        {
            PairingStatusText = "Enter or paste a cb-pair:// pairing ticket first.";
            return;
        }

        _isImportingTicket = true;
        OnPropertyChanged(nameof(CanImportTicket));
        try
        {
            // Forward verbatim to Core without parsing or rewriting the ticket.
            var outcome = await Core.ImportPairTicketAsync(uri);
            ImportTicketInput = string.Empty;
            var shortId = PeerItemView.FormatShortEndpointId(outcome.EndpointId);
            var message = outcome.State switch
            {
                NativeCore.PairImportState.Dialing =>
                    $"Dialing peer {shortId}. Account authentication and trust approval will follow.",
                NativeCore.PairImportState.AlreadyTrusted =>
                    $"Peer {shortId} is already trusted; connection hints updated.",
                NativeCore.PairImportState.AlreadyPending =>
                    $"Peer {shortId} is already awaiting trust approval. Check the pending SAS prompt.",
                NativeCore.PairImportState.RePairingRevoked =>
                    $"Re-pairing revoked peer {shortId}. Fresh authentication and approval are required.",
                _ => $"Pairing ticket accepted for peer {shortId}.",
            };
            PairingStatusText = message;
            SetBanner("Pairing ticket imported", message, InfoBarSeverity.Informational);
        }
        catch (Exception error)
        {
            var reason = DescribeCoreError(error);
            PairingStatusText = $"Import failed: {reason}";
            SetBanner("Pairing import failed", reason, InfoBarSeverity.Error);
        }
        finally
        {
            _isImportingTicket = false;
            OnPropertyChanged(nameof(CanImportTicket));
        }
    }

    public async Task PasteAndImportTicketAsync()
    {
        if (!CanImportTicket) return;
        string? clipboardText;
        try { clipboardText = await Task.Run(_adapter.TryReadTextWithoutCapture); }
        catch (Exception error)
        {
            PairingStatusText = $"Clipboard read failed ({error.GetType().Name}).";
            return;
        }

        if (string.IsNullOrWhiteSpace(clipboardText))
        {
            PairingStatusText = "Clipboard does not contain text to import.";
            return;
        }

        await ImportPairTicketAsync(clipboardText);
    }

    private void ClearActiveTicketState()
    {
        _activeTicket = null;
        _ticketQrBitmap = null;
        _qrTooLargeMessage = string.Empty;
        _ticketExpiryText = string.Empty;
        _importTicketInput = string.Empty;
    }

    private static string FormatTicketExpiry(long expiresMs)
    {
        if (expiresMs <= 0) return "Expires soon (managed by Core).";
        var localExpiry = DateTimeOffset.FromUnixTimeMilliseconds(expiresMs).ToLocalTime();
        var remaining = localExpiry - DateTimeOffset.Now;
        var remainingText = remaining.TotalSeconds > 60
            ? $"in {Math.Ceiling(remaining.TotalMinutes).ToString(CultureInfo.InvariantCulture)} min"
            : remaining.TotalSeconds > 0
                ? $"in {Math.Ceiling(remaining.TotalSeconds).ToString(CultureInfo.InvariantCulture)} s"
                : "expired";
        return $"Expires at {localExpiry.ToString("HH:mm:ss", CultureInfo.InvariantCulture)} ({remainingText}).";
    }

    private static Dictionary<string, string> BuildNotesLookup(Dictionary<string, string>? source)
    {
        var lookup = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        if (source is null) return lookup;
        foreach (var entry in source)
        {
            if (!string.IsNullOrWhiteSpace(entry.Key) && !string.IsNullOrWhiteSpace(entry.Value))
            {
                lookup[entry.Key] = entry.Value.Trim();
            }
        }

        return lookup;
    }

    private void SetCopyBanner(ClipboardWriteResult result, string successTitle, string successMessage) =>
        SetBanner(
            result.Succeeded ? successTitle : "Copy failed",
            result.Succeeded ? successMessage : result.ErrorMessage ?? "Could not write to clipboard.",
            result.Succeeded ? InfoBarSeverity.Informational : InfoBarSeverity.Warning);

    private string ResolveSpaceName()
    {
        var spaces = _peers.GetSpacesSnapshot();
        var defaultSpace = spaces.FirstOrDefault(s =>
            string.Equals(s.SpaceId, "default", StringComparison.OrdinalIgnoreCase)) ?? spaces.FirstOrDefault();
        return defaultSpace is not null && !string.IsNullOrWhiteSpace(defaultSpace.Name)
            ? defaultSpace.Name
            : defaultSpace?.SpaceId ?? "default";
    }

    private static string ResolvePeerDisplayName(NativeCore.PeerInfo peer) =>
        string.IsNullOrWhiteSpace(peer.DeviceName)
            ? PeerItemView.FormatShortEndpointId(peer.EndpointId)
            : peer.DeviceName.Trim();

    internal static string DescribeCoreError(Exception error) => error switch
    {
        NativeCore.CoreException.SasMismatch => "The 6-digit security code (SAS) did not match.",
        NativeCore.CoreException.InvalidPairTicket => "The pairing ticket is invalid, malformed, or expired.",
        NativeCore.CoreException.PeerNotPending => "This device is no longer awaiting approval.",
        NativeCore.CoreException.PeerNotTrusted => "This device is not trusted.",
        NativeCore.CoreException.PeerRevoked => "This device is revoked and must re-authenticate.",
        NativeCore.CoreException.PeerOffline => "This device is currently offline.",
        NativeCore.CoreException.NetworkUnavailable => "Network is currently unavailable.",
        NativeCore.CoreException.NotReady => "Core is not ready yet.",
        NativeCore.CoreException.ShuttingDown => "Core is shutting down.",
        NativeCore.CoreException.Busy => "Core is busy. Try again shortly.",
        NativeCore.CoreException.PolicyDenied => "Operation denied by Core policy.",
        NativeCore.CoreException.InvalidArgument => "Invalid request parameters.",
        NativeCore.CoreException => "Core rejected the operation.",
        _ => $"Operation failed ({error.GetType().Name}).",
    };
}
