using ClipBridgeShell_CS.Core.ViewLogic;

using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;

using Windows.Foundation;
using Windows.UI;

namespace ClipBridgeShell_CS.Helpers;

/// <summary>
/// Renders a lightweight sparkline with subtle horizontal guide lines, area
/// gradient fill, polyline stroke, and latest-point dot onto a WinUI Canvas.
/// Pure data projection lives in <see cref="DashboardChartSeries"/>.
/// </summary>
internal static class SparklineCanvasRenderer
{
    public static void Render(Canvas canvas, ChartSeriesSnapshot? series, Color accentColor, ElementTheme theme)
    {
        ArgumentNullException.ThrowIfNull(canvas);
        canvas.Children.Clear();

        var width = canvas.ActualWidth;
        var height = canvas.ActualHeight;
        if (width < 16 || height < 16 || series is null || series.PolylinePoints.Count < 2)
        {
            return;
        }

        var gridColor = theme == ElementTheme.Light
            ? Color.FromArgb(24, 0, 0, 0)
            : Color.FromArgb(28, 255, 255, 255);
        var gridBrush = new SolidColorBrush(gridColor);

        for (var i = 1; i <= 3; i++)
        {
            var y = Math.Round(height * i / 4.0);
            canvas.Children.Add(new Line
            {
                X1 = 0,
                X2 = width,
                Y1 = y,
                Y2 = y,
                Stroke = gridBrush,
                StrokeThickness = 1,
            });
        }

        var linePoints = new PointCollection();
        var areaPoints = new PointCollection
        {
            new Point(0, height),
        };

        Point lastPoint = default;
        foreach (var pt in series.PolylinePoints)
        {
            var x = Math.Clamp(pt.X * width, 0, width);
            var y = Math.Clamp(pt.Y * height, 2, height - 2);
            var canvasPt = new Point(x, y);
            linePoints.Add(canvasPt);
            areaPoints.Add(canvasPt);
            lastPoint = canvasPt;
        }

        areaPoints.Add(new Point(width, height));

        var areaBrush = new LinearGradientBrush
        {
            StartPoint = new Point(0.5, 0),
            EndPoint = new Point(0.5, 1),
        };
        areaBrush.GradientStops.Add(new GradientStop
        {
            Color = Color.FromArgb(90, accentColor.R, accentColor.G, accentColor.B),
            Offset = 0,
        });
        areaBrush.GradientStops.Add(new GradientStop
        {
            Color = Color.FromArgb(4, accentColor.R, accentColor.G, accentColor.B),
            Offset = 1,
        });

        canvas.Children.Add(new Polygon
        {
            Points = areaPoints,
            Fill = areaBrush,
        });

        canvas.Children.Add(new Polyline
        {
            Points = linePoints,
            Stroke = new SolidColorBrush(accentColor),
            StrokeThickness = 2,
            StrokeLineJoin = PenLineJoin.Round,
            StrokeStartLineCap = PenLineCap.Round,
            StrokeEndLineCap = PenLineCap.Round,
        });

        var dot = new Ellipse
        {
            Width = 6,
            Height = 6,
            Fill = new SolidColorBrush(accentColor),
            Stroke = new SolidColorBrush(theme == ElementTheme.Light ? Colors.White : Color.FromArgb(255, 32, 32, 32)),
            StrokeThickness = 1.5,
        };
        Canvas.SetLeft(dot, Math.Clamp(lastPoint.X - 3, 0, Math.Max(0, width - 6)));
        Canvas.SetTop(dot, Math.Clamp(lastPoint.Y - 3, 0, Math.Max(0, height - 6)));
        canvas.Children.Add(dot);
    }
}
