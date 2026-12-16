using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Real Windows DPAPI protection in the CurrentUser scope, used by the M5.1
/// DeviceKey and local unlock credential stores. There is no plaintext fallback and
/// no secret ever reaches an exception message or a log.
/// </summary>
public static class WindowsDpapi
{
    private const int CryptProtectUiForbidden = 0x1;

    private const string EntropyPrefix = "clipbridge/dpapi:";

    public static byte[] Protect(ReadOnlySpan<byte> plaintext, string entropyTag)
    {
        var entropy = BuildEntropy(entropyTag);
        return Transform(plaintext, entropy, protect: true);
    }

    public static byte[] Unprotect(ReadOnlySpan<byte> protectedBytes, string entropyTag)
    {
        var entropy = BuildEntropy(entropyTag);
        return Transform(protectedBytes, entropy, protect: false);
    }

    private static byte[] BuildEntropy(string entropyTag)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(entropyTag);
        return Encoding.UTF8.GetBytes(EntropyPrefix + entropyTag);
    }

    private static byte[] Transform(ReadOnlySpan<byte> input, byte[] entropy, bool protect)
    {
        var inputBytes = input.ToArray();
        var inputHandle = GCHandle.Alloc(inputBytes, GCHandleType.Pinned);
        var entropyHandle = GCHandle.Alloc(entropy, GCHandleType.Pinned);
        DataBlob output = default;
        try
        {
            var inputBlob = new DataBlob
            {
                cbData = inputBytes.Length,
                pbData = inputHandle.AddrOfPinnedObject(),
            };
            var entropyBlob = new DataBlob
            {
                cbData = entropy.Length,
                pbData = entropyHandle.AddrOfPinnedObject(),
            };
            var succeeded = protect
                ? CryptProtectData(
                    ref inputBlob,
                    IntPtr.Zero,
                    ref entropyBlob,
                    IntPtr.Zero,
                    IntPtr.Zero,
                    CryptProtectUiForbidden,
                    out output)
                : CryptUnprotectData(
                    ref inputBlob,
                    IntPtr.Zero,
                    ref entropyBlob,
                    IntPtr.Zero,
                    IntPtr.Zero,
                    CryptProtectUiForbidden,
                    out output);
            if (!succeeded)
            {
                var win32Error = Marshal.GetLastPInvokeError();
                throw new CryptographicException(
                    $"Windows DPAPI {(protect ? "protection" : "unprotection")} failed (Win32 error {win32Error}).");
            }

            var result = new byte[output.cbData];
            Marshal.Copy(output.pbData, result, 0, result.Length);
            return result;
        }
        finally
        {
            if (output.pbData != IntPtr.Zero)
            {
                // Wipe the intermediate unmanaged buffer (plaintext for unprotect)
                // before handing it back to LocalFree.
                unsafe
                {
                    CryptographicOperations.ZeroMemory(
                        new Span<byte>((void*)output.pbData, output.cbData));
                }

                LocalFree(output.pbData);
            }

            if (protect)
            {
                CryptographicOperations.ZeroMemory(inputBytes);
            }

            inputHandle.Free();
            entropyHandle.Free();
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct DataBlob
    {
        public int cbData;
        public IntPtr pbData;
    }

    [DllImport("crypt32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CryptProtectData(
        ref DataBlob pDataIn,
        IntPtr szDataDescr,
        ref DataBlob pOptionalEntropy,
        IntPtr pvReserved,
        IntPtr pPromptStruct,
        int dwFlags,
        out DataBlob pDataOut);

    [DllImport("crypt32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CryptUnprotectData(
        ref DataBlob pDataIn,
        IntPtr ppszDataDescr,
        ref DataBlob pOptionalEntropy,
        IntPtr pvReserved,
        IntPtr pPromptStruct,
        int dwFlags,
        out DataBlob pDataOut);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr LocalFree(IntPtr hMem);
}
