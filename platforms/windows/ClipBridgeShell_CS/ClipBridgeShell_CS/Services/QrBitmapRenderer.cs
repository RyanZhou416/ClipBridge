using System.Runtime.InteropServices.WindowsRuntime;

using ClipBridgeShell_CS.Core.Services;

using Microsoft.UI.Xaml.Media.Imaging;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Renders a locally encoded <see cref="QrMatrix"/> into a pure black-and-white
/// BGRA32 <see cref="WriteableBitmap"/> with a white quiet zone. Performs no
/// network requests and requires no third-party packages.
/// </summary>
public static class QrBitmapRenderer
{
    public static WriteableBitmap Render(
        QrMatrix matrix,
        int pixelsPerModule = 6,
        int quietZoneModules = 4)
    {
        ArgumentNullException.ThrowIfNull(matrix);
        ArgumentOutOfRangeException.ThrowIfLessThanOrEqual(matrix.Size, 0, nameof(matrix));
        ArgumentOutOfRangeException.ThrowIfLessThanOrEqual(pixelsPerModule, 0, nameof(pixelsPerModule));
        ArgumentOutOfRangeException.ThrowIfLessThan(quietZoneModules, 0, nameof(quietZoneModules));

        var totalModules = checked(matrix.Size + (quietZoneModules * 2));
        var dimension = checked(totalModules * pixelsPerModule);
        var stride = checked(dimension * 4);
        var pixels = new byte[checked(stride * dimension)];

        // Fill the entire canvas (including the quiet zone) with opaque white (BGRA32).
        Array.Fill(pixels, (byte)0xFF);

        for (var y = 0; y < matrix.Size; y++)
        {
            var pixelYStart = (y + quietZoneModules) * pixelsPerModule;
            for (var x = 0; x < matrix.Size; x++)
            {
                if (!matrix.GetModule(x, y))
                {
                    continue;
                }

                var pixelXStart = (x + quietZoneModules) * pixelsPerModule;
                for (var dy = 0; dy < pixelsPerModule; dy++)
                {
                    var rowOffset = (pixelYStart + dy) * stride;
                    for (var dx = 0; dx < pixelsPerModule; dx++)
                    {
                        var offset = rowOffset + ((pixelXStart + dx) * 4);
                        pixels[offset] = 0x00;
                        pixels[offset + 1] = 0x00;
                        pixels[offset + 2] = 0x00;
                        pixels[offset + 3] = 0xFF;
                    }
                }
            }
        }

        var bitmap = new WriteableBitmap(dimension, dimension);
        using var stream = bitmap.PixelBuffer.AsStream();
        stream.Write(pixels, 0, pixels.Length);
        bitmap.Invalidate();
        return bitmap;
    }
}
