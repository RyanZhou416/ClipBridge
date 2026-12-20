using System.Globalization;
using System.Text;

using ClipBridgeShell_CS.Core.ViewLogic;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;

using Windows.Foundation;
using Windows.UI;

namespace ClipBridgeShell_CS.Controls;

public sealed partial class TelemetryChart
{
    private void RenderTracks(MultiSeriesChartModel model, double width, double height)
    {
        var tracks = model.Tracks;
        var trackCount = Math.Min(MaxTracks, tracks.Count);
        var (leftCeiling, rightCeiling) = ComputeEffectiveCeilings(model);
        _lastLeftCeiling = leftCeiling.Value;
        _lastRightCeiling = rightCeiling?.Value ?? leftCeiling.Value;

        LeftCeilingText.Text = leftCeiling.Label;
        RightCeilingText.Text = rightCeiling is { } rc ? $"{rc.Label} (R)" : string.Empty;
        WindowStartText.Text = ChartCurveMath.FormatLookbackAgo(model.WindowMs / 1000.0);

        // Clear unused slots
        for (var i = 0; i < MaxTracks; i++)
        {
            _curvePaths[i].Data = null;
            _barPaths[i].Data = null;
        }

        AreaPath0.Data = null;

        // Stacked bar accumulator per slot (left axis)
        double[]? stackedBase = null;
        var hasStacked = false;
        for (var i = 0; i < trackCount; i++)
        {
            if (!_hiddenTrackIds.Contains(tracks[i].Id) && tracks[i].RenderMode == ChartSeriesRenderMode.StackedBar)
            {
                hasStacked = true;
                break;
            }
        }

        if (hasStacked && trackCount > 0)
        {
            var maxLen = 0;
            for (var i = 0; i < trackCount; i++)
            {
                maxLen = Math.Max(maxLen, tracks[i].RawValues.Count);
            }

            stackedBase = new double[maxLen];
        }

        var areaFilled = false;
        for (var i = 0; i < trackCount; i++)
        {
            var track = tracks[i];
            var color = ResolveColorByKey(track.ColorKey);
            var brush = new SolidColorBrush(color);
            _hoverDots[i].Fill = brush;

            if (_hiddenTrackIds.Contains(track.Id) || track.RawValues.Count == 0)
            {
                continue;
            }

            var ceiling = track.Axis == ChartAxisSide.Right ? _lastRightCeiling : _lastLeftCeiling;
            if (track.RenderMode == ChartSeriesRenderMode.StackedBar && stackedBase is not null)
            {
                _barPaths[i].Fill = new SolidColorBrush(Color.FromArgb(204, color.R, color.G, color.B));
                _barPaths[i].Data = BuildStackedBarGeometry(track.RawValues, stackedBase, ceiling, width, height);
                continue;
            }

            if (track.RenderMode == ChartSeriesRenderMode.GroupedBar)
            {
                _barPaths[i].Fill = new SolidColorBrush(Color.FromArgb(140, color.R, color.G, color.B));
                _barPaths[i].Data = BuildGroupedBarGeometry(track.RawValues, ceiling, width, height);
                continue;
            }

            _curvePaths[i].Stroke = brush;
            _curvePaths[i].StrokeDashArray = track.RenderMode == ChartSeriesRenderMode.DashedLine
                ? new DoubleCollection { 4, 3 }
                : null;

            var (curveGeo, areaGeo) = BuildCurveGeometry(
                track.RawValues,
                ceiling,
                width,
                height,
                isStep: track.RenderMode == ChartSeriesRenderMode.StepLine,
                buildArea: !areaFilled && track.RenderMode == ChartSeriesRenderMode.SmoothArea);

            _curvePaths[i].Data = curveGeo;
            if (areaGeo is not null && !areaFilled)
            {
                areaFilled = true;
                AreaStopTop0.Color = Color.FromArgb(72, color.R, color.G, color.B);
                AreaStopBottom0.Color = Color.FromArgb(4, color.R, color.G, color.B);
                AreaPath0.Data = areaGeo;
            }
        }

        RenderReferenceLines(model, width, height);
        UpdateStatsFooter(model);
    }

    private (NiceCeiling Left, NiceCeiling? Right) ComputeEffectiveCeilings(MultiSeriesChartModel model)
    {
        double leftMax = 0;
        double rightMax = 0;
        var hasRight = model.RightUnit is not null;
        var stackedSum = Array.Empty<double>();

        foreach (var track in model.Tracks)
        {
            if (_hiddenTrackIds.Contains(track.Id))
            {
                continue;
            }

            if (track.RenderMode == ChartSeriesRenderMode.StackedBar && track.Axis == ChartAxisSide.Left)
            {
                if (stackedSum.Length < track.RawValues.Count)
                {
                    Array.Resize(ref stackedSum, track.RawValues.Count);
                }

                for (var i = 0; i < track.RawValues.Count; i++)
                {
                    if (track.RawValues[i] is { } v && double.IsFinite(v) && v > 0)
                    {
                        stackedSum[i] += v;
                    }
                }
            }
            else
            {
                if (track.Axis == ChartAxisSide.Right)
                {
                    rightMax = Math.Max(rightMax, track.Stats.Max);
                }
                else
                {
                    leftMax = Math.Max(leftMax, track.Stats.Max);
                }
            }
        }

        for (var i = 0; i < stackedSum.Length; i++)
        {
            leftMax = Math.Max(leftMax, stackedSum[i]);
        }

        foreach (var r in model.ReferenceLines)
        {
            if (r.Axis == ChartAxisSide.Right)
            {
                rightMax = Math.Max(rightMax, r.Value);
            }
            else
            {
                leftMax = Math.Max(leftMax, r.Value);
            }
        }

        var left = ChartCurveMath.ComputeNiceCeiling(leftMax, model.LeftUnit, model.LeftMinCeiling);
        NiceCeiling? right = hasRight
            ? ChartCurveMath.ComputeNiceCeiling(rightMax, model.RightUnit!.Value, model.RightMinCeiling ?? 0)
            : null;
        return (left, right);
    }

    private void RenderReferenceLines(MultiSeriesChartModel model, double width, double height)
    {
        RefLine0.Visibility = Visibility.Collapsed;
        RefLine1.Visibility = Visibility.Collapsed;
        RefLabelPill0.Visibility = Visibility.Collapsed;

        var lines = new[] { RefLine0, RefLine1 };
        for (var i = 0; i < Math.Min(lines.Length, model.ReferenceLines.Count); i++)
        {
            var r = model.ReferenceLines[i];
            var ceiling = r.Axis == ChartAxisSide.Right ? _lastRightCeiling : _lastLeftCeiling;
            if (ceiling <= 0 || r.Value <= 0)
            {
                continue;
            }

            var yNorm = ChartCurveMath.ProjectY(r.Value, ceiling);
            var yPx = Math.Clamp(yNorm * height, 4, height - 4);
            var brushKey = r.Severity switch
            {
                ChartReferenceSeverity.Danger => "ChartDangerAccentBrush",
                ChartReferenceSeverity.Warning => "ChartWarningAccentBrush",
                _ => "ChartSecondaryStrokeBrush",
            };
            var brush = new SolidColorBrush(ResolveColorByKey(brushKey));
            lines[i].X1 = 0;
            lines[i].X2 = width;
            lines[i].Y1 = yPx;
            lines[i].Y2 = yPx;
            lines[i].Stroke = brush;
            lines[i].Visibility = Visibility.Visible;

            if (i == 0 && !string.IsNullOrWhiteSpace(r.Label))
            {
                RefLabelText0.Text = r.Label;
                RefLabelText0.Foreground = brush;
                RefLabelTransform0.X = -6;
                RefLabelTransform0.Y = Math.Clamp(yPx - 16, 16, Math.Max(16, height - 22));
                RefLabelPill0.Visibility = Visibility.Visible;
            }
        }
    }

    private void UpdateStatsFooter(MultiSeriesChartModel model)
    {
        ChartSeriesTrack? primary = null;
        foreach (var t in model.Tracks)
        {
            if (!_hiddenTrackIds.Contains(t.Id))
            {
                primary = t;
                break;
            }
        }

        if (primary is null || primary.Stats.ValidSampleCount == 0)
        {
            StatsFooterText.Visibility = Visibility.Collapsed;
            return;
        }

        var s = primary.Stats;
        var sb = new StringBuilder();
        sb.Append("Avg ").Append(ChartCurveMath.FormatUnitValue(s.Avg, primary.ValueKind));
        sb.Append(" · P95 ").Append(ChartCurveMath.FormatUnitValue(s.P95, primary.ValueKind));
        sb.Append(" · Max ").Append(ChartCurveMath.FormatUnitValue(s.Max, primary.ValueKind));
        if (s.DeltaPercent is { } delta)
        {
            var sign = delta >= 0 ? "+" : string.Empty;
            sb.Append(string.Create(CultureInfo.InvariantCulture, $" · {sign}{delta:0.#}%"));
        }

        StatsFooterText.Text = sb.ToString();
        StatsFooterText.Visibility = Visibility.Visible;
    }

    private static (PathGeometry? Curve, PathGeometry? Area) BuildCurveGeometry(
        IReadOnlyList<double?> values,
        double ceiling,
        double width,
        double height,
        bool isStep,
        bool buildArea)
    {
        if (values.Count < 2)
        {
            return (null, null);
        }

        var runs = ChartCurveMath.SplitRuns(values);
        if (runs.Count == 0)
        {
            return (null, null);
        }

        var denom = (double)(values.Count - 1);
        var curveGeo = new PathGeometry();
        var areaGeo = buildArea ? new PathGeometry() : null;

        Point Map(NormalizedPoint pt) => new(
            Math.Clamp(pt.X * width, 0, width),
            Math.Clamp(pt.Y * height, 3, height - 3));

        foreach (var run in runs)
        {
            if (run.Count < 2)
            {
                continue;
            }

            var pts = new NormalizedPoint[run.Count];
            for (var i = 0; i < run.Count; i++)
            {
                pts[i] = new NormalizedPoint(run[i].Index / denom, ChartCurveMath.ProjectY(run[i].Value, ceiling));
            }

            var first = Map(pts[0]);
            var curveFig = new PathFigure { StartPoint = first, IsClosed = false, IsFilled = false };
            PathFigure? areaFig = areaGeo is not null
                ? new PathFigure { StartPoint = new Point(first.X, height), IsClosed = true, IsFilled = true }
                : null;
            areaFig?.Segments.Add(new LineSegment { Point = first });

            Point last = first;
            if (isStep)
            {
                for (var i = 1; i < pts.Length; i++)
                {
                    var next = Map(pts[i]);
                    var corner = new Point(next.X, last.Y);
                    curveFig.Segments.Add(new LineSegment { Point = corner });
                    curveFig.Segments.Add(new LineSegment { Point = next });
                    areaFig?.Segments.Add(new LineSegment { Point = corner });
                    areaFig?.Segments.Add(new LineSegment { Point = next });
                    last = next;
                }
            }
            else
            {
                foreach (var seg in ChartCurveMath.BuildCubicSegments(pts))
                {
                    var c1 = Map(seg.Control1);
                    var c2 = Map(seg.Control2);
                    var end = Map(seg.End);
                    curveFig.Segments.Add(new BezierSegment { Point1 = c1, Point2 = c2, Point3 = end });
                    areaFig?.Segments.Add(new BezierSegment { Point1 = c1, Point2 = c2, Point3 = end });
                    last = end;
                }
            }

            curveGeo.Figures.Add(curveFig);
            if (areaFig is not null)
            {
                areaFig.Segments.Add(new LineSegment { Point = new Point(last.X, height) });
                areaGeo!.Figures.Add(areaFig);
            }
        }

        return (curveGeo.Figures.Count > 0 ? curveGeo : null, areaGeo is { Figures.Count: > 0 } ? areaGeo : null);
    }

    private static PathGeometry? BuildStackedBarGeometry(
        IReadOnlyList<double?> values,
        double[] stackedBase,
        double ceiling,
        double width,
        double height)
    {
        var n = values.Count;
        if (n == 0 || ceiling <= 0)
        {
            return null;
        }

        var geo = new PathGeometry();
        var slotWidth = width / n;
        var barWidth = Math.Max(2.0, slotWidth * 0.62);
        var baselineY = height * 0.90;

        for (var i = 0; i < n; i++)
        {
            var v = values[i] ?? 0.0;
            if (v <= 0 || !double.IsFinite(v))
            {
                continue;
            }

            var low = stackedBase[i];
            var high = low + v;
            stackedBase[i] = high;

            var yBottom = Math.Clamp(ChartCurveMath.ProjectY(low, ceiling) * height, 3, baselineY);
            var yTop = Math.Clamp(ChartCurveMath.ProjectY(high, ceiling) * height, 3, baselineY);
            if (yBottom - yTop < 1.0)
            {
                yTop = Math.Max(3, yBottom - 1.5);
            }

            var xLeft = (i * slotWidth) + ((slotWidth - barWidth) * 0.5);
            AddBarRect(geo, xLeft, yTop, barWidth, yBottom - yTop);
        }

        return geo.Figures.Count > 0 ? geo : null;
    }

    private static PathGeometry? BuildGroupedBarGeometry(
        IReadOnlyList<double?> values,
        double ceiling,
        double width,
        double height)
    {
        var n = values.Count;
        if (n == 0 || ceiling <= 0)
        {
            return null;
        }

        var geo = new PathGeometry();
        var slotWidth = width / n;
        var barWidth = Math.Max(2.0, Math.Min(10.0, slotWidth * 0.45));
        var baselineY = height * 0.90;

        for (var i = 0; i < n; i++)
        {
            var v = values[i] ?? 0.0;
            if (v <= 0 || !double.IsFinite(v))
            {
                continue;
            }

            var yTop = Math.Clamp(ChartCurveMath.ProjectY(v, ceiling) * height, 3, baselineY - 1.5);
            var xLeft = (i * slotWidth) + ((slotWidth - barWidth) * 0.5);
            AddBarRect(geo, xLeft, yTop, barWidth, baselineY - yTop);
        }

        return geo.Figures.Count > 0 ? geo : null;
    }

    private static void AddBarRect(PathGeometry geo, double x, double y, double w, double h)
    {
        var fig = new PathFigure { StartPoint = new Point(x, y + h), IsClosed = true, IsFilled = true };
        fig.Segments.Add(new LineSegment { Point = new Point(x, y) });
        fig.Segments.Add(new LineSegment { Point = new Point(x + w, y) });
        fig.Segments.Add(new LineSegment { Point = new Point(x + w, y + h) });
        geo.Figures.Add(fig);
    }
}
