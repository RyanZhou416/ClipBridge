namespace ClipBridgeShell_CS.Core.ViewLogic;

public readonly record struct RectInt(int X, int Y, int Width, int Height)
{
    public int Right => X + Math.Max(0, Width);
    public int Bottom => Y + Math.Max(0, Height);
    public long Area => (long)Math.Max(0, Width) * Math.Max(0, Height);
}

public readonly record struct SavedWindowPlacement(
    int X,
    int Y,
    int Width,
    int Height,
    bool IsMaximized);

public readonly record struct ResolvedWindowPlacement(
    RectInt Bounds,
    bool IsMaximized,
    bool WasRecentered);

/// <summary>
/// Pure multi-monitor safe window placement policy. Ensures restored window
/// bounds never strand off-screen when an external display is disconnected or
/// DPI/resolution changes.
/// </summary>
public static class WindowPlacementPolicy
{
    public static ResolvedWindowPlacement ResolveSafeBounds(
        SavedWindowPlacement? saved,
        IReadOnlyList<RectInt> monitorWorkAreas,
        int defaultWidth = 1280,
        int defaultHeight = 760,
        int minWidth = 640,
        int minHeight = 520)
    {
        ArgumentNullException.ThrowIfNull(monitorWorkAreas);
        var primary = monitorWorkAreas.Count > 0
            ? monitorWorkAreas[0]
            : new RectInt(0, 0, Math.Max(defaultWidth, 1280), Math.Max(defaultHeight, 760));

        if (saved is not { } s || s.Width <= 0 || s.Height <= 0)
        {
            return new ResolvedWindowPlacement(
                CenterIn(primary, defaultWidth, defaultHeight, minWidth, minHeight),
                IsMaximized: false,
                WasRecentered: true);
        }

        var requested = new RectInt(s.X, s.Y, Math.Max(minWidth, s.Width), Math.Max(minHeight, s.Height));
        var bestArea = 0L;
        var bestMonitor = primary;
        foreach (var mon in monitorWorkAreas)
        {
            var inter = IntersectArea(requested, mon);
            if (inter > bestArea)
            {
                bestArea = inter;
                bestMonitor = mon;
            }
        }

        var minVisibleArea = Math.Max(1L, requested.Area / 4);
        if (bestArea < minVisibleArea)
        {
            return new ResolvedWindowPlacement(
                CenterIn(primary, requested.Width, requested.Height, minWidth, minHeight),
                IsMaximized: s.IsMaximized,
                WasRecentered: true);
        }

        var clamped = ClampInto(requested, bestMonitor, minWidth, minHeight);
        return new ResolvedWindowPlacement(clamped, s.IsMaximized, WasRecentered: false);
    }

    private static RectInt ClampInto(RectInt rect, RectInt workArea, int minWidth, int minHeight)
    {
        var w = Math.Clamp(rect.Width, Math.Min(minWidth, workArea.Width), Math.Max(1, workArea.Width));
        var h = Math.Clamp(rect.Height, Math.Min(minHeight, workArea.Height), Math.Max(1, workArea.Height));
        var x = Math.Clamp(rect.X, workArea.X, Math.Max(workArea.X, workArea.Right - w));
        var y = Math.Clamp(rect.Y, workArea.Y, Math.Max(workArea.Y, workArea.Bottom - h));
        return new RectInt(x, y, w, h);
    }

    private static RectInt CenterIn(RectInt workArea, int desiredW, int desiredH, int minWidth, int minHeight)
    {
        var w = Math.Clamp(desiredW, Math.Min(minWidth, workArea.Width), Math.Max(1, workArea.Width));
        var h = Math.Clamp(desiredH, Math.Min(minHeight, workArea.Height), Math.Max(1, workArea.Height));
        var x = workArea.X + Math.Max(0, (workArea.Width - w) / 2);
        var y = workArea.Y + Math.Max(0, (workArea.Height - h) / 2);
        return new RectInt(x, y, w, h);
    }

    private static long IntersectArea(RectInt a, RectInt b)
    {
        var left = Math.Max(a.X, b.X);
        var top = Math.Max(a.Y, b.Y);
        var right = Math.Min(a.Right, b.Right);
        var bottom = Math.Min(a.Bottom, b.Bottom);
        if (right <= left || bottom <= top)
        {
            return 0;
        }

        return (long)(right - left) * (bottom - top);
    }
}
