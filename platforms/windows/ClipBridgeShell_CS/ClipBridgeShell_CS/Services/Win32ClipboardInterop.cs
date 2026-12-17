using System.Runtime.InteropServices;
using System.Text;

namespace ClipBridgeShell_CS.Services;

// Thin AOT-safe P/Invoke wrapper around every Windows clipboard API.
// Only ClipboardAdapter may call into this type.
internal static class Win32ClipboardInterop
{
    public const uint WmClipboardUpdate = 0x031D;
    public const uint CfDib = 8;
    public const uint CfUnicodeText = 13;
    public const uint CfHdrop = 15;
    public const uint CfDibV5 = 17;

    private const uint GmemMoveable = 0x0002;
    private const uint GmemZeroInit = 0x0040;
    private const int GwlWndProc = -4;
    private const int MaxFormatNameChars = 256;
    private const uint AllFilesIndex = 0xFFFFFFFF;

    public delegate IntPtr WndProcDelegate(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);

    public static bool AddListener(IntPtr hwnd) => AddClipboardFormatListener(hwnd);
    public static bool RemoveListener(IntPtr hwnd) => RemoveClipboardFormatListener(hwnd);
    public static bool Open(IntPtr ownerHwnd) => OpenClipboard(ownerHwnd);
    public static void Close() => CloseClipboard();
    public static bool Empty() => EmptyClipboard();
    public static bool IsAvailable(uint format) => IsClipboardFormatAvailable(format);
    public static uint SequenceNumber() => GetClipboardSequenceNumber();
    public static uint RegisterFormat(string name) => RegisterClipboardFormatW(name);

    public static IntPtr InstallSubclass(IntPtr hwnd, WndProcDelegate handler, out IntPtr previous)
    {
        var hook = Marshal.GetFunctionPointerForDelegate(handler);
        previous = SetWindowLongPtr(hwnd, GwlWndProc, hook);
        return previous;
    }

    public static void RestoreSubclass(IntPtr hwnd, IntPtr previous)
    {
        if (previous != IntPtr.Zero) SetWindowLongPtr(hwnd, GwlWndProc, previous);
    }

    public static IntPtr CallPrevious(IntPtr previous, IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam) =>
        previous == IntPtr.Zero ? IntPtr.Zero : CallWindowProcW(previous, hwnd, message, wParam, lParam);

    public static List<string> ReadFormatNames()
    {
        var names = new List<string>();
        uint format = 0;
        while ((format = EnumClipboardFormats(format)) != 0)
        {
            var builder = new StringBuilder(MaxFormatNameChars);
            var length = GetClipboardFormatNameW(format, builder, builder.Capacity);
            if (length > 0) names.Add(builder.ToString(0, length));
        }

        return names;
    }

    public static uint? ReadDword(uint format)
    {
        var handle = GetClipboardData(format);
        if (handle == IntPtr.Zero || GlobalSize(handle).ToUInt64() < 4) return null;
        var pointer = GlobalLock(handle);
        if (pointer == IntPtr.Zero) return null;
        try
        {
            return unchecked((uint)Marshal.ReadInt32(pointer));
        }
        finally
        {
            GlobalUnlock(handle);
        }
    }

    public static string? ReadUnicodeText()
    {
        var handle = GetClipboardData(CfUnicodeText);
        var pointer = handle == IntPtr.Zero ? IntPtr.Zero : GlobalLock(handle);
        if (pointer == IntPtr.Zero) return null;
        try
        {
            var chars = (int)Math.Min(GlobalSize(handle).ToUInt64() / 2, int.MaxValue);
            if (chars <= 0) return null;
            var text = Marshal.PtrToStringUni(pointer, chars);
            var terminator = text?.IndexOf('\0') ?? -1;
            return terminator >= 0 ? text![..terminator] : text;
        }
        finally
        {
            GlobalUnlock(handle);
        }
    }

    public static byte[]? ReadBytes(uint format)
    {
        var handle = GetClipboardData(format);
        if (handle == IntPtr.Zero) return null;
        var size = GlobalSize(handle).ToUInt64();
        if (size == 0 || size > int.MaxValue) return null;
        var pointer = GlobalLock(handle);
        if (pointer == IntPtr.Zero) return null;
        try
        {
            var bytes = new byte[(int)size];
            Marshal.Copy(pointer, bytes, 0, bytes.Length);
            return bytes;
        }
        finally
        {
            GlobalUnlock(handle);
        }
    }

    public static string[]? ReadFileDropPaths()
    {
        var handle = GetClipboardData(CfHdrop);
        if (handle == IntPtr.Zero) return null;
        var count = DragQueryFileW(handle, AllFilesIndex, null, 0);
        if (count == 0) return null;
        var paths = new List<string>((int)Math.Min(count, 1024));
        for (uint index = 0; index < count; index++)
        {
            var length = DragQueryFileW(handle, index, null, 0);
            if (length == 0) continue;
            var builder = new StringBuilder((int)length + 1);
            if (DragQueryFileW(handle, index, builder, (uint)builder.Capacity) > 0)
            {
                paths.Add(builder.ToString());
            }
        }

        return paths.Count == 0 ? null : paths.ToArray();
    }

    public static bool WriteUnicodeText(string text)
    {
        ArgumentNullException.ThrowIfNull(text);
        return WriteBytes(CfUnicodeText, Encoding.Unicode.GetBytes(text + '\0'));
    }

    public static bool WriteBytes(uint format, byte[] data)
    {
        ArgumentNullException.ThrowIfNull(data);
        var handle = GlobalAlloc(GmemMoveable | GmemZeroInit, (nuint)Math.Max(data.Length, 1));
        var pointer = handle == IntPtr.Zero ? IntPtr.Zero : GlobalLock(handle);
        if (pointer == IntPtr.Zero)
        {
            if (handle != IntPtr.Zero) GlobalFree(handle);
            return false;
        }

        try
        {
            if (data.Length > 0) Marshal.Copy(data, 0, pointer, data.Length);
        }
        finally
        {
            GlobalUnlock(handle);
        }

        if (SetClipboardData(format, handle) == IntPtr.Zero)
        {
            GlobalFree(handle);
            return false;
        }

        // Ownership transfers to the clipboard; the handle must not be freed here.
        return true;
    }

    public static bool WriteFileDrop(IReadOnlyList<string> paths)
    {
        ArgumentNullException.ThrowIfNull(paths);
        if (paths.Count == 0) return false;
        var payload = new StringBuilder();
        foreach (var path in paths) payload.Append(path).Append('\0');
        payload.Append('\0');
        var textBytes = Encoding.Unicode.GetBytes(payload.ToString());
        var buffer = new byte[20 + textBytes.Length];
        BitConverter.TryWriteBytes(buffer.AsSpan(0, 4), 20); // pFiles (DROPFILES header size)
        BitConverter.TryWriteBytes(buffer.AsSpan(16, 4), 1); // fWide
        textBytes.CopyTo(buffer, 20);
        return WriteBytes(CfHdrop, buffer);
    }

    private static IntPtr SetWindowLongPtr(IntPtr hwnd, int index, IntPtr value) =>
        IntPtr.Size == 8
            ? SetWindowLongPtr64(hwnd, index, value)
            : new IntPtr(SetWindowLong32(hwnd, index, value.ToInt32()));

    // bool return values use the default 4-byte Win32 BOOL marshalling.
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool AddClipboardFormatListener(IntPtr hwnd);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool RemoveClipboardFormatListener(IntPtr hwnd);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool OpenClipboard(IntPtr hWndNewOwner);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool CloseClipboard();
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool EmptyClipboard();
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool IsClipboardFormatAvailable(uint format);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr GetClipboardData(uint format);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr SetClipboardData(uint format, IntPtr hMem);
    [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern uint RegisterClipboardFormatW(string formatName);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern uint GetClipboardSequenceNumber();
    [DllImport("user32.dll", SetLastError = true)]
    private static extern uint EnumClipboardFormats(uint format);
    [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern int GetClipboardFormatNameW(uint format, StringBuilder formatName, int maxCount);
    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW", SetLastError = true)]
    private static extern IntPtr SetWindowLongPtr64(IntPtr hwnd, int index, IntPtr newLong);
    [DllImport("user32.dll", EntryPoint = "SetWindowLongW", SetLastError = true)]
    private static extern int SetWindowLong32(IntPtr hwnd, int index, int newLong);
    [DllImport("user32.dll", EntryPoint = "CallWindowProcW")]
    private static extern IntPtr CallWindowProcW(
        IntPtr previousProc, IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr GlobalAlloc(uint flags, nuint bytes);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr GlobalLock(IntPtr handle);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GlobalUnlock(IntPtr handle);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern nuint GlobalSize(IntPtr handle);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr GlobalFree(IntPtr handle);
    [DllImport("shell32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern uint DragQueryFileW(IntPtr hDrop, uint fileIndex, StringBuilder? fileName, uint size);
}
