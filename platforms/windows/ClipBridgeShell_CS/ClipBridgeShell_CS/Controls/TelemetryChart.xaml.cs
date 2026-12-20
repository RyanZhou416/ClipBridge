using System.Text;

using ClipBridgeShell_CS.Core.ViewLogic;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;

using Windows.Foundation;
using Windows.UI;

using XamlPath = Microsoft.UI.Xaml.Shapes.Path;

namespace ClipBridgeShell_CS.Controls;

/// <summary>
/// Retained, GPU-friendly multi-series telemetry chart supporting monotone cubic
/// Hermite curves, step lines, stacked/grouped bars, dual Y-axes, threshold
/// reference lines, gap-aware breaks, clickable legends, and synchronized crosshairs.
/// </summary>
public sealed partial class TelemetryChart : UserControl
{
    private const int MaxTracks = 4;

    public static readonly DependencyProperty ModelProperty =
        DependencyProperty.Register(
            nameof(Model),
            typeof(MultiSeriesChartModel),
            typeof(TelemetryChart),
            new PropertyMetadata(null, OnVisualInputChanged));

    public static readonly DependencyProperty PlotHeightProperty =
        DependencyProperty.Register(
            nameof(PlotHeight),
            typeof(double),
            typeof(TelemetryChart),
            new PropertyMetadata(112.0, OnPlotHeightChanged));

    private readonly XamlPath[] _curvePaths;
    private readonly XamlPath[] _barPaths;
    private readonly Ellipse[] _hoverDots;
    private readonly TranslateTransform[] _hoverDotTransforms;
    private readonly Button[] _legendButtons;
    private readonly Rectangle[] _legendSwatches;
    private readonly TextBlock[] _legendTexts;
    private readonly HashSet<string> _hiddenTrackIds = new(StringComparer.Ordinal);

    private MultiSeriesChartModel? _renderedModel;
    private double _renderedWidth = -1;
    private double _renderedHeight = -1;
    private double _lastLeftCeiling = 1.0;
    private double _lastRightCeiling = 1.0;
    private bool _subscribedToBus;

    public TelemetryChart()
    {
        InitializeComponent();
        _curvePaths = new[] { CurvePath0, CurvePath1, CurvePath2, CurvePath3 };
        _barPaths = new[] { BarPath0, BarPath1, BarPath2, BarPath3 };
        _hoverDots = new[] { HoverDot0, HoverDot1, HoverDot2, HoverDot3 };
        _hoverDotTransforms = new[] { HoverDotTransform0, HoverDotTransform1, HoverDotTransform2, HoverDotTransform3 };
        _legendButtons = new[] { LegendBtn0, LegendBtn1, LegendBtn2, LegendBtn3 };
        _legendSwatches = new[] { LegendSwatch0, LegendSwatch1, LegendSwatch2, LegendSwatch3 };
        _legendTexts = new[] { LegendText0, LegendText1, LegendText2, LegendText3 };
        ChartFrame.Height = PlotHeight;
        ActualThemeChanged += OnActualThemeChanged;
        Loaded += OnLoaded;
        Unloaded += OnUnloaded;
    }

    public MultiSeriesChartModel? Model
    {
        get => (MultiSeriesChartModel?)GetValue(ModelProperty);
        set => SetValue(ModelProperty, value);
    }

    public double PlotHeight
    {
        get => (double)GetValue(PlotHeightProperty);
        set => SetValue(PlotHeightProperty, value);
    }

    private static void OnVisualInputChanged(DependencyObject d, DependencyPropertyChangedEventArgs e)
    {
        if (d is TelemetryChart chart)
        {
            chart.SyncLegendChips();
            chart.UpdateVisuals(force: false);
        }
    }

    private static void OnPlotHeightChanged(DependencyObject d, DependencyPropertyChangedEventArgs e)
    {
        if (d is TelemetryChart chart && e.NewValue is double h && h > 40)
        {
            chart.ChartFrame.Height = h;
        }
    }

    private void OnLoaded(object sender, RoutedEventArgs e)
    {
        if (!_subscribedToBus)
        {
            _subscribedToBus = true;
            TelemetryCrosshairBus.Updated += OnCrosshairBusUpdated;
        }

        SyncLegendChips();
        UpdateVisuals(force: true);
    }

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        if (_subscribedToBus)
        {
            _subscribedToBus = false;
            TelemetryCrosshairBus.Updated -= OnCrosshairBusUpdated;
        }
    }

    private void OnActualThemeChanged(FrameworkElement sender, object args)
    {
        SyncLegendChips();
        UpdateVisuals(force: true);
    }

    private void OnChartFrameSizeChanged(object sender, SizeChangedEventArgs e)
    {
        PlotCanvas.Clip = new RectangleGeometry
        {
            Rect = new Rect(0, 0, Math.Max(0, e.NewSize.Width), Math.Max(0, e.NewSize.Height)),
        };
        UpdateVisuals(force: false);
    }

    private void OnLegendChipClick(object sender, RoutedEventArgs e)
    {
        var model = Model;
        if (model is null || sender is not Button btn || !int.TryParse(btn.Tag?.ToString(), out var idx))
        {
            return;
        }

        if (idx < 0 || idx >= model.Tracks.Count)
        {
            return;
        }

        var id = model.Tracks[idx].Id;
        if (_hiddenTrackIds.Contains(id))
        {
            _hiddenTrackIds.Remove(id);
        }
        else if (_hiddenTrackIds.Count < model.Tracks.Count - 1)
        {
            // Keep at least one series visible so the chart never goes blank accidentally.
            _hiddenTrackIds.Add(id);
        }

        SyncLegendChips();
        UpdateVisuals(force: true);
    }

    private void SyncLegendChips()
    {
        var model = Model;
        if (model is null || model.Tracks.Count == 0)
        {
            LegendPanel.Visibility = Visibility.Collapsed;
            return;
        }

        LegendPanel.Visibility = Visibility.Visible;
        for (var i = 0; i < MaxTracks; i++)
        {
            if (i < model.Tracks.Count)
            {
                var track = model.Tracks[i];
                var hidden = _hiddenTrackIds.Contains(track.Id);
                _legendSwatches[i].Fill = new SolidColorBrush(ResolveColorByKey(track.ColorKey));
                _legendTexts[i].Text = track.Label;
                _legendButtons[i].Opacity = hidden ? 0.35 : 1.0;
                _legendButtons[i].Visibility = Visibility.Visible;
            }
            else
            {
                _legendButtons[i].Visibility = Visibility.Collapsed;
            }
        }
    }

    private void UpdateVisuals(bool force)
    {
        var width = PlotCanvas.ActualWidth;
        var height = PlotCanvas.ActualHeight;
        if (width < 16 || height < 16)
        {
            return;
        }

        var sizeChanged = Math.Abs(width - _renderedWidth) > 0.5 || Math.Abs(height - _renderedHeight) > 0.5;
        var model = Model;
        if (!force && !sizeChanged && ReferenceEquals(model, _renderedModel))
        {
            return;
        }

        if (sizeChanged || force)
        {
            PositionGridLines(width, height);
            HoverCrosshair.Y2 = height;
        }

        _renderedWidth = width;
        _renderedHeight = height;
        _renderedModel = model;

        if (model is null || model.Tracks.Count == 0)
        {
            for (var i = 0; i < MaxTracks; i++)
            {
                _curvePaths[i].Data = null;
                _barPaths[i].Data = null;
            }

            AreaPath0.Data = null;
            LeftCeilingText.Text = string.Empty;
            RightCeilingText.Text = string.Empty;
            StatsFooterText.Visibility = Visibility.Collapsed;
            return;
        }

        RenderTracks(model, width, height);
    }

    private void PositionGridLines(double width, double height)
    {
        SetLine(HGrid1, 0, Math.Round(height * 0.25), width, Math.Round(height * 0.25));
        SetLine(HGrid2, 0, Math.Round(height * 0.50), width, Math.Round(height * 0.50));
        SetLine(HGrid3, 0, Math.Round(height * 0.75), width, Math.Round(height * 0.75));
        SetLine(VGrid1, Math.Round(width * 0.25), 0, Math.Round(width * 0.25), height);
        SetLine(VGrid2, Math.Round(width * 0.50), 0, Math.Round(width * 0.50), height);
        SetLine(VGrid3, Math.Round(width * 0.75), 0, Math.Round(width * 0.75), height);
    }

    private static void SetLine(Line line, double x1, double y1, double x2, double y2)
    {
        line.X1 = x1;
        line.Y1 = y1;
        line.X2 = x2;
        line.Y2 = y2;
    }

    private void OnPlotPointerMoved(object sender, PointerRoutedEventArgs e)
    {
        var model = Model;
        var width = PlotCanvas.ActualWidth;
        if (model is null || width < 16)
        {
            return;
        }

        var normX = Math.Clamp(e.GetCurrentPoint(PlotCanvas).Position.X / width, 0.0, 1.0);
        ApplyCrosshair(normX, showTooltip: true);
        TelemetryCrosshairBus.Publish(model.SyncGroup, normX, this);
    }

    private void OnPlotPointerExited(object sender, PointerRoutedEventArgs e)
    {
        ClearCrosshair();
        TelemetryCrosshairBus.Publish(Model?.SyncGroup, null, this);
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

    private Color ResolveColorByKey(string key)
    {
        if (!string.IsNullOrWhiteSpace(key)
            && Application.Current?.Resources.TryGetValue(key, out var res) == true
            && res is SolidColorBrush solid)
        {
            return solid.Color;
        }

        return ActualTheme == ElementTheme.Light
            ? Color.FromArgb(255, 0, 103, 192)
            : Color.FromArgb(255, 75, 163, 245);
    }
}
