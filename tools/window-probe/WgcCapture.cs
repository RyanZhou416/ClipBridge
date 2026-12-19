using System.Runtime.InteropServices;
using System.Text.Json.Nodes;

using Windows.Graphics.Capture;
using Windows.Graphics.DirectX;
using Windows.Graphics.DirectX.Direct3D11;
using Windows.Graphics.Imaging;
using Windows.Storage.Streams;

namespace ClipBridge.WindowProbe;

/// <summary>
/// Single-window Windows.Graphics.Capture (WGC) frame grabber migrated from
/// Argus's window-probe. Captures ONLY the target HWND (even at HWND_BOTTOM
/// without activating or stealing foreground focus) and emits PNG + pixel stats.
/// </summary>
internal static class WgcCapture
{
    private static readonly Guid IidDxgiDevice = new("54EC77FA-1377-44E6-8C32-88FD5F44C84C");
    private static readonly Guid IidGraphicsCaptureItem = new("79C3F95B-31F7-4EC2-A464-632EF5D30760");
    private static readonly Guid IidGraphicsCaptureItemInterop = new("3628E81B-3CAC-4C60-B7F4-23CE0E0C3356");
    private const uint D3dDriverTypeHardware = 1;
    private const uint D3d11CreateDeviceBgraSupport = 0x20;
    private const uint D3d11SdkVersion = 7;

    public static async Task<JsonObject> CaptureWindowAsync(IntPtr hwnd, string outputPath, int timeoutMs)
    {
        if (hwnd == IntPtr.Zero)
        {
            throw new ArgumentException("HWND must be non-zero.", nameof(hwnd));
        }

        var (d3dDevice, d3dContext, winrtDevice) = CreateWinRtD3DDevice();
        try
        {
            var item = CreateCaptureItemForWindow(hwnd);
            var size = item.Size;
            if (size.Width <= 0 || size.Height <= 0)
            {
                throw new InvalidOperationException($"Target HWND has empty capture size {size.Width}x{size.Height}.");
            }

            using var framePool = Direct3D11CaptureFramePool.CreateFreeThreaded(
                winrtDevice,
                DirectXPixelFormat.B8G8R8A8UIntNormalized,
                1,
                size);
            using var session = framePool.CreateCaptureSession(item);
            TryDisableBorderAndCursor(session);

            var frameTcs = new TaskCompletionSource<SoftwareBitmap>(TaskCreationOptions.RunContinuationsAsynchronously);
            var captured = 0;
            framePool.FrameArrived += async (pool, _) =>
            {
                if (Interlocked.Exchange(ref captured, 1) != 0)
                {
                    return;
                }

                try
                {
                    using var frame = pool.TryGetNextFrame();
                    if (frame is null)
                    {
                        Interlocked.Exchange(ref captured, 0);
                        return;
                    }

                    var bitmap = await SoftwareBitmap.CreateCopyFromSurfaceAsync(frame.Surface);
                    frameTcs.TrySetResult(bitmap);
                }
                catch (Exception ex)
                {
                    frameTcs.TrySetException(ex);
                }
            };

            session.StartCapture();

            using var cts = new CancellationTokenSource(timeoutMs);
            var completed = await Task.WhenAny(frameTcs.Task, Task.Delay(Timeout.Infinite, cts.Token));
            if (completed != frameTcs.Task)
            {
                throw new TimeoutException($"WGC capture timed out after {timeoutMs} ms for HWND 0x{hwnd:X}.");
            }

            using var rawBitmap = await frameTcs.Task;
            using var bgra = rawBitmap.BitmapPixelFormat == BitmapPixelFormat.Bgra8
                ? rawBitmap
                : SoftwareBitmap.Convert(rawBitmap, BitmapPixelFormat.Bgra8, BitmapAlphaMode.Ignore);

            var width = bgra.PixelWidth;
            var height = bgra.PixelHeight;
            var pixels = CopyBgraPixels(bgra, width, height);

            var fullOut = Path.GetFullPath(outputPath);
            var dir = Path.GetDirectoryName(fullOut);
            if (!string.IsNullOrEmpty(dir))
            {
                Directory.CreateDirectory(dir);
            }

            using (var stream = new InMemoryRandomAccessStream())
            {
                var encoder = await BitmapEncoder.CreateAsync(BitmapEncoder.PngEncoderId, stream);
                encoder.SetPixelData(
                    BitmapPixelFormat.Bgra8,
                    BitmapAlphaMode.Ignore,
                    (uint)width,
                    (uint)height,
                    96.0,
                    96.0,
                    pixels);
                await encoder.FlushAsync();
                stream.Seek(0);
                using var fileStream = File.Create(fullOut);
                await stream.AsStreamForRead().CopyToAsync(fileStream);
            }

            var contrast = ComputePercentileContrast(pixels);
            var samples = SampleKeyRegions(pixels, width, height);

            return new JsonObject
            {
                ["ok"] = true,
                ["method"] = "wgc",
                ["path"] = fullOut,
                ["width"] = width,
                ["height"] = height,
                ["contrast"] = contrast,
                ["samples"] = samples,
            };
        }
        finally
        {
            winrtDevice.Dispose();
            if (d3dContext != IntPtr.Zero) { Marshal.Release(d3dContext); }
            if (d3dDevice != IntPtr.Zero) { Marshal.Release(d3dDevice); }
        }
    }

    private static unsafe byte[] CopyBgraPixels(SoftwareBitmap bgra, int width, int height)
    {
        var pixels = new byte[width * height * 4];
        using var buffer = bgra.LockBuffer(BitmapBufferAccessMode.Read);
        using var reference = buffer.CreateReference();
        var plane = buffer.GetPlaneDescription(0);
        var memoryAccess = WinRT.CastExtensions.As<IMemoryBufferByteAccess>(reference);
        memoryAccess.GetBuffer(out var dataPtr, out _);
        for (var y = 0; y < height; y++)
        {
            Marshal.Copy(
                (IntPtr)(dataPtr + plane.StartIndex + (y * plane.Stride)),
                pixels,
                y * width * 4,
                width * 4);
        }

        return pixels;
    }

    internal static int ComputePercentileContrast(byte[] bgra)
    {
        var histogram = new int[256];
        var count = bgra.Length / 4;
        if (count == 0)
        {
            return 0;
        }

        for (var i = 0; i < bgra.Length; i += 4)
        {
            var b = bgra[i];
            var g = bgra[i + 1];
            var r = bgra[i + 2];
            var y = ((54 * r) + (183 * g) + (19 * b)) >> 8;
            histogram[y]++;
        }

        var tail = count / 200;
        int RankLevel(int target)
        {
            var sum = 0;
            for (var level = 0; level < 256; level++)
            {
                sum += histogram[level];
                if (sum > target)
                {
                    return level;
                }
            }

            return 255;
        }

        return RankLevel(count - 1 - tail) - RankLevel(tail);
    }

    internal static async Task SaveBgraPngAsync(byte[] pixels, int width, int height, string outputPath)
    {
        var fullOut = Path.GetFullPath(outputPath);
        var dir = Path.GetDirectoryName(fullOut);
        if (!string.IsNullOrEmpty(dir))
        {
            Directory.CreateDirectory(dir);
        }

        using var stream = new InMemoryRandomAccessStream();
        var encoder = await BitmapEncoder.CreateAsync(BitmapEncoder.PngEncoderId, stream);
        encoder.SetPixelData(
            BitmapPixelFormat.Bgra8,
            BitmapAlphaMode.Ignore,
            (uint)width,
            (uint)height,
            96.0,
            96.0,
            pixels);
        await encoder.FlushAsync();
        stream.Seek(0);
        using var fileStream = File.Create(fullOut);
        await stream.AsStreamForRead().CopyToAsync(fileStream);
    }

    internal static JsonObject SampleKeyRegions(byte[] bgra, int width, int height)
    {
        JsonObject Sample(double nx, double ny)
        {
            var x = Math.Clamp((int)Math.Round(width * nx), 0, Math.Max(0, width - 1));
            var y = Math.Clamp((int)Math.Round(height * ny), 0, Math.Max(0, height - 1));
            var idx = ((y * width) + x) * 4;
            var b = bgra[idx];
            var g = bgra[idx + 1];
            var r = bgra[idx + 2];
            return new JsonObject
            {
                ["x"] = x,
                ["y"] = y,
                ["r"] = (int)r,
                ["g"] = (int)g,
                ["b"] = (int)b,
                ["hex"] = $"#{r:X2}{g:X2}{b:X2}",
            };
        }

        var leftPane = Sample(0.05, 0.50);
        var titleBar = Sample(0.35, 0.02);
        var rightMargin = Sample(0.96, 0.30);
        var maxDiffLeftVsRight = Math.Max(
            Math.Abs(leftPane["r"]!.GetValue<int>() - rightMargin["r"]!.GetValue<int>()),
            Math.Max(
                Math.Abs(leftPane["g"]!.GetValue<int>() - rightMargin["g"]!.GetValue<int>()),
                Math.Abs(leftPane["b"]!.GetValue<int>() - rightMargin["b"]!.GetValue<int>())));

        return new JsonObject
        {
            ["leftPane"] = leftPane,
            ["titleBar"] = titleBar,
            ["rightMargin"] = rightMargin,
            ["maxDeltaLeftPaneVsRightMargin"] = maxDiffLeftVsRight,
        };
    }

    private static void TryDisableBorderAndCursor(GraphicsCaptureSession session)
    {
        try { session.IsCursorCaptureEnabled = false; } catch (Exception) { }
        try { session.IsBorderRequired = false; } catch (Exception) { }
    }

    private static (IntPtr Device, IntPtr Context, IDirect3DDevice WinRtDevice) CreateWinRtD3DDevice()
    {
        var hr = D3D11CreateDevice(
            IntPtr.Zero,
            D3dDriverTypeHardware,
            IntPtr.Zero,
            D3d11CreateDeviceBgraSupport,
            IntPtr.Zero,
            0,
            D3d11SdkVersion,
            out var d3dDevice,
            out _,
            out var d3dContext);
        Marshal.ThrowExceptionForHR(hr);

        var dxgiGuid = IidDxgiDevice;
        hr = Marshal.QueryInterface(d3dDevice, in dxgiGuid, out var dxgiDevice);
        Marshal.ThrowExceptionForHR(hr);
        try
        {
            hr = CreateDirect3D11DeviceFromDXGIDevice(dxgiDevice, out var inspectable);
            Marshal.ThrowExceptionForHR(hr);
            try
            {
                var winrtDevice = WinRT.MarshalInterface<IDirect3DDevice>.FromAbi(inspectable);
                return (d3dDevice, d3dContext, winrtDevice);
            }
            finally
            {
                Marshal.Release(inspectable);
            }
        }
        finally
        {
            Marshal.Release(dxgiDevice);
        }
    }

    private static unsafe GraphicsCaptureItem CreateCaptureItemForWindow(IntPtr hwnd)
    {
        const string className = "Windows.Graphics.Capture.GraphicsCaptureItem";
        var hr = WindowsCreateString(className, (uint)className.Length, out var hstring);
        Marshal.ThrowExceptionForHR(hr);
        try
        {
            var interopIid = IidGraphicsCaptureItemInterop;
            hr = RoGetActivationFactory(hstring, in interopIid, out var factoryPtr);
            Marshal.ThrowExceptionForHR(hr);
            try
            {
                var vtable = *(IntPtr**)factoryPtr;
                var createForWindow = (delegate* unmanaged[Stdcall]<IntPtr, IntPtr, Guid*, IntPtr*, int>)vtable[3];
                var itemIid = IidGraphicsCaptureItem;
                IntPtr itemPtr = IntPtr.Zero;
                hr = createForWindow(factoryPtr, hwnd, &itemIid, &itemPtr);
                Marshal.ThrowExceptionForHR(hr);
                try
                {
                    return WinRT.MarshalInterface<GraphicsCaptureItem>.FromAbi(itemPtr);
                }
                finally
                {
                    Marshal.Release(itemPtr);
                }
            }
            finally
            {
                Marshal.Release(factoryPtr);
            }
        }
        finally
        {
            _ = WindowsDeleteString(hstring);
        }
    }

    [ComImport]
    [Guid("5B0D3235-4DBA-4D44-865E-8F1D0E4FD04D")]
    [InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IMemoryBufferByteAccess
    {
        unsafe void GetBuffer(out byte* buffer, out uint capacity);
    }

    [DllImport("d3d11.dll")]
    private static extern int D3D11CreateDevice(
        IntPtr pAdapter,
        uint driverType,
        IntPtr software,
        uint flags,
        IntPtr pFeatureLevels,
        uint featureLevels,
        uint sdkVersion,
        out IntPtr ppDevice,
        out uint pFeatureLevel,
        out IntPtr ppImmediateContext);

    [DllImport("d3d11.dll")]
    private static extern int CreateDirect3D11DeviceFromDXGIDevice(
        IntPtr dxgiDevice,
        out IntPtr graphicsDevice);

    [DllImport("api-ms-win-core-winrt-string-l1-1-0.dll", CharSet = CharSet.Unicode)]
    private static extern int WindowsCreateString(string sourceString, uint length, out IntPtr hstring);

    [DllImport("api-ms-win-core-winrt-string-l1-1-0.dll")]
    private static extern int WindowsDeleteString(IntPtr hstring);

    [DllImport("api-ms-win-core-winrt-l1-1-0.dll")]
    private static extern int RoGetActivationFactory(IntPtr activatableClassId, in Guid iid, out IntPtr factory);
}
