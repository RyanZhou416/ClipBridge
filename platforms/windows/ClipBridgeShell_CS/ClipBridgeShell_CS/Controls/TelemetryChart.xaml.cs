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
    private readonly Line[] _eventPins;
    private readonly Ellipse[] _eventDots;
    private readonly TranslateTransform[] _eventDotTransforms;
    private readonly HashSet<string> _hiddenTrackIds = new(StringComparer.Ordinal);

    private MultiSeriesChartModel? _renderedModel;
    private double _renderedWidth = -1;
    private double _renderedHeight = -1;
    private double _lastLeftCeiling = 1.0;
    private double _lastRightCeiling = 1.0;
    private double _dampedLeftCeiling;
    private double _dampedRightCeiling;
    private bool _isPointerHovering;
    private bool _isBrushing;
    private double _brushAnchorX;
    private double? _selectionStartNormX;
    private double? _selectionEndNormX;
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
        _eventPins = new[] { EventPin0, EventPin1, EventPin2, EventPin3 };
        _eventDots = new[] { EventDot0, EventDot1, EventDot2, EventDot3 };
        _eventDotTransforms = new[] { EventDotTransform0, EventDotTransform1, EventDotTransform2, EventDotTransform3 };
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
            if (!chart._isPointerHovering && !chart.HasActiveSelection)
            {
                chart.UpdateVisuals(force: false);
            }
        }
    }

    private bool HasActiveSelection =>
        _selectionStartNormX is { } s && _selectionEndNormX is { } e && Math.Abs(e - s) >= 0.015;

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
