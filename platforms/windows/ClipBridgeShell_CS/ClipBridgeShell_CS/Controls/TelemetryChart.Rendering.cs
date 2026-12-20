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
        _dampedLeftCeiling = SmoothCeiling(_dampedLeftCeiling, leftCeiling.Value);
        _lastLeftCeiling = _dampedLeftCeiling;
        if (rightCeiling is { } rcVal)
        {
            _dampedRightCeiling = SmoothCeiling(_dampedRightCeiling, rcVal.Value);
            _lastRightCeiling = _dampedRightCeiling;
        }
        else
        {
            _dampedRightCeiling = 0;
            _lastRightCeiling = _lastLeftCeiling;
        }

        LeftCeilingText.Text = ChartCurveMath.FormatUnitValue(_lastLeftCeiling, model.LeftUnit);
        RightCeilingText.Text = rightCeiling is not null && model.RightUnit is { } rUnit
            ? $"{ChartCurveMath.FormatUnitValue(_lastRightCeiling, rUnit)} (R)"
            : string.Empty;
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
        RenderEventMarkers(model, width, height);
        UpdateSelectionBand(width, height);
        UpdateStatsFooter(model);
    }

    private static double SmoothCeiling(double previous, double target)
    {
        if (previous <= 0 || target >= previous)
        {
            return target;
        }

        var damped = (previous * 0.72) + (target * 0.28);
        return Math.Abs(damped - target) < target * 0.03 ? target : damped;
    }

    private void RenderEventMarkers(MultiSeriesChartModel model, double width, double height)
    {
        for (var i = 0; i < _eventPins.Length; i++)
        {
            _eventPins[i].Visibility = Visibility.Collapsed;
            _eventDots[i].Visibility = Visibility.Collapsed;
        }

        if (model.EventMarkers is not { Count: > 0 } markers)
        {
            return;
        }

        for (var i = 0; i < Math.Min(_eventPins.Length, markers.Count); i++)
        {
            var m = markers[i];
            var x = Math.Clamp(m.NormalizedX * width, 4, Math.Max(4, width - 4));
            var brushKey = m.Severity switch
            {
                ChartReferenceSeverity.Danger => "ChartDangerAccentBrush",
                ChartReferenceSeverity.Warning => "ChartWarningAccentBrush",
                _ => "ChartCacheAccentBrush",
            };
            var brush = new SolidColorBrush(ResolveColorByKey(brushKey));
            _eventPins[i].X1 = x;
            _eventPins[i].X2 = x;
            _eventPins[i].Y2 = height - 4;
            _eventPins[i].Stroke = brush;
            _eventPins[i].Visibility = Visibility.Visible;
            _eventDots[i].Fill = brush;
            _eventDotTransforms[i].X = x - 3;
            _eventDotTransforms[i].Y = 2;
            _eventDots[i].Visibility = Visibility.Visible;
        }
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

        ChartSeriesStats s;
        var prefix = string.Empty;
        if (HasActiveSelection && primary.RawValues.Count >= 2)
        {
            var sIdx = Math.Clamp((int)Math.Floor(_selectionStartNormX!.Value * (primary.RawValues.Count - 1)), 0, primary.RawValues.Count - 1);
            var eIdx = Math.Clamp((int)Math.Ceiling(_selectionEndNormX!.Value * (primary.RawValues.Count - 1)), sIdx, primary.RawValues.Count - 1);
            var slice = new List<double?>(eIdx - sIdx + 1);
            for (var i = sIdx; i <= eIdx; i++)
            {
                slice.Add(primary.RawValues[i]);
            }

            s = ChartCurveMath.ComputeStats(slice);
            var fromAgo = ChartCurveMath.FormatLookbackAgo((1.0 - _selectionStartNormX.Value) * (model.WindowMs / 1000.0));
            var toAgo = ChartCurveMath.FormatLookbackAgo((1.0 - _selectionEndNormX.Value) * (model.WindowMs / 1000.0));
            prefix = $"[{fromAgo}..{toAgo}] ";
        }
        else
        {
            s = primary.Stats;
        }

        var sb = new StringBuilder();
        sb.Append(prefix).Append("Avg ").Append(ChartCurveMath.FormatUnitValue(s.Avg, primary.ValueKind));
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
}
