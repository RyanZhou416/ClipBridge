using System.Text.Json.Nodes;

using Windows.Graphics.Imaging;
using Windows.Storage.Streams;

namespace ClipBridge.WindowProbe;

/// <summary>
/// Decoded PNG pixel comparison migrated from Argus's window-probe/src/pixels.rs.
/// </summary>
internal static class PixelDiff
{
    public static async Task<JsonObject> CompareAsync(
        string basePath,
        string newPath,
        string? diffOutputPath,
        int channelTolerance = 2)
    {
        var (bw, bh, basePixels) = await ReadBgraAsync(basePath);
        var (nw, nh, newPixels) = await ReadBgraAsync(newPath);
        if (bw != nw || bh != nh)
        {
            return new JsonObject
            {
                ["ok"] = false,
                ["error"] = $"dimension mismatch: base={bw}x{bh} vs new={nw}x{nh}",
                ["baseWidth"] = bw,
                ["baseHeight"] = bh,
                ["newWidth"] = nw,
                ["newHeight"] = nh,
            };
        }

        var totalPixels = bw * bh;
        var changedPixels = 0;
        var maxDelta = 0;
        long sumDelta = 0;
        byte[]? diffPixels = string.IsNullOrWhiteSpace(diffOutputPath) ? null : new byte[basePixels.Length];

        for (var i = 0; i < basePixels.Length; i += 4)
        {
            var db = Math.Abs(basePixels[i] - newPixels[i]);
            var dg = Math.Abs(basePixels[i + 1] - newPixels[i + 1]);
            var dr = Math.Abs(basePixels[i + 2] - newPixels[i + 2]);
            var pxMax = Math.Max(dr, Math.Max(dg, db));
            if (pxMax > maxDelta)
            {
                maxDelta = pxMax;
            }

            sumDelta += pxMax;
            if (pxMax > channelTolerance)
            {
                changedPixels++;
                if (diffPixels is not null)
                {
                    diffPixels[i] = 40;
                    diffPixels[i + 1] = 40;
                    diffPixels[i + 2] = 255;
                    diffPixels[i + 3] = 255;
                }
            }
            else if (diffPixels is not null)
            {
                diffPixels[i] = (byte)(newPixels[i] / 3);
                diffPixels[i + 1] = (byte)(newPixels[i + 1] / 3);
                diffPixels[i + 2] = (byte)(newPixels[i + 2] / 3);
                diffPixels[i + 3] = 255;
            }
        }

        if (diffPixels is not null && !string.IsNullOrWhiteSpace(diffOutputPath))
        {
            var fullDiff = Path.GetFullPath(diffOutputPath);
            var dir = Path.GetDirectoryName(fullDiff);
            if (!string.IsNullOrEmpty(dir))
            {
                Directory.CreateDirectory(dir);
            }

            using var stream = new InMemoryRandomAccessStream();
            var encoder = await BitmapEncoder.CreateAsync(BitmapEncoder.PngEncoderId, stream);
            encoder.SetPixelData(
                BitmapPixelFormat.Bgra8,
                BitmapAlphaMode.Ignore,
                (uint)bw,
                (uint)bh,
                96.0,
                96.0,
                diffPixels);
            await encoder.FlushAsync();
            stream.Seek(0);
            using var fs = File.Create(fullDiff);
            await stream.AsStreamForRead().CopyToAsync(fs);
        }

        var changedPct = totalPixels > 0 ? Math.Round(100.0 * changedPixels / totalPixels, 4) : 0.0;
        var meanDelta = totalPixels > 0 ? Math.Round((double)sumDelta / totalPixels, 4) : 0.0;

        return new JsonObject
        {
            ["ok"] = true,
            ["width"] = bw,
            ["height"] = bh,
            ["totalPixels"] = totalPixels,
            ["changedPixels"] = changedPixels,
            ["changedPercent"] = changedPct,
            ["maxChannelDelta"] = maxDelta,
            ["meanDelta"] = meanDelta,
            ["tolerance"] = channelTolerance,
        };
    }

    private static async Task<(int Width, int Height, byte[] Bgra)> ReadBgraAsync(string path)
    {
        var full = Path.GetFullPath(path);
        using var fs = File.OpenRead(full);
        using var stream = fs.AsRandomAccessStream();
        var decoder = await BitmapDecoder.CreateAsync(stream);
        var data = await decoder.GetPixelDataAsync(
            BitmapPixelFormat.Bgra8,
            BitmapAlphaMode.Ignore,
            new BitmapTransform(),
            ExifOrientationMode.IgnoreExifOrientation,
            ColorManagementMode.DoNotColorManage);
        return ((int)decoder.PixelWidth, (int)decoder.PixelHeight, data.DetachPixelData());
    }
}
