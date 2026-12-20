using System.Text;

using ClipBridgeShell_CS.Core.ViewLogic;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;

namespace ClipBridgeShell_CS.Controls;

public sealed partial class TelemetryChart
{
    private void OnPlotPointerMoved(object sender, PointerRoutedEventArgs e)
    {
        var model = Model;
        var width = PlotCanvas.ActualWidth;
        if (model is null || width < 16)
        {
            return;
        }

        _isPointerHovering = true;
        var normX = Math.Clamp(e.GetCurrentPoint(PlotCanvas).Position.X / width, 0.0, 1.0);
        if (_isBrushing)
        {
            _selectionStartNormX = Math.Min(_brushAnchorX, normX);
            _selectionEndNormX = Math.Max(_brushAnchorX, normX);
            UpdateSelectionBand(width, PlotCanvas.ActualHeight);
            UpdateStatsFooter(model);
        }

        ApplyCrosshair(normX, showTooltip: true);
        TelemetryCrosshairBus.Publish(model.SyncGroup, normX, this);
    }

    private void OnPlotPointerPressed(object sender, PointerRoutedEventArgs e)
    {
        var width = PlotCanvas.ActualWidth;
        if (Model is null || width < 16)
        {
            return;
        }

        var pt = e.GetCurrentPoint(PlotCanvas);
        if (!pt.Properties.IsLeftButtonPressed)
        {
            return;
        }

        _isBrushing = true;
        _brushAnchorX = Math.Clamp(pt.Position.X / width, 0.0, 1.0);
        _selectionStartNormX = _brushAnchorX;
        _selectionEndNormX = _brushAnchorX;
        PlotCanvas.CapturePointer(e.Pointer);
        UpdateSelectionBand(width, PlotCanvas.ActualHeight);
    }

    private void OnPlotPointerReleased(object sender, PointerRoutedEventArgs e)
    {
        if (!_isBrushing)
        {
            return;
        }

        _isBrushing = false;
        PlotCanvas.ReleasePointerCapture(e.Pointer);
        if (!HasActiveSelection)
        {
            ClearSelection();
        }
        else if (Model is { } model)
        {
            UpdateStatsFooter(model);
        }
    }

    private void OnPlotPointerCaptureLost(object sender, PointerRoutedEventArgs e)
    {
        _isBrushing = false;
    }

    private void OnPlotDoubleTapped(object sender, DoubleTappedRoutedEventArgs e) => ClearSelection();

    private void OnPlotPointerExited(object sender, PointerRoutedEventArgs e)
    {
        _isPointerHovering = false;
        ClearCrosshair();
        TelemetryCrosshairBus.Publish(Model?.SyncGroup, null, this);
        if (!HasActiveSelection)
        {
            UpdateVisuals(force: false);
        }
    }

    private void ClearSelection()
    {
        _selectionStartNormX = null;
        _selectionEndNormX = null;
        SelectionBand.Visibility = Visibility.Collapsed;
        if (Model is { } model)
        {
            UpdateStatsFooter(model);
        }

        UpdateVisuals(force: false);
    }

    private void UpdateSelectionBand(double width, double height)
    {
        if (!HasActiveSelection || width < 16 || height < 16)
        {
            SelectionBand.Visibility = Visibility.Collapsed;
            return;
        }

        var x0 = _selectionStartNormX!.Value * width;
        var x1 = _selectionEndNormX!.Value * width;
        Canvas.SetLeft(SelectionBand, x0);
        Canvas.SetTop(SelectionBand, 0);
        SelectionBand.Width = Math.Max(2, x1 - x0);
        SelectionBand.Height = height;
        SelectionBand.Visibility = Visibility.Visible;
    }

    private void OnCrosshairBusUpdated(object? sender, CrosshairSyncEvent evt)
    {
        if (ReferenceEquals(evt.Source, this) || Model is not { } model)
        {
            return;
        }

        if (!string.Equals(evt.SyncGroup, model.SyncGroup, StringComparison.Ordinal))
        {
            return;
        }

        if (evt.NormalizedX is { } nx)
        {
            ApplyCrosshair(nx, showTooltip: false);
        }
        else
        {
            ClearCrosshair();
        }
    }

    private void ApplyCrosshair(double normX, bool showTooltip)
    {
        var model = Model;
        var width = PlotCanvas.ActualWidth;
        var height = PlotCanvas.ActualHeight;
        if (model is null || model.Tracks.Count == 0 || width < 16 || height < 16)
        {
            return;
        }

        var xPx = normX * width;
        HoverCrosshairTransform.X = xPx;
        HoverCrosshair.Visibility = Visibility.Visible;

        var sb = showTooltip ? new StringBuilder() : null;
        if (sb is not null)
        {
            var agoSec = (1.0 - normX) * (model.WindowMs / 1000.0);
            sb.Append(ChartCurveMath.FormatLookbackAgo(agoSec));
        }

        var count = Math.Min(MaxTracks, model.Tracks.Count);
        for (var i = 0; i < MaxTracks; i++)
        {
            if (i >= count || _hiddenTrackIds.Contains(model.Tracks[i].Id))
            {
                _hoverDots[i].Visibility = Visibility.Collapsed;
                continue;
            }

            var track = model.Tracks[i];
            var ceiling = track.Axis == ChartAxisSide.Right ? _lastRightCeiling : _lastLeftCeiling;
            var sampleVal = SampleAt(track.RawValues, normX);
            if (sampleVal is null)
            {
                _hoverDots[i].Visibility = Visibility.Collapsed;
                continue;
            }

            if (track.RenderMode != ChartSeriesRenderMode.StackedBar && track.RenderMode != ChartSeriesRenderMode.GroupedBar)
            {
                var normY = ChartCurveMath.EvaluateGapAwareAt(track.RawValues, ceiling, normX);
                if (normY is { } ny)
                {
                    var yPx = Math.Clamp(ny * height, 3, height - 3);
                    var half = _hoverDots[i].Width * 0.5;
                    _hoverDotTransforms[i].X = Math.Clamp(xPx - half, 0, Math.Max(0, width - _hoverDots[i].Width));
                    _hoverDotTransforms[i].Y = Math.Clamp(yPx - half, 0, Math.Max(0, height - _hoverDots[i].Height));
                    _hoverDots[i].Visibility = Visibility.Visible;
                }
                else
                {
                    _hoverDots[i].Visibility = Visibility.Collapsed;
                }
            }
            else
            {
                _hoverDots[i].Visibility = Visibility.Collapsed;
            }

            if (sb is not null)
            {
                sb.AppendLine();
                sb.Append(track.Label).Append(": ").Append(ChartCurveMath.FormatUnitValue(sampleVal.Value, track.ValueKind));
            }
        }

        if (showTooltip && sb is not null)
        {
            HoverReadoutText.Text = sb.ToString();
            HoverReadoutPill.Visibility = Visibility.Visible;
            var pillW = HoverReadoutPill.ActualWidth > 0 ? HoverReadoutPill.ActualWidth : 124;
            HoverPillTransform.X = xPx + 10 + pillW <= width - 4
                ? xPx + 10
                : Math.Max(4, xPx - pillW - 10);
            HoverPillTransform.Y = 4;
        }
        else
        {
            HoverReadoutPill.Visibility = Visibility.Collapsed;
        }
    }

    private void ClearCrosshair()
    {
        HoverCrosshair.Visibility = Visibility.Collapsed;
        HoverReadoutPill.Visibility = Visibility.Collapsed;
        for (var i = 0; i < MaxTracks; i++)
        {
            _hoverDots[i].Visibility = Visibility.Collapsed;
        }
    }

    private static double? SampleAt(IReadOnlyList<double?> values, double normX)
    {
        if (values.Count == 0)
        {
            return null;
        }

        if (values.Count == 1)
        {
            return values[0];
        }

        var idx = Math.Clamp((int)Math.Round(normX * (values.Count - 1)), 0, values.Count - 1);
        return values[idx];
    }
}
