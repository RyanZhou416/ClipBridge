using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;

using CommunityToolkit.WinUI.Controls;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

using Windows.Foundation;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Walks the live WinUI visual tree on the UI thread to emit machine-verifiable
/// layout, backdrop/brush RGBA, alignment, text clipping/key-leak, and resource
/// counter snapshots for automated UI regression checks.
/// </summary>
internal static partial class TestLayoutInspector
{
    public static JsonObject InspectMainWindow(
        Window window,
        CoreLifecycleHost coreHost,
        LocalizationService localization,
        ThemeSelectorService themeSelector,
        NavigationService navigation)
    {
        var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(window);
        var dpi = TestWindowInterop.GetDpi(hwnd);
        var scale = dpi / 96.0;
        var (clientW, clientH) = TestWindowInterop.GetClientSize(hwnd);
        var root = window.Content as FrameworkElement;
        var rootWidth = root?.ActualWidth ?? (clientW / scale);
        var rootHeight = root?.ActualHeight ?? (clientH / scale);

        var currentPage = navigation.Frame?.Content?.GetType().Name ?? "(none)";
        var winInfo = new JsonObject
        {
            ["hwnd"] = hwnd.ToInt64(),
            ["pid"] = Environment.ProcessId,
            ["dpi"] = dpi,
            ["scale"] = Math.Round(scale, 3),
            ["clientWidthPx"] = clientW,
            ["clientHeightPx"] = clientH,
            ["logicalWidth"] = Math.Round(rootWidth, 1),
            ["logicalHeight"] = Math.Round(rootHeight, 1),
            ["actualTheme"] = root?.ActualTheme.ToString() ?? "Unknown",
            ["requestedTheme"] = themeSelector.Theme.ToString(),
            ["language"] = localization.EffectiveLanguage,
            ["micaActive"] = window.SystemBackdrop is MicaBackdrop,
            ["currentPage"] = currentPage,
            ["coreState"] = coreHost.State.ToString(),
            ["isUnlocked"] = coreHost.State == CoreState.Ready,
            ["isForeground"] = TestWindowInterop.IsForeground(hwnd),
        };

        var result = new JsonObject
        {
            ["ok"] = true,
            ["window"] = winInfo,
            ["processMetrics"] = ReadMetricsJson(),
            ["coreDiagnostics"] = DiagnosticsLedgerService.TryBuildCoreJson(coreHost),
        };

        if (root is null)
        {
            return result;
        }

        result["navigationContentGrid"] = InspectNavigationContentGrid(root);
        result["alignment"] = InspectHeaderAndCards(root, currentPage, rootWidth);
        result["textAudit"] = AuditTextBlocks(root, rootWidth);
        result["elementCounts"] = CountElements(root);
        return result;
    }

    public static JsonObject InspectQuickPasteWindow(Window window)
    {
        var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(window);
        var dpi = TestWindowInterop.GetDpi(hwnd);
        var scale = dpi / 96.0;
        var (clientW, clientH) = TestWindowInterop.GetClientSize(hwnd);
        var root = window.Content as FrameworkElement;
        var rootWidth = root?.ActualWidth ?? (clientW / scale);
        var rootHeight = root?.ActualHeight ?? (clientH / scale);

        var result = new JsonObject
        {
            ["ok"] = true,
            ["window"] = new JsonObject
            {
                ["hwnd"] = hwnd.ToInt64(),
                ["dpi"] = dpi,
                ["scale"] = Math.Round(scale, 3),
                ["clientWidthPx"] = clientW,
                ["clientHeightPx"] = clientH,
                ["logicalWidth"] = Math.Round(rootWidth, 1),
                ["logicalHeight"] = Math.Round(rootHeight, 1),
                ["actualTheme"] = root?.ActualTheme.ToString() ?? "Unknown",
                ["isForeground"] = TestWindowInterop.IsForeground(hwnd),
            },
            ["processMetrics"] = ReadMetricsJson(),
        };

        if (root is not null)
        {
            result["textAudit"] = AuditTextBlocks(root, rootWidth);
            result["elementCounts"] = CountElements(root);
        }

        return result;
    }

    private static JsonObject InspectNavigationContentGrid(FrameworkElement root)
    {
        var navView = FindDescendants<NavigationView>(root).FirstOrDefault();
        if (navView is null)
        {
            return new JsonObject { ["found"] = false };
        }

        var contentGrid = FindDescendants<Grid>(navView)
            .FirstOrDefault(g => string.Equals(g.Name, "ContentGrid", StringComparison.Ordinal));
        if (contentGrid is null)
        {
            return new JsonObject { ["found"] = false };
        }

        var bounds = TryGetBoundsRelativeTo(contentGrid, root);
        var (bgKind, bgHex, bgAlpha) = DescribeBrush(contentGrid.Background);
        var (borderKind, borderHex, borderAlpha) = DescribeBrush(contentGrid.BorderBrush);

        return new JsonObject
        {
            ["found"] = true,
            ["backgroundKind"] = bgKind,
            ["backgroundRgba"] = bgHex,
            ["backgroundAlpha"] = bgAlpha,
            ["borderBrushKind"] = borderKind,
            ["borderBrushRgba"] = borderHex,
            ["borderBrushAlpha"] = borderAlpha,
            ["borderThickness"] = FormatThickness(contentGrid.BorderThickness),
            ["cornerRadius"] = FormatCornerRadius(contentGrid.CornerRadius),
            ["x"] = Math.Round(bounds.X, 1),
            ["y"] = Math.Round(bounds.Y, 1),
            ["width"] = Math.Round(bounds.Width, 1),
            ["height"] = Math.Round(bounds.Height, 1),
        };
    }

    private static JsonObject InspectHeaderAndCards(FrameworkElement root, string currentPage, double rootWidth)
    {
        var frame = FindDescendants<Frame>(root).FirstOrDefault();
        var pageRoot = frame?.Content as FrameworkElement ?? root;
        var pageBounds = TryGetBoundsRelativeTo(pageRoot, root);

        var titleBlock = FindDescendants<TextBlock>(pageRoot)
            .Where(tb => IsEffectivelyVisible(tb) && !string.IsNullOrWhiteSpace(tb.Text) && tb.FontSize >= 24)
            .OrderBy(tb => TryGetBoundsRelativeTo(tb, root).Y)
            .FirstOrDefault();

        var cards = FindDescendants<SettingsCard>(pageRoot)
            .Where(IsEffectivelyVisible)
            .Select(c => TryGetBoundsRelativeTo(c, root))
            .Where(b => b.Width > 0 && b.Height > 0)
            .ToList();

        var obj = new JsonObject
        {
            ["page"] = currentPage,
            ["pageLeft"] = Math.Round(pageBounds.X, 1),
            ["pageWidth"] = Math.Round(pageBounds.Width, 1),
            ["settingsCardCount"] = cards.Count,
        };

        if (titleBlock is not null)
        {
            var tb = TryGetBoundsRelativeTo(titleBlock, root);
            obj["titleText"] = titleBlock.Text;
            obj["titleLeft"] = Math.Round(tb.X, 1);
            obj["titleTop"] = Math.Round(tb.Y, 1);
            obj["titleWidth"] = Math.Round(tb.Width, 1);
        }

        if (cards.Count > 0)
        {
            var first = cards[0];
            obj["firstCardLeft"] = Math.Round(first.X, 1);
            obj["firstCardRight"] = Math.Round(first.X + first.Width, 1);
            obj["firstCardWidth"] = Math.Round(first.Width, 1);
            obj["cardLeftGapInPage"] = Math.Round(first.X - pageBounds.X, 1);
            obj["cardRightGapInPage"] = Math.Round((pageBounds.X + pageBounds.Width) - (first.X + first.Width), 1);
            obj["windowRightGap"] = Math.Round(rootWidth - (first.X + first.Width), 1);

            if (titleBlock is not null)
            {
                var tb = TryGetBoundsRelativeTo(titleBlock, root);
                obj["headerToCardLeftDelta"] = Math.Round(Math.Abs(first.X - tb.X), 1);
            }
        }

        return obj;
    }

    private static JsonObject AuditTextBlocks(FrameworkElement root, double rootWidth)
    {
        var totalVisible = 0;
        var emptyLocalizedCandidates = 0;
        var rawKeyLeaks = new JsonArray();
        var overflowItems = new JsonArray();
        var trimmedItems = new JsonArray();
        var overlapItems = new JsonArray();
        var visibleRects = new List<(string Text, Rect Bounds, bool InHorizontalScroller, DependencyObject? ScrollHost)>();

        foreach (var tb in FindDescendants<TextBlock>(root))
        {
            if (!IsEffectivelyVisible(tb))
            {
                continue;
            }

            var text = tb.Text;
            if (string.IsNullOrWhiteSpace(text))
            {
                if (!string.IsNullOrEmpty(tb.Name))
                {
                    emptyLocalizedCandidates++;
                }

                continue;
            }

            totalVisible++;
            var trimmed = text.Trim();
            if (RawKeyRegex().IsMatch(trimmed))
            {
                rawKeyLeaks.Add(trimmed);
            }

            var bounds = TryGetBoundsRelativeTo(tb, root);
            if (bounds.Width > 0 && bounds.Height > 0)
            {
                var inHorizontalScroller = IsInsideHorizontalScrollViewer(tb);
                var scrollHost = FindAncestorScrollViewer(tb);
                if (bounds.X >= -2 && bounds.Y >= -2 && bounds.X < rootWidth)
                {
                    visibleRects.Add((trimmed.Length > 40 ? trimmed[..40] : trimmed, bounds, inHorizontalScroller, scrollHost));
                }

                var limitRight = inHorizontalScroller
                    ? TryGetAncestorCardRight(tb, root) ?? double.PositiveInfinity
                    : rootWidth;
                if (bounds.X + bounds.Width > limitRight + 4.0 && overflowItems.Count < 20)
                {
                    overflowItems.Add(new JsonObject
                    {
                        ["text"] = trimmed.Length > 60 ? trimmed[..60] : trimmed,
                        ["right"] = Math.Round(bounds.X + bounds.Width, 1),
                        ["limitRight"] = Math.Round(limitRight, 1),
                    });
                }
            }

            if (tb.IsTextTrimmed && trimmedItems.Count < 20)
            {
                trimmedItems.Add(new JsonObject
                {
                    ["text"] = trimmed.Length > 60 ? trimmed[..60] : trimmed,
                    ["actualWidth"] = Math.Round(tb.ActualWidth, 1),
                });
            }
        }

        // Pairwise text-overlap check (migrated from Argus text audit): flag visible
        // TextBlocks sharing the same scroll surface whose ink rectangles overlap > 4x4 px.
        for (var i = 0; i < visibleRects.Count && overlapItems.Count < 20; i++)
        {
            var a = visibleRects[i];
            for (var j = i + 1; j < visibleRects.Count && overlapItems.Count < 20; j++)
            {
                var b = visibleRects[j];
                if (!ReferenceEquals(a.ScrollHost, b.ScrollHost))
                {
                    continue;
                }

                var ix1 = Math.Max(a.Bounds.X, b.Bounds.X);
                var iy1 = Math.Max(a.Bounds.Y, b.Bounds.Y);
                var ix2 = Math.Min(a.Bounds.X + a.Bounds.Width, b.Bounds.X + b.Bounds.Width);
                var iy2 = Math.Min(a.Bounds.Y + a.Bounds.Height, b.Bounds.Y + b.Bounds.Height);
                if (ix2 - ix1 > 4.0 && iy2 - iy1 > 4.0)
                {
                    overlapItems.Add(new JsonObject
                    {
                        ["first"] = a.Text,
                        ["second"] = b.Text,
                        ["overlapWidth"] = Math.Round(ix2 - ix1, 1),
                        ["overlapHeight"] = Math.Round(iy2 - iy1, 1),
                    });
                }
            }
        }

        return new JsonObject
        {
            ["visibleTextBlocks"] = totalVisible,
            ["emptyNamedTextBlocks"] = emptyLocalizedCandidates,
            ["rawKeyLeakCount"] = rawKeyLeaks.Count,
            ["rawKeyLeaks"] = rawKeyLeaks,
            ["overflowCount"] = overflowItems.Count,
            ["overflows"] = overflowItems,
            ["overlapCount"] = overlapItems.Count,
            ["overlaps"] = overlapItems,
            ["trimmedCount"] = trimmedItems.Count,
            ["trimmed"] = trimmedItems,
        };
    }

    private static JsonObject CountElements(FrameworkElement root) =>
        new()
        {
            ["settingsCards"] = FindDescendants<SettingsCard>(root).Count(IsEffectivelyVisible),
            ["settingsExpanders"] = FindDescendants<SettingsExpander>(root).Count(IsEffectivelyVisible),
            ["images"] = FindDescendants<Image>(root).Count(IsEffectivelyVisible),
            ["canvases"] = FindDescendants<Canvas>(root).Count(IsEffectivelyVisible),
            ["buttons"] = FindDescendants<Button>(root).Count(IsEffectivelyVisible),
        };

    private static JsonObject ReadMetricsJson()
    {
        var (ws, priv, handles, gdi, user) = TestWindowInterop.ReadProcessMetrics();
        return new JsonObject
        {
            ["workingSetBytes"] = ws,
            ["privateBytes"] = priv,
            ["handleCount"] = handles,
            ["gdiObjects"] = gdi,
            ["userObjects"] = user,
            ["gcTotalMemoryBytes"] = GC.GetTotalMemory(forceFullCollection: false),
        };
    }

    private static (string Kind, string Hex, int Alpha) DescribeBrush(Brush? brush)
    {
        if (brush is null)
        {
            return ("null", "#00000000", 0);
        }

        if (brush is SolidColorBrush solid)
        {
            var c = solid.Color;
            var alpha = (int)Math.Round(c.A * solid.Opacity);
            return ("SolidColorBrush", $"#{alpha:X2}{c.R:X2}{c.G:X2}{c.B:X2}", alpha);
        }

        return (brush.GetType().Name, "n/a", (int)Math.Round(255 * brush.Opacity));
    }

    private static string FormatThickness(Thickness t) => $"{t.Left},{t.Top},{t.Right},{t.Bottom}";

    private static string FormatCornerRadius(CornerRadius c) => $"{c.TopLeft},{c.TopRight},{c.BottomRight},{c.BottomLeft}";

    private static Rect TryGetBoundsRelativeTo(FrameworkElement element, UIElement root)
    {
        try
        {
            var transform = element.TransformToVisual(root);
            var topLeft = transform.TransformPoint(new Point(0, 0));
            return new Rect(topLeft.X, topLeft.Y, element.ActualWidth, element.ActualHeight);
        }
        catch (Exception)
        {
            return new Rect(0, 0, element.ActualWidth, element.ActualHeight);
        }
    }

    private static bool IsEffectivelyVisible(DependencyObject node)
    {
        var current = node;
        while (current is not null)
        {
            if (current is UIElement ui && (ui.Visibility != Visibility.Visible || ui.Opacity <= 0.001))
            {
                return false;
            }

            current = VisualTreeHelper.GetParent(current);
        }

        return true;
    }

    private static bool IsInsideHorizontalScrollViewer(DependencyObject node)
    {
        var current = VisualTreeHelper.GetParent(node);
        while (current is not null)
        {
            if (current is ScrollViewer sv
                && sv.HorizontalScrollMode != ScrollMode.Disabled
                && sv.HorizontalScrollBarVisibility != ScrollBarVisibility.Disabled)
            {
                return true;
            }

            current = VisualTreeHelper.GetParent(current);
        }

        return false;
    }

    private static ScrollViewer? FindAncestorScrollViewer(DependencyObject node)
    {
        var current = VisualTreeHelper.GetParent(node);
        while (current is not null)
        {
            if (current is ScrollViewer sv)
            {
                return sv;
            }

            current = VisualTreeHelper.GetParent(current);
        }

        return null;
    }
    private static double? TryGetAncestorCardRight(DependencyObject node, UIElement root)
    {
        var current = VisualTreeHelper.GetParent(node);
        while (current is not null)
        {
            if (current is Border border && border.ActualWidth > 0 && border.ActualWidth <= 420)
            {
                var b = TryGetBoundsRelativeTo(border, root);
                return b.X + b.Width;
            }

            current = VisualTreeHelper.GetParent(current);
        }

        return null;
    }

    private static IEnumerable<T> FindDescendants<T>(DependencyObject root)
        where T : DependencyObject
    {
        var queue = new Queue<DependencyObject>();
        queue.Enqueue(root);
        while (queue.Count > 0)
        {
            var current = queue.Dequeue();
            var count = VisualTreeHelper.GetChildrenCount(current);
            for (var i = 0; i < count; i++)
            {
                var child = VisualTreeHelper.GetChild(current, i);
                if (child is T typed)
                {
                    yield return typed;
                }

                queue.Enqueue(child);
            }
        }
    }

    [GeneratedRegex(@"^(?:Settings|Shell|HomePage|HistoryPage|DevicesPage|TransfersPage|LogsPage|AuthGate)_[A-Za-z0-9_]+(?:\.[A-Za-z]+)?$")]
    private static partial Regex RawKeyRegex();
}
