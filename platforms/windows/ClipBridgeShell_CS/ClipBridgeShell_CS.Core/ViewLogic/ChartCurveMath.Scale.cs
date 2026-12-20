using System.Globalization;

namespace ClipBridgeShell_CS.Core.ViewLogic;

public static partial class ChartCurveMath
{
    private static readonly double[] CountSteps = { 1, 2, 5, 10 };
    private static readonly double[] ByteSteps = { 1, 2, 5, 10, 20, 50, 100, 250, 500, 1024 };

    public static NiceCeiling ComputeNiceCeiling(double maxValue, ChartValueKind kind, double minCeiling = 0) => kind switch
    {
        ChartValueKind.Bytes => ComputeByteCeiling(maxValue, minCeiling > 0 ? minCeiling : 1024.0),
        ChartValueKind.BytesPerSec => ComputeRateCeiling(maxValue, minCeiling > 0 ? minCeiling : 1024.0),
        ChartValueKind.Percent => ComputePercentCeiling(maxValue, minCeiling > 0 ? minCeiling : 10.0),
        ChartValueKind.Milliseconds => ComputeMillisecondCeiling(maxValue, minCeiling > 0 ? minCeiling : 10.0),
        ChartValueKind.Objects => ComputeCountCeiling(maxValue, minCeiling > 0 ? minCeiling : 100.0, suffix: string.Empty),
        _ => ComputeCountCeiling(maxValue, minCeiling > 0 ? minCeiling : 5.0, suffix: "/ slot"),
    };

    public static string FormatUnitValue(double rawValue, ChartValueKind kind)
    {
        var clamped = Math.Max(0.0, double.IsFinite(rawValue) ? rawValue : 0.0);
        return kind switch
        {
            ChartValueKind.Bytes => DisplayFormatters.FormatBytes((ulong)Math.Round(clamped)),
            ChartValueKind.BytesPerSec => $"{DisplayFormatters.FormatBytes((ulong)Math.Round(clamped))}/s",
            ChartValueKind.Percent => string.Create(CultureInfo.InvariantCulture, $"{clamped:0.#}%"),
            ChartValueKind.Milliseconds => clamped >= 1000.0
                ? string.Create(CultureInfo.InvariantCulture, $"{clamped / 1000.0:0.##}s")
                : string.Create(CultureInfo.InvariantCulture, $"{clamped:0.#} ms"),
            ChartValueKind.Objects => string.Create(CultureInfo.InvariantCulture, $"{(long)Math.Round(clamped)}"),
            _ => $"{(long)Math.Round(clamped)} / slot",
        };
    }

    public static ChartSeriesStats ComputeStats(IReadOnlyList<double?> values)
    {
        ArgumentNullException.ThrowIfNull(values);
        var valid = new List<double>(values.Count);
        double latest = 0;
        foreach (var v in values)
        {
            if (v is { } d && double.IsFinite(d))
            {
                valid.Add(d);
                latest = d;
            }
        }

        if (valid.Count == 0)
        {
            return new ChartSeriesStats(0, 0, 0, 0, 0, 0, null, 0);
        }

        double sum = 0;
        foreach (var d in valid)
        {
            sum += d;
        }

        var avg = sum / valid.Count;
        double? deltaPct = null;
        if (valid.Count >= 4)
        {
            var half = valid.Count / 2;
            double firstSum = 0;
            double secondSum = 0;
            for (var i = 0; i < half; i++)
            {
                firstSum += valid[i];
            }

            for (var i = half; i < valid.Count; i++)
            {
                secondSum += valid[i];
            }

            var firstAvg = firstSum / half;
            var secondAvg = secondSum / (valid.Count - half);
            if (Math.Abs(firstAvg) > 1e-6)
            {
                deltaPct = Math.Round(((secondAvg - firstAvg) / Math.Abs(firstAvg)) * 100.0, 1);
            }
        }

        valid.Sort();
        return new ChartSeriesStats(
            Min: valid[0],
            Avg: avg,
            P50: PercentileSorted(valid, 0.50),
            P95: PercentileSorted(valid, 0.95),
            Max: valid[^1],
            Latest: latest,
            DeltaPercent: deltaPct,
            ValidSampleCount: valid.Count);
    }

    public static NiceCeiling ComputeByteCeiling(double maxBytes, double minBytes = 1024.0)
    {
        var padded = maxBytes > 0 ? Math.Max(minBytes, maxBytes * 1.12) : minBytes;

        var unit = 1024.0;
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

    private static NiceCeiling ComputeRateCeiling(double maxBytesPerSec, double minBytesPerSec)
    {
        var c = ComputeByteCeiling(maxBytesPerSec, minBytesPerSec);
        return new NiceCeiling(c.Value, $"{c.Label}/s");
    }

    private static NiceCeiling ComputePercentCeiling(double maxPercent, double minPercent)
    {
        var padded = maxPercent > 0 ? Math.Max(minPercent, maxPercent * 1.15) : minPercent;
        var steps = new[] { 10.0, 20.0, 25.0, 50.0, 75.0, 100.0 };
        foreach (var s in steps)
        {
            if (padded <= s + 1e-9)
            {
                return new NiceCeiling(s, $"{(int)s}%");
            }
        }

        return new NiceCeiling(100.0, "100%");
    }

    private static NiceCeiling ComputeMillisecondCeiling(double maxMs, double minMs)
    {
        var c = ComputeCountCeiling(maxMs, minMs, suffix: string.Empty);
        var label = c.Value >= 1000.0
            ? string.Create(CultureInfo.InvariantCulture, $"{c.Value / 1000.0:0.#}s")
            : $"{(long)Math.Round(c.Value)} ms";
        return new NiceCeiling(c.Value, label);
    }

    private static double PercentileSorted(List<double> sorted, double p)
    {
        if (sorted.Count == 1)
        {
            return sorted[0];
        }

        var pos = Math.Clamp(p, 0.0, 1.0) * (sorted.Count - 1);
        var lo = (int)Math.Floor(pos);
        var hi = Math.Min(sorted.Count - 1, lo + 1);
        var frac = pos - lo;
        return sorted[lo] + ((sorted[hi] - sorted[lo]) * frac);
    }
}
