namespace ClipBridgeShell_CS.Core.ViewLogic;

public readonly record struct CubicBezierSegment(
    NormalizedPoint Start,
    NormalizedPoint Control1,
    NormalizedPoint Control2,
    NormalizedPoint End);

public readonly record struct NiceCeiling(double Value, string Label);

/// <summary>
/// Clean-room monotone cubic Hermite spline (Fritsch-Carlson) and nice-axis
/// scale helpers for ClipBridge telemetry charts. Zero external dependencies,
/// AOT/Trim clean, and strictly monotonic (never overshoots below zero or
/// beyond adjacent sample extrema).
/// </summary>
public static class ChartCurveMath
{
    private static readonly double[] CountSteps = { 1, 2, 5, 10 };
    private static readonly double[] ByteSteps = { 1, 2, 5, 10, 20, 50, 100, 250, 500, 1024 };

    public static NiceCeiling ComputeByteCeiling(double maxBytes, double minBytes = 1024.0)
    {
        var padded = maxBytes > 0 ? Math.Max(minBytes, maxBytes * 1.12) : minBytes;

        var unit = 1024.0; // Start at 1 KiB
        while (padded > unit * 1024.0 && unit < 1024.0 * 1024.0 * 1024.0 * 1024.0)
        {
            unit *= 1024.0;
        }

        var scaled = padded / unit;
        var chosen = ByteSteps[^1];
        foreach (var step in ByteSteps)
        {
            if (scaled <= step + 1e-9)
            {
                chosen = step;
                break;
            }
        }

        var ceiling = chosen * unit;
        return new NiceCeiling(ceiling, DisplayFormatters.FormatBytes((ulong)Math.Round(ceiling)));
    }

    public static NiceCeiling ComputeCountCeiling(double maxCount, double minCount = 5.0, string suffix = "/ slot")
    {
        var padded = maxCount > 0 ? Math.Max(minCount, maxCount * 1.15) : minCount;
        var magnitude = Math.Pow(10.0, Math.Floor(Math.Log10(Math.Max(1.0, padded))));
        var normalized = padded / magnitude;
        var chosen = CountSteps[^1];
        foreach (var step in CountSteps)
        {
            if (normalized <= step + 1e-9)
            {
                chosen = step;
                break;
            }
        }

        var ceiling = Math.Max(minCount, chosen * magnitude);
        var label = string.IsNullOrWhiteSpace(suffix)
            ? $"{(long)Math.Round(ceiling)}"
            : $"{(long)Math.Round(ceiling)} {suffix}";
        return new NiceCeiling(ceiling, label);
    }

    /// <summary>
    /// Splits nullable samples into contiguous non-null runs with their original indices.
    /// </summary>
    public static IReadOnlyList<IReadOnlyList<(int Index, double Value)>> SplitRuns(IReadOnlyList<double?> samples)
    {
        ArgumentNullException.ThrowIfNull(samples);
        var runs = new List<IReadOnlyList<(int Index, double Value)>>();
        List<(int Index, double Value)>? current = null;

        for (var i = 0; i < samples.Count; i++)
        {
            if (samples[i] is { } value && !double.IsNaN(value) && !double.IsInfinity(value))
            {
                current ??= new List<(int Index, double Value)>();
                current.Add((i, value));
            }
            else if (current is not null)
            {
                runs.Add(current);
                current = null;
            }
        }

        if (current is not null)
        {
            runs.Add(current);
        }

        return runs;
    }

    /// <summary>
    /// Computes Fritsch-Carlson monotone Hermite tangents (dy/dx) for sorted X points.
    /// Flat or local extremum transitions receive zero slope so curves never overshoot.
    /// </summary>
    public static double[] ComputeMonotoneTangents(IReadOnlyList<NormalizedPoint> points)
    {
        ArgumentNullException.ThrowIfNull(points);
        var n = points.Count;
        if (n == 0)
        {
            return Array.Empty<double>();
        }

        if (n == 1)
        {
            return new[] { 0.0 };
        }

        var dx = new double[n - 1];
        var secant = new double[n - 1];
        for (var i = 0; i < n - 1; i++)
        {
            dx[i] = Math.Max(1e-9, points[i + 1].X - points[i].X);
            secant[i] = (points[i + 1].Y - points[i].Y) / dx[i];
        }

        var tangents = new double[n];
        tangents[0] = secant[0];
        tangents[n - 1] = secant[n - 2];

        for (var i = 1; i < n - 1; i++)
        {
            var prev = secant[i - 1];
            var next = secant[i];
            if (prev * next <= 0.0)
            {
                tangents[i] = 0.0;
            }
            else
            {
                var w1 = (2.0 * dx[i]) + dx[i - 1];
                var w2 = dx[i] + (2.0 * dx[i - 1]);
                tangents[i] = (w1 + w2) / ((w1 / prev) + (w2 / next));
            }
        }

        // Fritsch-Carlson monotonicity limiter (alpha^2 + beta^2 <= 9).
        for (var i = 0; i < n - 1; i++)
        {
            if (Math.Abs(secant[i]) < 1e-12)
            {
                tangents[i] = 0.0;
                tangents[i + 1] = 0.0;
                continue;
            }

            var alpha = tangents[i] / secant[i];
            var beta = tangents[i + 1] / secant[i];
            var radiusSq = (alpha * alpha) + (beta * beta);
            if (radiusSq > 9.0)
            {
                var scale = 3.0 / Math.Sqrt(radiusSq);
                tangents[i] = scale * alpha * secant[i];
                tangents[i + 1] = scale * beta * secant[i];
            }
        }

        return tangents;
    }

    /// <summary>
    /// Converts monotone Hermite segments into cubic Bezier segments ready for
    /// GPU-accelerated WinUI PathGeometry (BezierSegment).
    /// </summary>
    public static IReadOnlyList<CubicBezierSegment> BuildCubicSegments(IReadOnlyList<NormalizedPoint> points)
    {
        ArgumentNullException.ThrowIfNull(points);
        if (points.Count < 2)
        {
            return Array.Empty<CubicBezierSegment>();
        }

        var tangents = ComputeMonotoneTangents(points);
        var segments = new CubicBezierSegment[points.Count - 1];
        for (var i = 0; i < points.Count - 1; i++)
        {
            var p0 = points[i];
            var p1 = points[i + 1];
            var h = Math.Max(1e-9, p1.X - p0.X);
            var minY = Math.Min(p0.Y, p1.Y);
            var maxY = Math.Max(p0.Y, p1.Y);

            var c1Y = Math.Clamp(p0.Y + (tangents[i] * h / 3.0), minY, maxY);
            var c2Y = Math.Clamp(p1.Y - (tangents[i + 1] * h / 3.0), minY, maxY);
            var c1 = new NormalizedPoint(p0.X + (h / 3.0), c1Y);
            var c2 = new NormalizedPoint(p1.X - (h / 3.0), c2Y);
            segments[i] = new CubicBezierSegment(p0, c1, c2, p1);
        }

        return segments;
    }

    /// <summary>
    /// Evaluates the monotone cubic Hermite curve at an arbitrary normalized X in [0, 1].
    /// Used by hover crosshairs to snap the indicator dot smoothly onto the curve.
    /// </summary>
    public static double EvaluateMonotoneAt(IReadOnlyList<NormalizedPoint> points, double normalizedX)
    {
        ArgumentNullException.ThrowIfNull(points);
        if (points.Count == 0)
        {
            return 1.0;
        }

        if (points.Count == 1)
        {
            return points[0].Y;
        }

        var x = Math.Clamp(normalizedX, points[0].X, points[^1].X);
        var idx = FindSegmentIndex(points, x);
        var tangents = ComputeMonotoneTangents(points);

        var p0 = points[idx];
        var p1 = points[idx + 1];
        var h = Math.Max(1e-9, p1.X - p0.X);
        var t = Math.Clamp((x - p0.X) / h, 0.0, 1.0);
        var t2 = t * t;
        var t3 = t2 * t;

        var y = (((2.0 * t3) - (3.0 * t2) + 1.0) * p0.Y)
            + ((t3 - (2.0 * t2) + t) * h * tangents[idx])
            + (((-2.0 * t3) + (3.0 * t2)) * p1.Y)
            + ((t3 - t2) * h * tangents[idx + 1]);

        return Math.Clamp(y, Math.Min(p0.Y, p1.Y), Math.Max(p0.Y, p1.Y));
    }

    /// <summary>
    /// Formats a relative lookback timestamp across seconds, minutes, hours, and days
    /// (e.g. 0s -> "Now", 45s -> "-45s", 90s -> "-1.5m", 3600s -> "-60m", 86400s -> "-24h", 604800s -> "-7d").
    /// </summary>
    public static string FormatLookbackAgo(double secondsAgo)
    {
        if (secondsAgo <= 1.0)
        {
            return "Now";
        }

        if (secondsAgo < 60.0)
        {
            return $"-{(int)Math.Round(secondsAgo)}s";
        }

        if (secondsAgo <= 3600.0)
        {
            var minutes = secondsAgo / 60.0;
            if (minutes < 10.0)
            {
                var rounded = Math.Round(minutes, 1);
                return Math.Abs(rounded - Math.Round(rounded)) < 0.05
                    ? $"-{(int)Math.Round(rounded)}m"
                    : $"-{rounded:0.0}m";
            }

            return $"-{(int)Math.Round(minutes)}m";
        }

        if (secondsAgo <= 86400.0)
        {
            var hours = secondsAgo / 3600.0;
            if (hours < 10.0)
            {
                var rounded = Math.Round(hours, 1);
                return Math.Abs(rounded - Math.Round(rounded)) < 0.05
                    ? $"-{(int)Math.Round(rounded)}h"
                    : $"-{rounded:0.0}h";
            }

            return $"-{(int)Math.Round(hours)}h";
        }

        var days = secondsAgo / 86400.0;
        if (days < 7.0)
        {
            var rounded = Math.Round(days, 1);
            return Math.Abs(rounded - Math.Round(rounded)) < 0.05
                ? $"-{(int)Math.Round(rounded)}d"
                : $"-{rounded:0.0}d";
        }

        return $"-{(int)Math.Round(days)}d";
    }

    private static int FindSegmentIndex(IReadOnlyList<NormalizedPoint> points, double x)
    {
        var lo = 0;
        var hi = points.Count - 2;
        while (lo <= hi)
        {
            var mid = lo + ((hi - lo) / 2);
            if (x < points[mid].X)
            {
                hi = mid - 1;
            }
            else if (x > points[mid + 1].X)
            {
                lo = mid + 1;
            }
            else
            {
                return mid;
            }
        }

        return Math.Clamp(lo, 0, points.Count - 2);
    }
}
