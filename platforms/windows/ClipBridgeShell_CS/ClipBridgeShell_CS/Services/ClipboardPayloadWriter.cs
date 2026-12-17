using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Writes a prepared Core payload into the currently open (and already emptied)
/// clipboard transaction. One item becomes one multi-format clipboard entry.
/// </summary>
internal static class ClipboardPayloadWriter
{
    public static bool Write(PreparedClipboardPayload payload, uint pngFormat, uint htmlFormat)
    {
        return payload.Kind switch
        {
            NativeCore.ItemKind.Text => WriteText(payload),
            NativeCore.ItemKind.RichText => WriteRichText(payload, htmlFormat),
            NativeCore.ItemKind.Image => WriteImage(payload, pngFormat),
            NativeCore.ItemKind.FileList => WriteFileList(payload),
            _ => false,
        };
    }

    private static bool WriteText(PreparedClipboardPayload payload) =>
        payload.PlainText is { } text && Win32ClipboardInterop.WriteUnicodeText(text);

    private static bool WriteRichText(PreparedClipboardPayload payload, uint htmlFormat)
    {
        var wrote = false;
        if (payload.HtmlFragment is { } html)
        {
            if (htmlFormat == 0) return false;
            if (!Win32ClipboardInterop.WriteBytes(htmlFormat, CfHtmlFormat.Format(html))) return false;
            wrote = true;
        }

        if (payload.PlainText is { } plain)
        {
            if (!Win32ClipboardInterop.WriteUnicodeText(plain)) return false;
            wrote = true;
        }

        return wrote;
    }

    private static bool WriteImage(PreparedClipboardPayload payload, uint pngFormat)
    {
        if (payload.ImageBytes is not { Length: > 0 } image
            || payload.ImageMime is not { Length: > 0 } mime)
        {
            return false;
        }

        if (string.Equals(mime, "image/png", StringComparison.OrdinalIgnoreCase))
        {
            return pngFormat != 0 && Win32ClipboardInterop.WriteBytes(pngFormat, image);
        }

        if (!string.Equals(mime, "image/bmp", StringComparison.OrdinalIgnoreCase)
            && !string.Equals(mime, "image/x-bmp", StringComparison.OrdinalIgnoreCase))
        {
            // Without a decoder for other image encodings, writing them as CF_DIB
            // would hand target apps corrupt data.
            return false;
        }

        // image/bmp: CF_DIB plus a generated PNG for modern apps.
        var dib = DibImageCodec.ExtractDib(image) ?? image;
        if (!Win32ClipboardInterop.WriteBytes(Win32ClipboardInterop.CfDib, dib)) return false;
        if (pngFormat != 0 && DibImageCodec.TryEncodeDibToPng(dib) is { } png)
        {
            _ = Win32ClipboardInterop.WriteBytes(pngFormat, png);
        }

        return true;
    }

    private static bool WriteFileList(PreparedClipboardPayload payload)
    {
        if (payload.ExportLease is not { } lease) return false;
        var paths = new List<string>(lease.Files.Length);
        foreach (var file in lease.Files)
        {
            if (!string.IsNullOrWhiteSpace(file.ExportedPath)) paths.Add(file.ExportedPath);
        }

        return paths.Count > 0 && Win32ClipboardInterop.WriteFileDrop(paths);
    }
}
