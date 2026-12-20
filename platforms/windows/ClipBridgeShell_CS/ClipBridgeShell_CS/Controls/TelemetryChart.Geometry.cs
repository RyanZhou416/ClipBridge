using ClipBridgeShell_CS.Core.ViewLogic;

using Microsoft.UI.Xaml.Media;

using Windows.Foundation;

namespace ClipBridgeShell_CS.Controls;

public sealed partial class TelemetryChart
{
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
