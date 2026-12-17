using System.Globalization;

using ClipBridgeShell_CS.Core.Stores;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Lightweight UI projection of a Core <c>HistoryItem</c> plus its aggregate
/// ContentStore state. Home, History and QuickPaste bind to this same shape.
/// </summary>
public sealed class ClipboardItemView
{
    private ClipboardItemView(NativeCore.HistoryItem item, ContentTransferState state)
    {
        Item = item;
        Preview = BuildPreview(item);
        KindText = item.Kind switch
        {
            NativeCore.ItemKind.Text => "Text",
            NativeCore.ItemKind.RichText => "Rich text",
            NativeCore.ItemKind.Image => "Image",
            NativeCore.ItemKind.FileList => "Files",
            _ => "Item",
        };
        SizeText = FormatBytes(item.TotalBytes);
        TimeText = item.SortTsMs > 0
            ? DateTimeOffset.FromUnixTimeMilliseconds(item.SortTsMs).ToLocalTime()
                .ToString("MMM d HH:mm", CultureInfo.InvariantCulture)
            : "—";
        PinnedText = item.Pinned ? "Pinned" : string.Empty;
        StateText = state switch
        {
            ContentTransferState.Ready => "Ready",
            ContentTransferState.Fetching => "Fetching…",
            ContentTransferState.Failed => "Failed",
            _ => "Needs download",
        };
        MetaLine = string.IsNullOrEmpty(PinnedText)
            ? $"{KindText} · {SizeText} · {TimeText} · {StateText}"
            : $"{KindText} · {SizeText} · {TimeText} · {PinnedText} · {StateText}";
    }

    public NativeCore.HistoryItem Item
    {
        get;
    }

    public string ItemId => Item.ItemId;

    public string Preview
    {
        get;
    }

    public string KindText
    {
        get;
    }

    public string SizeText
    {
        get;
    }

    public string TimeText
    {
        get;
    }

    public string PinnedText
    {
        get;
    }

    public string StateText
    {
        get;
    }

    public string MetaLine
    {
        get;
    }

    public bool IsPinned => Item.Pinned;

    public static ClipboardItemView Create(NativeCore.HistoryItem item, ContentStore contentStore)
    {
        ArgumentNullException.ThrowIfNull(item);
        ArgumentNullException.ThrowIfNull(contentStore);
        return new ClipboardItemView(item, ResolveState(item, contentStore));
    }

    /// <summary>Aggregates per-representation ContentStore state (Fetching > Failed > NeedsDownload > Ready).</summary>
    public static ContentTransferState ResolveState(NativeCore.HistoryItem item, ContentStore contentStore)
    {
        if (item.Representations.Length == 0) return ContentTransferState.NeedsDownload;
        var fetching = false;
        var failed = false;
        var needsDownload = false;
        foreach (var representation in item.Representations)
        {
            var state = contentStore.GetState(item, representation.RepIndex).State;
            switch (state)
            {
                case ContentTransferState.Fetching:
                    fetching = true;
                    break;
                case ContentTransferState.Failed:
                    failed = true;
                    break;
                case ContentTransferState.NeedsDownload:
                    needsDownload = true;
                    break;
            }
        }

        if (fetching) return ContentTransferState.Fetching;
        if (failed) return ContentTransferState.Failed;
        return needsDownload ? ContentTransferState.NeedsDownload : ContentTransferState.Ready;
    }

    private static string BuildPreview(NativeCore.HistoryItem item)
    {
        var text = item.PreviewText;
        if (string.IsNullOrWhiteSpace(text)) return "(no preview)";
        var collapsed = string.Join(" ", text.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));
        return collapsed.Length <= 120 ? collapsed : collapsed[..120] + "…";
    }

    private static string FormatBytes(ulong bytes)
    {
        if (bytes < 1024) return $"{bytes} B";
        if (bytes < 1024 * 1024) return $"{bytes / 1024.0:F1} KB";
        return $"{bytes / (1024.0 * 1024.0):F1} MB";
    }
}
