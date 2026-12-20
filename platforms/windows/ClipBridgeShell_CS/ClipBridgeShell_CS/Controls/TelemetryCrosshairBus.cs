namespace ClipBridgeShell_CS.Controls;

public readonly record struct CrosshairSyncEvent(
    string SyncGroup,
    double? NormalizedX,
    object Source);

/// <summary>
/// Lightweight UI-thread bus synchronizing hover crosshairs across all
/// <see cref="TelemetryChart"/> instances sharing the same <c>SyncGroup</c>.
/// </summary>
public static class TelemetryCrosshairBus
{
    public static event EventHandler<CrosshairSyncEvent>? Updated;

    public static void Publish(string? syncGroup, double? normalizedX, object source)
    {
        if (string.IsNullOrWhiteSpace(syncGroup))
        {
            return;
        }

        Updated?.Invoke(source, new CrosshairSyncEvent(syncGroup, normalizedX, source));
    }
}
