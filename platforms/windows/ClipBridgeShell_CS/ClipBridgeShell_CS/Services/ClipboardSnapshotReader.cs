using System.Text;

using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Services;

internal readonly record struct ClipboardReadOutcome(
    bool Opened,
    bool PrivacyMarker,
    ClipboardSnapshot? Snapshot);

/// <summary>
/// Reads the current system clipboard into a <see cref="ClipboardSnapshot"/>
/// (background threads only). Privacy markers are checked before any format is
/// interpreted; content is never logged. Owns the registered clipboard format ids.
/// </summary>
internal sealed class ClipboardSnapshotReader
{
    private const int PreviewTextLimit = 200;
    private const int SearchTextLimit = 8192;
    private const int OpenRetryMs = 500;
    private const int OpenRetryDelayMs = 15;

    public ClipboardSnapshotReader()
    {
        PngFormat = Win32ClipboardInterop.RegisterFormat("PNG");
        HtmlFormat = Win32ClipboardInterop.RegisterFormat("HTML Format");
        CanIncludeFormat = Win32ClipboardInterop.RegisterFormat("CanIncludeInClipboardHistory");
    }

    public uint PngFormat
    {
        get;
    }

    public uint HtmlFormat
    {
        get;
    }

    public uint CanIncludeFormat
    {
        get;
    }

    public ClipboardReadOutcome Read(IntPtr ownerHwnd)
    {
        if (!OpenWithRetry(ownerHwnd))
        {
            return new ClipboardReadOutcome(false, false, null);
        }

        try
        {
            return BuildSnapshot();
        }
        finally
        {
            Win32ClipboardInterop.Close();
        }
    }

    private ClipboardReadOutcome BuildSnapshot()
    {
        var formatNames = Win32ClipboardInterop.ReadFormatNames();
        var canIncludeInHistory = CanIncludeFormat == 0
            ? null
            : Win32ClipboardInterop.ReadDword(CanIncludeFormat);
        if (ClipboardAdapter.HasPrivacyMarker(formatNames, canIncludeInHistory))
        {
            return new ClipboardReadOutcome(true, true, null);
        }

        var snapshot = TryReadFileListSnapshot()
            ?? TryReadImageSnapshot()
            ?? TryReadRichTextSnapshot()
            ?? TryReadTextSnapshot();
        return new ClipboardReadOutcome(true, false, snapshot);
    }

    private ClipboardSnapshot? TryReadFileListSnapshot()
    {
        if (!Win32ClipboardInterop.IsAvailable(Win32ClipboardInterop.CfHdrop)) return null;
        var paths = Win32ClipboardInterop.ReadFileDropPaths();
        if (paths is null) return null;
        var representations = new List<SnapshotRepresentation>(paths.Length);
        var names = new List<string>(paths.Length);
        foreach (var path in paths)
        {
            if (string.IsNullOrWhiteSpace(path) || !Path.IsPathFullyQualified(path)) continue;
            var trimmed = path.TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
            var name = Path.GetFileName(trimmed);
            if (string.IsNullOrWhiteSpace(name)) name = "file";
            representations.Add(new SnapshotRepresentation("application/octet-stream", name, null, path));
            names.Add(name);
        }

        if (representations.Count == 0) return null;
        var preview = names.Count == 1 ? names[0] : $"{names[0]} +{names.Count - 1}";
        return new ClipboardSnapshot(
            NativeCore.ItemKind.FileList,
            representations,
            Truncate(preview, PreviewTextLimit),
            Truncate(string.Join(" ", names), SearchTextLimit));
    }

    private ClipboardSnapshot? TryReadImageSnapshot()
    {
        if (PngFormat != 0 && Win32ClipboardInterop.IsAvailable(PngFormat))
        {
            var png = Win32ClipboardInterop.ReadBytes(PngFormat);
            if (png is not null && IsPng(png))
            {
                var dimensions = ReadPngDimensions(png);
                var preview = dimensions is { } size ? $"Image {size.Width}x{size.Height}" : "Image";
                return new ClipboardSnapshot(
                    NativeCore.ItemKind.Image,
                    [new SnapshotRepresentation("image/png", null, png, null)],
                    preview,
                    null);
            }
        }

        var dib = Win32ClipboardInterop.ReadBytes(Win32ClipboardInterop.CfDibV5)
            ?? Win32ClipboardInterop.ReadBytes(Win32ClipboardInterop.CfDib);
        if (dib is null) return null;
        var bmp = DibImageCodec.WrapDibAsBmp(dib);
        if (bmp is null) return null;
        var imagePreview = DibImageCodec.ReadDimensions(dib) is { } d
            ? $"Image {d.Width}x{d.Height}"
            : "Image";
        return new ClipboardSnapshot(
            NativeCore.ItemKind.Image,
            [new SnapshotRepresentation("image/bmp", null, bmp, null)],
            imagePreview,
            null);
    }

    private ClipboardSnapshot? TryReadRichTextSnapshot()
    {
        if (HtmlFormat == 0 || !Win32ClipboardInterop.IsAvailable(HtmlFormat)) return null;
        var htmlBytes = Win32ClipboardInterop.ReadBytes(HtmlFormat);
        var fragment = htmlBytes is null ? null : CfHtmlFormat.TryExtractFragment(htmlBytes);
        if (string.IsNullOrEmpty(fragment)) return null;
        var plain = Win32ClipboardInterop.ReadUnicodeText();
        var representations = new List<SnapshotRepresentation>
        {
            new("text/html", null, Encoding.UTF8.GetBytes(fragment), null),
        };
        if (plain is not null)
        {
            representations.Add(new SnapshotRepresentation("text/plain", null, Encoding.UTF8.GetBytes(plain), null));
        }

        var previewSource = plain ?? fragment;
        return new ClipboardSnapshot(
            NativeCore.ItemKind.RichText,
            representations,
            Truncate(previewSource, PreviewTextLimit),
            Truncate(previewSource, SearchTextLimit));
    }

    private ClipboardSnapshot? TryReadTextSnapshot()
    {
        if (!Win32ClipboardInterop.IsAvailable(Win32ClipboardInterop.CfUnicodeText)) return null;
        var text = Win32ClipboardInterop.ReadUnicodeText();
        if (string.IsNullOrEmpty(text)) return null;
        return new ClipboardSnapshot(
            NativeCore.ItemKind.Text,
            [new SnapshotRepresentation("text/plain", null, Encoding.UTF8.GetBytes(text), null)],
            Truncate(text, PreviewTextLimit),
            Truncate(text, SearchTextLimit));
    }

    private static bool OpenWithRetry(IntPtr ownerHwnd)
    {
        var deadline = Environment.TickCount64 + OpenRetryMs;
        while (true)
        {
            if (Win32ClipboardInterop.Open(ownerHwnd)) return true;
            if (Environment.TickCount64 >= deadline) return false;
            Thread.Sleep(OpenRetryDelayMs);
        }
    }

    private static bool IsPng(byte[] bytes) =>
        bytes.Length >= 8
        && bytes[0] == 0x89 && bytes[1] == 0x50 && bytes[2] == 0x4E && bytes[3] == 0x47
        && bytes[4] == 0x0D && bytes[5] == 0x0A && bytes[6] == 0x1A && bytes[7] == 0x0A;

    private static (int Width, int Height)? ReadPngDimensions(byte[] png)
    {
        if (png.Length < 24) return null;
        var width = (png[16] << 24) | (png[17] << 16) | (png[18] << 8) | png[19];
        var height = (png[20] << 24) | (png[21] << 16) | (png[22] << 8) | png[23];
        return width > 0 && height > 0 ? (width, height) : null;
    }

    private static string Truncate(string value, int maxChars) =>
        value.Length <= maxChars ? value : value[..maxChars];
}
