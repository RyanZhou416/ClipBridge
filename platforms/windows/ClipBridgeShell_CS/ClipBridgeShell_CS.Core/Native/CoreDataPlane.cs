using System.Runtime.InteropServices;
using System.Text;

namespace ClipBridgeShell_CS.Core.Native;

/// <summary>
/// C status codes exported by the hand-written <c>cb_data_*</c> surface.
/// </summary>
public enum CbDataStatus
{
    Ok = 0,
    InvalidArgument = 1,
    InvalidInstance = 2,
    NotReady = 3,
    NotFound = 4,
    Shutdown = 5,
    Busy = 6,
    TooLarge = 7,
    InvalidLease = 8,
    Io = 9,
    Internal = 10,
    Unsupported = 11,
    SliceTooLarge = 12,
}

public sealed class CbDataException : Exception
{
    public CbDataException(CbDataStatus status, string message)
        : base(message)
    {
        Status = status;
    }

    public CbDataStatus Status
    {
        get;
    }
}

/// <summary>
/// Managed projection of <c>CbBlobReceipt</c>.
/// </summary>
public sealed record DataBlobReceipt(ulong LeaseId, byte[] Blake3, ulong SizeBytes, bool Durable);

/// <summary>
/// Read-only path lease owned by Core. Disposing releases the lease; the raw path
/// pointer is never exposed to callers.
/// </summary>
public sealed class DataBlobLease : IDisposable
{
    private readonly ulong _instanceId;
    private int _released;

    internal DataBlobLease(ulong instanceId, ulong leaseId, string path, ulong sizeBytes)
    {
        _instanceId = instanceId;
        LeaseId = leaseId;
        Path = path;
        SizeBytes = sizeBytes;
    }

    public ulong LeaseId
    {
        get;
    }

    public string Path
    {
        get;
    }

    public ulong SizeBytes
    {
        get;
    }

    public bool IsReleased => Volatile.Read(ref _released) != 0;

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _released, 1) != 0)
        {
            return;
        }

        try
        {
            CoreDataPlane.ReleaseLease(_instanceId, LeaseId);
        }
        catch (CbDataException)
        {
            // The instance may already be shut down; release is best effort here.
        }
    }
}

/// <summary>
/// Thin wrapper over the five <c>cb_data_*</c> primitives declared in
/// <c>crates/cb_core_ffi/include/cb_data.h</c>. This is the only hand-written
/// native interop in the Windows shell.
/// </summary>
public static class CoreDataPlane
{
    public const uint OpenDefault = 0;

    public const uint OpenPreview = 1;

    private const string LibraryName = "cb_core_ffi";

    private const int HashBytes = 32;

    public static unsafe DataBlobReceipt IngestBytes(ulong instanceId, ReadOnlySpan<byte> data)
    {
        CbBlobReceipt receipt;
        int status;
        fixed (byte* pointer = data)
        {
            status = cb_data_ingest_bytes(instanceId, pointer, (ulong)data.Length, 0, out receipt);
        }

        Ensure(status, "cb_data_ingest_bytes");
        return ToReceipt(receipt);
    }

    public static unsafe DataBlobReceipt IngestFile(ulong instanceId, string absolutePath)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(absolutePath);
        var pathBytes = Encoding.UTF8.GetBytes(absolutePath);
        CbBlobReceipt receipt;
        int status;
        fixed (byte* pointer = pathBytes)
        {
            status = cb_data_ingest_file(
                instanceId,
                pointer,
                (ulong)pathBytes.Length,
                0,
                out receipt);
        }

        Ensure(status, "cb_data_ingest_file");
        return ToReceipt(receipt);
    }

    public static unsafe DataBlobLease OpenBlobPath(
        ulong instanceId,
        ReadOnlySpan<byte> blake3,
        uint flags = OpenDefault)
    {
        if (blake3.Length != HashBytes)
        {
            throw new CbDataException(
                CbDataStatus.InvalidArgument,
                "cb_data_open_blob_path requires a 32-byte BLAKE3 hash.");
        }

        CbBlobLease lease;
        int status;
        fixed (byte* pointer = blake3)
        {
            status = cb_data_open_blob_path(instanceId, pointer, flags, out lease);
        }

        Ensure(status, "cb_data_open_blob_path");
        if (lease.PathUtf8 == IntPtr.Zero || lease.PathLen > int.MaxValue)
        {
            throw new CbDataException(
                CbDataStatus.Internal,
                "cb_data_open_blob_path returned an invalid path.");
        }

        var path = Marshal.PtrToStringUTF8(lease.PathUtf8, (int)lease.PathLen);
        if (path is null)
        {
            throw new CbDataException(
                CbDataStatus.Internal,
                "cb_data_open_blob_path returned an undecodable path.");
        }

        return new DataBlobLease(instanceId, lease.LeaseId, path, lease.SizeBytes);
    }

    public static byte[] ReadSlice(ulong instanceId, ulong leaseId, ulong offset, ulong length)
    {
        var status = cb_data_read_slice(instanceId, leaseId, offset, length, out var slice);
        Ensure(status, "cb_data_read_slice");
        if (slice.Len == 0)
        {
            return [];
        }

        if (slice.Ptr == IntPtr.Zero || slice.Len > int.MaxValue)
        {
            throw new CbDataException(
                CbDataStatus.Internal,
                "cb_data_read_slice returned an invalid slice.");
        }

        var bytes = new byte[(int)slice.Len];
        Marshal.Copy(slice.Ptr, bytes, 0, bytes.Length);
        return bytes;
    }

    public static void ReleaseLease(ulong instanceId, ulong leaseId)
    {
        Ensure(cb_data_release_lease(instanceId, leaseId), "cb_data_release_lease");
    }

    private static void Ensure(int status, string operation)
    {
        if (status == (int)CbDataStatus.Ok)
        {
            return;
        }

        var code = status >= (int)CbDataStatus.Ok && status <= (int)CbDataStatus.SliceTooLarge
            ? (CbDataStatus)status
            : CbDataStatus.Internal;
        throw new CbDataException(code, $"{operation} failed with {code} ({status}).");
    }

    private static unsafe DataBlobReceipt ToReceipt(CbBlobReceipt receipt)
    {
        var hash = new byte[HashBytes];
        for (var index = 0; index < HashBytes; index++)
        {
            hash[index] = receipt.Blake3[index];
        }

        return new DataBlobReceipt(receipt.LeaseId, hash, receipt.SizeBytes, receipt.Durable != 0);
    }

    [DllImport(LibraryName, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
    private static extern unsafe int cb_data_ingest_bytes(
        ulong instanceId,
        byte* data,
        ulong length,
        uint flags,
        out CbBlobReceipt receipt);

    [DllImport(LibraryName, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
    private static extern unsafe int cb_data_ingest_file(
        ulong instanceId,
        byte* pathUtf8,
        ulong pathLength,
        uint flags,
        out CbBlobReceipt receipt);

    [DllImport(LibraryName, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
    private static extern unsafe int cb_data_open_blob_path(
        ulong instanceId,
        byte* blake3,
        uint flags,
        out CbBlobLease lease);

    [DllImport(LibraryName, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
    private static extern int cb_data_read_slice(
        ulong instanceId,
        ulong leaseId,
        ulong offset,
        ulong length,
        out CbSlice slice);

    [DllImport(LibraryName, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
    private static extern int cb_data_release_lease(ulong instanceId, ulong leaseId);

    [StructLayout(LayoutKind.Sequential)]
    private unsafe struct CbBlobReceipt
    {
        public ulong LeaseId;
        public fixed byte Blake3[HashBytes];
        public ulong SizeBytes;
        public byte Durable;
        public fixed byte Reserved[7];
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct CbBlobLease
    {
        public ulong LeaseId;
        public IntPtr PathUtf8;
        public ulong PathLen;
        public ulong SizeBytes;
        public uint Flags;
        public uint Reserved;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct CbSlice
    {
        public IntPtr Ptr;
        public ulong Len;
    }
}
