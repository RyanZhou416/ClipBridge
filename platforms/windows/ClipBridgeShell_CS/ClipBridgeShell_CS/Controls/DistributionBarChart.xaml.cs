using System.Globalization;

using ClipBridgeShell_CS.Core.ViewLogic;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;

using Windows.UI;

namespace ClipBridgeShell_CS.Controls;

/// <summary>
/// Retained segmented horizontal breakdown bar with tabular percentage/value
/// legend for content-type share and item-size histograms.
/// </summary>
public sealed partial class DistributionBarChart : UserControl
{
    public static readonly DependencyProperty BreakdownProperty =
        DependencyProperty.Register(
            nameof(Breakdown),
            typeof(DistributionBreakdown),
            typeof(DistributionBarChart),
            new PropertyMetadata(null, OnBreakdownChanged));

    private readonly ColumnDefinition[] _cols;
    private readonly Border[] _segs;
    private readonly StackPanel[] _legends;
    private readonly Ellipse[] _dots;
    private readonly TextBlock[] _labels;
    private readonly TextBlock[] _values;

    public DistributionBarChart()
    {
        InitializeComponent();
        _cols = new[] { Col0, Col1, Col2, Col3 };
        _segs = new[] { Seg0, Seg1, Seg2, Seg3 };
        _legends = new[] { Legend0, Legend1, Legend2, Legend3 };
        _dots = new[] { Dot0, Dot1, Dot2, Dot3 };
        _labels = new[] { Label0, Label1, Label2, Label3 };
        _values = new[] { Value0, Value1, Value2, Value3 };
        ActualThemeChanged += (_, _) => Render();
        Loaded += (_, _) => Render();
    }

    public DistributionBreakdown? Breakdown
    {
        get => (DistributionBreakdown?)GetValue(BreakdownProperty);
        set => SetValue(BreakdownProperty, value);
    }

    private static void OnBreakdownChanged(DependencyObject d, DependencyPropertyChangedEventArgs e)
    {
        if (d is DistributionBarChart bar)
        {
            bar.Render();
        }
    }

    private void Render()
    {
        var model = Breakdown;
        if (model is null || model.Slices.Count == 0)
        {
            for (var i = 0; i < 4; i++)
            {
                _cols[i].Width = new GridLength(i == 0 ? 1 : 0, GridUnitType.Star);
                _segs[i].Background = null;
                _legends[i].Visibility = Visibility.Collapsed;
            }

            return;
        }

        double total = 0;
        for (var i = 0; i < Math.Min(4, model.Slices.Count); i++)
        {
            total += Math.Max(0, model.Slices[i].Value);
        }

        for (var i = 0; i < 4; i++)
        {
            if (i < model.Slices.Count)
            {
                var slice = model.Slices[i];
                var brush = ResolveBrush(slice.ColorKey);
                var weight = total > 0 ? Math.Max(0, slice.Value) : (i == 0 ? 1.0 : 0.0);
                _cols[i].Width = new GridLength(weight, GridUnitType.Star);
                _segs[i].Background = total > 0 ? brush : null;
                _dots[i].Fill = brush;
                _labels[i].Text = slice.Label;
                _values[i].Text = string.Create(
                    CultureInfo.InvariantCulture,
                    $"{slice.FormattedValue} ({slice.SharePercent:0.#}%)");
                _legends[i].Visibility = Visibility.Visible;
            }
            else
            {
                _cols[i].Width = new GridLength(0, GridUnitType.Star);
                _segs[i].Background = null;
                _legends[i].Visibility = Visibility.Collapsed;
            }
        }
    }

    private SolidColorBrush ResolveBrush(string key)
    {
        if (!string.IsNullOrWhiteSpace(key)
            && Application.Current?.Resources.TryGetValue(key, out var res) == true
            && res is SolidColorBrush solid)
        {
            return solid;
        }

        return new SolidColorBrush(ActualTheme == ElementTheme.Light
            ? Color.FromArgb(255, 0, 103, 192)
            : Color.FromArgb(255, 75, 163, 245));
    }
}
