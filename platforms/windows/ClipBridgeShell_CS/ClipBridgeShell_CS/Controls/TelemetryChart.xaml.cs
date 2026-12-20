using ClipBridgeShell_CS.Core.ViewLogic;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;

using Windows.Foundation;
using Windows.UI;

namespace ClipBridgeShell_CS.Controls;

/// <summary>
/// Retained, GPU-friendly telemetry chart control built with monotone cubic
/// Hermite Bezier curves, tidy scale ceilings, in-frame captions, and zero-layout
/// pointer hover crosshair/readout.
/// </summary>
public sealed partial class TelemetryChart : UserControl
{
    public static readonly DependencyProperty SeriesProperty =
        DependencyProperty.Register(
            nameof(Series),
            typeof(ChartSeriesSnapshot),
            typeof(TelemetryChart),
            new PropertyMetadata(null, OnVisualInputChanged));

    public static readonly DependencyProperty SeriesBrushProperty =
        DependencyProperty.Register(
            nameof(SeriesBrush),
            typeof(Brush),
            typeof(TelemetryChart),
            new PropertyMetadata(null, OnBrushChanged));

    public static readonly DependencyProperty SecondarySeriesBrushProperty =
        DependencyProperty.Register(
            nameof(SecondarySeriesBrush),
            typeof(Brush),
            typeof(TelemetryChart),
            new PropertyMetadata(null, OnBrushChanged));

    private ChartSeriesSnapshot? _renderedSeries;
    private double _renderedWidth = -1;
    private double _renderedHeight = -1;
    private Color _renderedColor;

    public TelemetryChart()
    {
        InitializeComponent();
        ActualThemeChanged += OnActualThemeChanged;
        Loaded += OnLoaded;
    }

    public ChartSeriesSnapshot? Series
    {
        get => (ChartSeriesSnapshot?)GetValue(SeriesProperty);
        set => SetValue(SeriesProperty, value);
    }

    public Brush? SeriesBrush
    {
        get => (Brush?)GetValue(SeriesBrushProperty);
        set => SetValue(SeriesBrushProperty, value);
    }

    public Brush? SecondarySeriesBrush
    {
        get => (Brush?)GetValue(SecondarySeriesBrushProperty);
        set => SetValue(SecondarySeriesBrushProperty, value);
    }

    private static void OnVisualInputChanged(DependencyObject d, DependencyPropertyChangedEventArgs e)
    {
        if (d is TelemetryChart chart)
        {
            chart.UpdateVisuals(force: false);
        }
    }

    private static void OnBrushChanged(DependencyObject d, DependencyPropertyChangedEventArgs e)
    {
        if (d is TelemetryChart chart)
        {
            chart.ApplyAccentBrush();
            chart.UpdateVisuals(force: true);
        }
    }

    private void OnLoaded(object sender, RoutedEventArgs e)
    {
        ApplyAccentBrush();
        UpdateVisuals(force: true);
    }

    private void OnActualThemeChanged(FrameworkElement sender, object args)
    {
        ApplyAccentBrush();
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

    private Color ResolveAccentColor()
    {
        if (SeriesBrush is SolidColorBrush solid)
        {
            return solid.Color;
        }

        return ActualTheme == ElementTheme.Light
            ? Color.FromArgb(255, 0, 103, 192)
            : Color.FromArgb(255, 75, 163, 245);
    }

    private void ApplyAccentBrush()
    {
        if (SecondarySeriesBrush is not null)
        {
            SecondaryCurvePath.Stroke = SecondarySeriesBrush;
            SecondaryHoverDot.Fill = SecondarySeriesBrush;
        }

        var color = ResolveAccentColor();
        if (color == _renderedColor && CurvePath.Stroke is not null)
        {
            return;
        }

        _renderedColor = color;
        var stroke = new SolidColorBrush(color);
        CurvePath.Stroke = stroke;
        EndDot.Fill = stroke;
        HoverDot.Fill = stroke;
        AreaStopTop.Color = Color.FromArgb(78, color.R, color.G, color.B);
        AreaStopBottom.Color = Color.FromArgb(4, color.R, color.G, color.B);
    }

    private void UpdateVisuals(bool force)
    {
        var width = PlotCanvas.ActualWidth;
        var height = PlotCanvas.ActualHeight;
        if (width < 12 || height < 12)
        {
            return;
        }

        var sizeChanged = Math.Abs(width - _renderedWidth) > 0.5 || Math.Abs(height - _renderedHeight) > 0.5;
        var series = Series;
        if (!force && !sizeChanged && ReferenceEquals(series, _renderedSeries))
        {
            return;
        }

        ApplyAccentBrush();

        if (sizeChanged || force)
        {
            PositionGridLines(width, height);
            HoverCrosshair.Y2 = height;
        }

        _renderedWidth = width;
        _renderedHeight = height;
        _renderedSeries = series;

        if (series is null || series.PolylinePoints.Count < 2)
        {
            CurvePath.Data = null;
            SecondaryCurvePath.Data = null;
            AreaPath.Data = null;
            EndDot.Visibility = Visibility.Collapsed;
            CeilingLabelText.Text = string.Empty;
            return;
        }

        CeilingLabelText.Text = !string.IsNullOrWhiteSpace(series.CeilingLabel)
            ? series.CeilingLabel
            : series.PeakLabel;
        WindowStartText.Text = ChartCurveMath.FormatLookbackAgo(series.WindowMs / 1000.0);

        var segments = ChartCurveMath.BuildCubicSegments(series.PolylinePoints);
        if (segments.Count == 0)
        {
            return;
        }

        Point MapPoint(NormalizedPoint pt) => new(
            Math.Clamp(pt.X * width, 0, width),
            Math.Clamp(pt.Y * height, 3, height - 3));

        var first = MapPoint(segments[0].Start);
        var curveFigure = new PathFigure { StartPoint = first, IsClosed = false, IsFilled = false };
        var areaFigure = new PathFigure { StartPoint = new Point(first.X, height), IsClosed = true, IsFilled = true };
        areaFigure.Segments.Add(new LineSegment { Point = first });

        Point last = first;
        foreach (var seg in segments)
        {
            var c1 = MapPoint(seg.Control1);
            var c2 = MapPoint(seg.Control2);
            var end = MapPoint(seg.End);
            curveFigure.Segments.Add(new BezierSegment { Point1 = c1, Point2 = c2, Point3 = end });
            areaFigure.Segments.Add(new BezierSegment { Point1 = c1, Point2 = c2, Point3 = end });
            last = end;
        }

        areaFigure.Segments.Add(new LineSegment { Point = new Point(last.X, height) });

        var curveGeo = new PathGeometry();
        curveGeo.Figures.Add(curveFigure);
        CurvePath.Data = curveGeo;

        var areaGeo = new PathGeometry();
        areaGeo.Figures.Add(areaFigure);
        AreaPath.Data = areaGeo;

        if (series.SecondaryPolylinePoints is { Count: >= 2 } secondaryPoints)
        {
            var secSegments = ChartCurveMath.BuildCubicSegments(secondaryPoints);
            if (secSegments.Count > 0)
            {
                var secFirst = MapPoint(secSegments[0].Start);
                var secFigure = new PathFigure { StartPoint = secFirst, IsClosed = false, IsFilled = false };
                foreach (var seg in secSegments)
                {
                    secFigure.Segments.Add(new BezierSegment
                    {
                        Point1 = MapPoint(seg.Control1),
                        Point2 = MapPoint(seg.Control2),
                        Point3 = MapPoint(seg.End),
                    });
                }

                var secGeo = new PathGeometry();
                secGeo.Figures.Add(secFigure);
                SecondaryCurvePath.Data = secGeo;
            }
            else
            {
                SecondaryCurvePath.Data = null;
            }
        }
        else
        {
            SecondaryCurvePath.Data = null;
        }

        EndDotTransform.X = Math.Clamp(last.X - 3, 0, Math.Max(0, width - 6));
        EndDotTransform.Y = Math.Clamp(last.Y - 3, 0, Math.Max(0, height - 6));
        EndDot.Visibility = Visibility.Visible;
    }

    private void PositionGridLines(double width, double height)
    {
        SetHorizontalLine(HGrid1, width, Math.Round(height * 0.25));
        SetHorizontalLine(HGrid2, width, Math.Round(height * 0.50));
        SetHorizontalLine(HGrid3, width, Math.Round(height * 0.75));
        SetVerticalLine(VGrid1, height, Math.Round(width * 0.25));
        SetVerticalLine(VGrid2, height, Math.Round(width * 0.50));
        SetVerticalLine(VGrid3, height, Math.Round(width * 0.75));
    }

    private static void SetHorizontalLine(Microsoft.UI.Xaml.Shapes.Line line, double width, double y)
    {
        line.X1 = 0;
        line.X2 = width;
        line.Y1 = y;
        line.Y2 = y;
    }

    private static void SetVerticalLine(Microsoft.UI.Xaml.Shapes.Line line, double height, double x)
    {
        line.X1 = x;
        line.X2 = x;
        line.Y1 = 0;
        line.Y2 = height;
    }

    private void OnPlotPointerMoved(object sender, PointerRoutedEventArgs e)
    {
        var series = Series;
        var width = PlotCanvas.ActualWidth;
        var height = PlotCanvas.ActualHeight;
        if (series is null || series.PolylinePoints.Count < 2 || width < 12 || height < 12)
        {
            return;
        }

        var pos = e.GetCurrentPoint(PlotCanvas).Position;
        var normX = Math.Clamp(pos.X / width, 0.0, 1.0);
        var xPx = normX * width;
        var normY = ChartCurveMath.EvaluateMonotoneAt(series.PolylinePoints, normX);
        var yPx = Math.Clamp(normY * height, 3, height - 3);

        HoverCrosshairTransform.X = xPx;
        HoverCrosshair.Visibility = Visibility.Visible;

        HoverDotTransform.X = Math.Clamp(xPx - 4, 0, Math.Max(0, width - 8));
        HoverDotTransform.Y = Math.Clamp(yPx - 4, 0, Math.Max(0, height - 8));
        HoverDot.Visibility = Visibility.Visible;

        var rawVal = InterpolateBucket(series.RawBuckets, normX);
        var agoSeconds = (1.0 - normX) * (series.WindowMs / 1000.0);
        var agoText = ChartCurveMath.FormatLookbackAgo(agoSeconds);
        if (series.SecondaryPolylinePoints is { Count: >= 2 } secPts
            && series.SecondaryRawBuckets is { Count: >= 1 } secRaw)
        {
            var secNormY = ChartCurveMath.EvaluateMonotoneAt(secPts, normX);
            var secYPx = Math.Clamp(secNormY * height, 3, height - 3);
            SecondaryHoverDotTransform.X = Math.Clamp(xPx - 3, 0, Math.Max(0, width - 6));
            SecondaryHoverDotTransform.Y = Math.Clamp(secYPx - 3, 0, Math.Max(0, height - 6));
            SecondaryHoverDot.Visibility = Visibility.Visible;

            var secVal = InterpolateBucket(secRaw, normX);
            var pTag = string.IsNullOrWhiteSpace(series.PrimarySeriesLabel) ? string.Empty : $"{series.PrimarySeriesLabel} ";
            var sTag = string.IsNullOrWhiteSpace(series.SecondarySeriesLabel) ? string.Empty : $"{series.SecondarySeriesLabel} ";
            HoverReadoutText.Text = $"{agoText} · {pTag}{series.FormatValue(rawVal)} | {sTag}{series.FormatValue(secVal)}";
        }
        else
        {
            SecondaryHoverDot.Visibility = Visibility.Collapsed;
            HoverReadoutText.Text = $"{agoText} · {series.FormatValue(rawVal)}";
        }

        HoverReadoutPill.Visibility = Visibility.Visible;

        var pillWidth = HoverReadoutPill.ActualWidth > 0 ? HoverReadoutPill.ActualWidth : 108;
        var pillX = xPx + 10 + pillWidth <= width - 4
            ? xPx + 10
            : Math.Max(4, xPx - pillWidth - 10);
        HoverPillTransform.X = pillX;
        HoverPillTransform.Y = 4;
    }

    private void OnPlotPointerExited(object sender, PointerRoutedEventArgs e)
    {
        HoverCrosshair.Visibility = Visibility.Collapsed;
        HoverDot.Visibility = Visibility.Collapsed;
        SecondaryHoverDot.Visibility = Visibility.Collapsed;
        HoverReadoutPill.Visibility = Visibility.Collapsed;
    }

    private static double InterpolateBucket(IReadOnlyList<double> buckets, double normX)
    {
        if (buckets.Count >= 2)
        {
            var fIdx = normX * (buckets.Count - 1);
            var i0 = Math.Clamp((int)Math.Floor(fIdx), 0, buckets.Count - 1);
            var i1 = Math.Clamp(i0 + 1, 0, buckets.Count - 1);
            var frac = fIdx - i0;
            return buckets[i0] + ((buckets[i1] - buckets[i0]) * frac);
        }

        return buckets.Count == 1 ? buckets[0] : 0.0;
    }
}
