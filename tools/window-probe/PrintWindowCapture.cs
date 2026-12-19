using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text.Json.Nodes;

namespace ClipBridge.WindowProbe;

/// <summary>
/// Offscreen window capture via Win32 PrintWindow(PW_RENDERFULLCONTENT),
/// migrated from Argus's tools/window-probe/src/windows.rs fallback.
/// Works on hidden desktops (when called from a thread attached to that desktop)
/// and on headless CI runners where Windows.Graphics.Capture returns E_INVALIDARG.
/// </summary>
internal static class PrintWindowCapture
{
    private const uint PwRenderFullContent = 2;
    private const uint DibRgbColors = 0;
    private const uint BiRgb = 0;

    public static JsonObject CaptureWindow(IntPtr hwnd, string outputPath)
    {
        if (hwnd == IntPtr.Zero)
        {
            throw new ArgumentException("HWND must be non-zero.", nameof(hwnd));
        }

        if (!GetWindowRect(hwnd, out var rect))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "GetWindowRect failed.");
        }

        var width = rect.Right - rect.Left;
        var height = rect.Bottom - rect.Top;
        if (width <= 0 || height <= 0)
        {
            throw new InvalidOperationException($"Target HWND has empty rect {width}x{height}.");
        }

        var screenDc = GetDC(IntPtr.Zero);
        if (screenDc == IntPtr.Zero)
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "GetDC failed.");
        }

        var memDc = IntPtr.Zero;
        var dib = IntPtr.Zero;
        var prevObj = IntPtr.Zero;
        try
        {
            memDc = CreateCompatibleDC(screenDc);
            if (memDc == IntPtr.Zero)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateCompatibleDC failed.");
            }

            var bmi = new BitmapInfo
            {
                Header = new BitmapInfoHeader
                {
                    BiSize = (uint)Marshal.SizeOf<BitmapInfoHeader>(),
                    BiWidth = width,
                    BiHeight = -height, // top-down BGRA
                    BiPlanes = 1,
                    BiBitCount = 32,
                    BiCompression = BiRgb,
                },
            };

            dib = CreateDIBSection(memDc, ref bmi, DibRgbColors, out var bitsPtr, IntPtr.Zero, 0);
            if (dib == IntPtr.Zero || bitsPtr == IntPtr.Zero)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateDIBSection failed.");
            }

            prevObj = SelectObject(memDc, dib);
            if (!PrintWindow(hwnd, memDc, PwRenderFullContent))
            {
                // Retry with default flags if PW_RENDERFULLCONTENT fails.
                if (!PrintWindow(hwnd, memDc, 0))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "PrintWindow failed.");
                }
            }

            var pixels = new byte[width * height * 4];
            Marshal.Copy(bitsPtr, pixels, 0, pixels.Length);

            WgcCapture.SaveBgraPngAsync(pixels, width, height, outputPath).GetAwaiter().GetResult();

            var contrast = WgcCapture.ComputePercentileContrast(pixels);
            var samples = WgcCapture.SampleKeyRegions(pixels, width, height);
            return new JsonObject
            {
                ["ok"] = true,
                ["method"] = "print",
                ["path"] = Path.GetFullPath(outputPath),
                ["width"] = width,
                ["height"] = height,
                ["contrast"] = contrast,
                ["samples"] = samples,
            };
        }
        finally
        {
            if (prevObj != IntPtr.Zero && memDc != IntPtr.Zero) { _ = SelectObject(memDc, prevObj); }
            if (dib != IntPtr.Zero) { _ = DeleteObject(dib); }
            if (memDc != IntPtr.Zero) { _ = DeleteDC(memDc); }
            _ = ReleaseDC(IntPtr.Zero, screenDc);
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct NativeRect
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BitmapInfoHeader
    {
        public uint BiSize;
        public int BiWidth;
        public int BiHeight;
        public ushort BiPlanes;
        public ushort BiBitCount;
        public uint BiCompression;
        public uint BiSizeImage;
        public int BiXPelsPerMeter;
        public int BiYPelsPerMeter;
        public uint BiClrUsed;
        public uint BiClrImportant;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BitmapInfo
    {
        public BitmapInfoHeader Header;
        public uint Color0;
    }

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetWindowRect(IntPtr hWnd, out NativeRect lpRect);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr GetDC(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern int ReleaseDC(IntPtr hWnd, IntPtr hDC);

    [DllImport("gdi32.dll", SetLastError = true)]
    private static extern IntPtr CreateCompatibleDC(IntPtr hdc);

    [DllImport("gdi32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool DeleteDC(IntPtr hdc);

    [DllImport("gdi32.dll")]
    private static extern IntPtr SelectObject(IntPtr hdc, IntPtr hgdiobj);

    [DllImport("gdi32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool DeleteObject(IntPtr hObject);

    [DllImport("gdi32.dll", SetLastError = true)]
    private static extern IntPtr CreateDIBSection(
        IntPtr hdc,
        ref BitmapInfo pbmi,
        uint usage,
        out IntPtr ppvBits,
        IntPtr hSection,
        uint offset);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool PrintWindow(IntPtr hwnd, IntPtr hdcBlt, uint nFlags);
}
