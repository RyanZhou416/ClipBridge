namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Short-lived clipboard self-write suppression. A managed write suppresses every
/// clipboard change while it is in flight; after it completes, the recorded
/// sequence number and/or content fingerprint stay suppressed for the window.
/// This is a loop guard only: Core still performs its own content dedup.
/// </summary>
public sealed class ClipboardEchoGuard
{
    private static readonly TimeSpan DefaultSuppressWindow = TimeSpan.FromMilliseconds(1500);

    private readonly object _gate = new();
    private readonly TimeSpan _window;
    private readonly Dictionary<uint, long> _sequences = new();
    private readonly Dictionary<string, long> _fingerprints = new(StringComparer.Ordinal);
    private long _internalSuppressUntil;
    private int _inFlightWrites;

    public ClipboardEchoGuard(TimeSpan? suppressWindow = null)
    {
        var window = suppressWindow ?? DefaultSuppressWindow;
        if (window < TimeSpan.Zero)
        {
            throw new ArgumentOutOfRangeException(nameof(suppressWindow));
        }

        _window = window;
    }

    /// <summary>
    /// Registers a Shell-managed clipboard write. The returned scope must be
    /// disposed when the write completes; disposal is idempotent.
    /// </summary>
    public IDisposable BeginManagedWrite(string? contentFingerprint = null, bool internalOnly = false)
    {
        var now = Environment.TickCount64;
        lock (_gate)
        {
            _inFlightWrites++;
            if (contentFingerprint is not null)
            {
                _fingerprints[contentFingerprint] = Expiry(now);
            }

            if (internalOnly)
            {
                _internalSuppressUntil = Math.Max(_internalSuppressUntil, Expiry(now));
            }
        }

        return new WriteScope(this, contentFingerprint, internalOnly);
    }

    /// <summary>
    /// Records the Windows clipboard sequence number observed after a managed
    /// write, optionally together with the content fingerprint.
    /// </summary>
    public void RecordWriteSequence(uint sequenceNumber, string? contentFingerprint = null)
    {
        var now = Environment.TickCount64;
        lock (_gate)
        {
            if (sequenceNumber != 0)
            {
                _sequences[sequenceNumber] = Expiry(now);
            }

            if (contentFingerprint is not null)
            {
                _fingerprints[contentFingerprint] = Expiry(now);
            }

            PruneLocked(now);
        }
    }

    /// <summary>
    /// True while a managed write is in flight, during an internal-only write
    /// window, or when the sequence/fingerprint matches a recent write.
    /// </summary>
    public bool ShouldSuppress(uint sequenceNumber, string? contentFingerprint = null)
    {
        var now = Environment.TickCount64;
        lock (_gate)
        {
            PruneLocked(now);
            if (_inFlightWrites > 0)
            {
                return true;
            }

            if (now < _internalSuppressUntil)
            {
                return true;
            }

            if (sequenceNumber != 0 && _sequences.ContainsKey(sequenceNumber))
            {
                return true;
            }

            return contentFingerprint is not null && _fingerprints.ContainsKey(contentFingerprint);
        }
    }

    private long Expiry(long now) =>
        now + (long)Math.Ceiling(_window.TotalMilliseconds);

    private void EndManagedWrite(string? contentFingerprint, bool internalOnly)
    {
        var now = Environment.TickCount64;
        lock (_gate)
        {
            if (_inFlightWrites > 0)
            {
                _inFlightWrites--;
            }

            if (contentFingerprint is not null)
            {
                _fingerprints[contentFingerprint] = Expiry(now);
            }

            if (internalOnly)
            {
                _internalSuppressUntil = Math.Max(_internalSuppressUntil, Expiry(now));
            }

            PruneLocked(now);
        }
    }

    private void PruneLocked(long now)
    {
        if (_sequences.Count > 0)
        {
            List<uint>? expired = null;
            foreach (var pair in _sequences)
            {
                if (pair.Value <= now)
                {
                    (expired ??= []).Add(pair.Key);
                }
            }

            if (expired is not null)
            {
                foreach (var key in expired)
                {
                    _sequences.Remove(key);
                }
            }
        }

        if (_fingerprints.Count > 0)
        {
            List<string>? expired = null;
            foreach (var pair in _fingerprints)
            {
                if (pair.Value <= now)
                {
                    (expired ??= []).Add(pair.Key);
                }
            }

            if (expired is not null)
            {
                foreach (var key in expired)
                {
                    _fingerprints.Remove(key);
                }
            }
        }
    }

    private sealed class WriteScope : IDisposable
    {
        private readonly ClipboardEchoGuard _owner;
        private readonly string? _contentFingerprint;
        private readonly bool _internalOnly;
        private int _disposed;

        public WriteScope(
            ClipboardEchoGuard owner,
            string? contentFingerprint,
            bool internalOnly)
        {
            _owner = owner;
            _contentFingerprint = contentFingerprint;
            _internalOnly = internalOnly;
        }

        public void Dispose()
        {
            if (Interlocked.Exchange(ref _disposed, 1) != 0)
            {
                return;
            }

            _owner.EndManagedWrite(_contentFingerprint, _internalOnly);
        }
    }
}
