using System.ComponentModel;
using System.Numerics;

using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Composition;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Data;
using Microsoft.UI.Xaml.Hosting;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Microsoft.UI.Xaml.Shapes;

using Windows.Storage;
using Windows.UI;

namespace ClipBridgeShell_CS.Views;

public sealed partial class HomePage : Page
{
    private const double HeroParallaxSpeed = 0.2;
    private const int BackgroundDecodePixelWidth = 1280;
    private const string DefaultBackgroundUri = "ms-appx:///Assets/background.jpg";

    private Visual? _heroParallaxVisual;
    private DispatcherTimer? _toastTimer;
    private int _backgroundGeneration;
    private bool _subscribed;

    public HomePage()
    {
        ViewModel = App.GetService<HomeViewModel>();
        InitializeComponent();
        Loaded += OnLoaded;
        Unloaded += OnUnloaded;
    }

    public HomeViewModel ViewModel
    {
        get;
    }

    private void OnLoaded(object sender, RoutedEventArgs e)
    {
        if (!_subscribed)
        {
            _subscribed = true;
            ViewModel.PropertyChanged += OnViewModelPropertyChanged;
            ViewModel.CopyToastRequested += OnCopyToastRequested;
            ViewModel.ChartsUpdated += OnChartsUpdated;
            ContentScrollViewer.ViewChanged += OnScrollViewChanged;
            ActualThemeChanged += OnActualThemeChanged;
        }

        if (ImageGrid is not null)
        {
            ElementCompositionPreview.SetIsTranslationEnabled(ImageGrid, true);
            _heroParallaxVisual = ElementCompositionPreview.GetElementVisual(ImageGrid);
        }

        UpdateCardBackgrounds();
        RenderAllCharts();
        _ = ViewModel.RefreshAsync();
        _ = LoadBackgroundImageAsync();
    }

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        if (_subscribed)
        {
            _subscribed = false;
            ViewModel.PropertyChanged -= OnViewModelPropertyChanged;
            ViewModel.CopyToastRequested -= OnCopyToastRequested;
            ViewModel.ChartsUpdated -= OnChartsUpdated;
            ContentScrollViewer.ViewChanged -= OnScrollViewChanged;
            ActualThemeChanged -= OnActualThemeChanged;
        }

        _toastTimer?.Stop();
        _toastTimer = null;
        _heroParallaxVisual = null;
        ViewModel.Dispose();
    }

    private void OnViewModelPropertyChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName == nameof(HomeViewModel.BackgroundImagePath))
        {
            _ = LoadBackgroundImageAsync();
        }
        else if (e.PropertyName == nameof(HomeViewModel.DisableAcrylicOnStatsCards))
        {
            UpdateCardBackgrounds();
        }
    }

    private void OnScrollViewChanged(object? sender, ScrollViewerViewChangedEventArgs e)
    {
        if (ContentScrollViewer is null || _heroParallaxVisual is null) return;
        var offset = (float)(ContentScrollViewer.VerticalOffset * HeroParallaxSpeed);
        _heroParallaxVisual.Properties.InsertVector3("Translation", new Vector3(0f, offset, 0f));
    }

    private void OnCopyToastRequested(object? sender, bool succeeded)
    {
        if (CopyToast is null) return;
        CopyToastIcon.Glyph = succeeded ? "\uE73E" : "\uEA39";
        CopyToastIcon.Foreground = new SolidColorBrush(succeeded
            ? Microsoft.UI.Colors.LimeGreen
            : Microsoft.UI.Colors.OrangeRed);
        CopyToast.Opacity = 1;
        CopyToast.Translation = Vector3.Zero;

        if (_toastTimer is null)
        {
            _toastTimer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(2.5) };
            _toastTimer.Tick += OnToastTimerTick;
        }

        _toastTimer.Stop();
        _toastTimer.Start();
    }

    private void OnToastTimerTick(object? sender, object e)
    {
        _toastTimer?.Stop();
        if (CopyToast is null) return;
        CopyToast.Opacity = 0;
        CopyToast.Translation = new Vector3(0, 24, 0);
    }

    private async void OnCardTapped(object sender, TappedRoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: ClipboardItemView item })
        {
            await ViewModel.CopyItemAsync(item);
        }
    }

    private void OnCardLoaded(object sender, RoutedEventArgs e)
    {
        if (sender is Border border) ApplyCardBackground(border);
    }

    private void OnCardPointerEntered(object sender, PointerRoutedEventArgs e) => SetHoverOpacity(sender, 1.0);

    private void OnCardPointerExited(object sender, PointerRoutedEventArgs e) => SetHoverOpacity(sender, 0.0);

    private static void SetHoverOpacity(object sender, double opacity)
    {
        if (sender is DependencyObject parent
            && FindVisualChildByName<Rectangle>(parent, "HoverOverlay") is { } overlay)
        {
            overlay.Opacity = opacity;
        }
    }

    private void UpdateCardBackgrounds()
    {
        if (RecentItemsRepeater is null) return;
        for (var index = 0; index < ViewModel.RecentItems.Count; index++)
        {
            if (RecentItemsRepeater.TryGetElement(index) is Border border)
            {
                ApplyCardBackground(border);
            }
        }
    }

    private void ApplyCardBackground(Border border)
    {
        var brush = ResolveCardBackground();
        if (brush is not null) border.Background = brush;
    }

    private Brush? ResolveCardBackground()
    {
        try
        {
            if (Application.Current.Resources["AcrylicBrushConverter"] is IValueConverter converter)
            {
                return converter.Convert(
                    ViewModel.DisableAcrylicOnStatsCards,
                    typeof(Brush),
                    null,
                    string.Empty) as Brush;
            }
        }
        catch (Exception)
        {
            // Keep the XAML acrylic fallback when the converter resource is unavailable.
        }

        return null;
    }

    private async Task LoadBackgroundImageAsync()
    {
        if (HeroImage is null) return;
        var generation = ++_backgroundGeneration;
        var path = ViewModel.BackgroundImagePath;
        try
        {
            if (string.IsNullOrWhiteSpace(path))
            {
                HeroImage.Source = CreateDefaultBackground();
                return;
            }

            var file = await StorageFile.GetFileFromPathAsync(path);
            var bitmap = new BitmapImage { DecodePixelWidth = BackgroundDecodePixelWidth };
            using (var stream = await file.OpenAsync(FileAccessMode.Read))
            {
                await bitmap.SetSourceAsync(stream);
            }

            if (generation != _backgroundGeneration) return;
            HeroImage.Source = bitmap;
        }
        catch (Exception)
        {
            if (generation == _backgroundGeneration)
            {
                HeroImage.Source = CreateDefaultBackground();
            }
        }
    }

    private static BitmapImage CreateDefaultBackground()
    {
        var bitmap = new BitmapImage { DecodePixelWidth = BackgroundDecodePixelWidth };
        bitmap.UriSource = new Uri(DefaultBackgroundUri);
        return bitmap;
    }

    private static T? FindVisualChildByName<T>(DependencyObject parent, string name)
        where T : DependencyObject
    {
        var count = VisualTreeHelper.GetChildrenCount(parent);
        for (var index = 0; index < count; index++)
        {
            var child = VisualTreeHelper.GetChild(parent, index);
            if (child is T match && child is FrameworkElement element && element.Name == name)
            {
                return match;
            }

            var found = FindVisualChildByName<T>(child, name);
            if (found is not null) return found;
        }

        return null;
    }

    private void OnViewMoreHistoryClick(object sender, RoutedEventArgs e) => ViewModel.NavigateToHistory();

    private void OnAvatarTapped(object sender, TappedRoutedEventArgs e) => ViewModel.NavigateToSettings();

    private async void OnClearCacheClick(object sender, RoutedEventArgs e) =>
        await ViewModel.ClearCacheAsync();

    private void OnChartsUpdated(object? sender, EventArgs e) => RenderAllCharts();

    private void OnActualThemeChanged(FrameworkElement sender, object args) => RenderAllCharts();

    private void OnChartCanvasSizeChanged(object sender, SizeChangedEventArgs e) => RenderAllCharts();

    private void RenderAllCharts()
    {
        var snapshot = ViewModel.ChartsSnapshot;
        var theme = ActualTheme;
        if (CacheChartCanvas is not null)
        {
            SparklineCanvasRenderer.Render(
                CacheChartCanvas,
                snapshot.CacheBytesSeries,
                Color.FromArgb(255, 56, 152, 236),
                theme);
        }

        if (ActivityChartCanvas is not null)
        {
            SparklineCanvasRenderer.Render(
                ActivityChartCanvas,
                snapshot.ActivitySeries,
                Color.FromArgb(255, 62, 198, 138),
                theme);
        }

        if (TransferChartCanvas is not null)
        {
            SparklineCanvasRenderer.Render(
                TransferChartCanvas,
                snapshot.TransferSeries,
                Color.FromArgb(255, 180, 114, 245),
                theme);
        }
    }
}
