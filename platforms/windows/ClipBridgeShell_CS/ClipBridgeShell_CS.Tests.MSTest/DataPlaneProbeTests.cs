using System.Text;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Native;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class DataPlaneProbeTests
{
    [TestMethod]
    public async Task IngestBytesAndFile_OpenReadSliceAndRelease_RoundTrip()
    {
        using var temp = new TempDirectory();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        await host.InitializeAsync(ProbeHost.CreateProfile(ProbeHost.NewProfileId()));
        var instanceId = host.InstanceId;
        var dataRoot = host.Diagnostics.DataRoot;
        Assert.AreNotEqual(0UL, instanceId, "an initialized Core must expose a non-zero instance id");

        var empty = CoreDataPlane.IngestBytes(instanceId, ReadOnlySpan<byte>.Empty);
        Assert.AreNotEqual(0UL, empty.LeaseId, "empty ingest must return a lease");
        Assert.AreEqual(0UL, empty.SizeBytes, "empty ingest size");
        Assert.AreEqual(32, empty.Blake3.Length, "empty ingest must still return a 32-byte hash");
        Assert.IsTrue(empty.Durable, "empty ingest must be durable");

        var payload = Encoding.UTF8.GetBytes(string.Concat(
            Enumerable.Repeat("clipbridge-cb-data-roundtrip-payload", 24)));
        var bytesReceipt = CoreDataPlane.IngestBytes(instanceId, payload);
        Assert.AreNotEqual(0UL, bytesReceipt.LeaseId, "bytes ingest lease");
        Assert.AreNotEqual(empty.LeaseId, bytesReceipt.LeaseId, "ingest leases must be distinct");
        Assert.AreEqual((ulong)payload.Length, bytesReceipt.SizeBytes, "bytes ingest size");
        Assert.IsTrue(bytesReceipt.Durable, "bytes ingest must be durable");

        var payloadPath = Path.Combine(temp.Root, "payload.bin");
        await File.WriteAllBytesAsync(payloadPath, payload);
        var fileReceipt = CoreDataPlane.IngestFile(instanceId, payloadPath);
        Assert.AreEqual((ulong)payload.Length, fileReceipt.SizeBytes, "file ingest size");
        Assert.AreNotEqual(bytesReceipt.LeaseId, fileReceipt.LeaseId, "file ingest lease must be distinct");
        Assert.IsTrue(
            bytesReceipt.Blake3.AsSpan().SequenceEqual(fileReceipt.Blake3),
            "the same content must hash identically in both ingest paths");

        var lease = CoreDataPlane.OpenBlobPath(instanceId, bytesReceipt.Blake3);
        Assert.AreNotEqual(0UL, lease.LeaseId, "read lease");
        Assert.AreEqual((ulong)payload.Length, lease.SizeBytes, "read lease size");
        Assert.IsTrue(File.Exists(lease.Path), "the leased path must exist");
        Assert.IsTrue(
            lease.Path.StartsWith(dataRoot, StringComparison.OrdinalIgnoreCase),
            "the leased path must stay under the provided data root");

        var full = CoreDataPlane.ReadSlice(instanceId, lease.LeaseId, 0, (ulong)payload.Length);
        Assert.IsTrue(payload.AsSpan().SequenceEqual(full), "full slice must match the ingested bytes");

        var offsetSlice = CoreDataPlane.ReadSlice(instanceId, lease.LeaseId, 13, 41);
        Assert.IsTrue(
            offsetSlice.AsSpan().SequenceEqual(payload.AsSpan(13, 41)),
            "offset slice must match the requested range");

        var emptySlice = CoreDataPlane.ReadSlice(instanceId, lease.LeaseId, (ulong)payload.Length, 0);
        Assert.AreEqual(0, emptySlice.Length, "an empty slice at the end must be allowed");

        lease.Dispose();
        Assert.IsTrue(lease.IsReleased, "Dispose must mark the lease released");

        var released = Assert.Throws<CbDataException>(() =>
        {
            _ = CoreDataPlane.ReadSlice(instanceId, lease.LeaseId, 0, 1);
        });
        Assert.AreEqual(
            CbDataStatus.InvalidLease,
            released.Status,
            "reading a released lease must report InvalidLease");

        CoreDataPlane.ReleaseLease(instanceId, lease.LeaseId);
        CoreDataPlane.ReleaseLease(instanceId, lease.LeaseId);
        CoreDataPlane.ReleaseLease(instanceId, 9_999_999UL);

        var fileLease = CoreDataPlane.OpenBlobPath(instanceId, fileReceipt.Blake3);
        Assert.IsTrue(File.Exists(fileLease.Path), "the file-ingested blob must have a leased path");
        var fileContent = CoreDataPlane.ReadSlice(instanceId, fileLease.LeaseId, 0, fileLease.SizeBytes);
        Assert.IsTrue(payload.AsSpan().SequenceEqual(fileContent), "file-ingested content must round-trip");
        fileLease.Dispose();

        CoreDataPlane.ReleaseLease(instanceId, bytesReceipt.LeaseId);
        CoreDataPlane.ReleaseLease(instanceId, fileReceipt.LeaseId);
        CoreDataPlane.ReleaseLease(instanceId, empty.LeaseId);
        await host.ShutdownAsync();
    }

    [TestMethod]
    public async Task DataPlaneAfterShutdown_ReturnsInvalidInstance()
    {
        using var temp = new TempDirectory();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        await host.InitializeAsync(ProbeHost.CreateProfile(ProbeHost.NewProfileId()));
        var instanceId = host.InstanceId;

        var payload = Encoding.UTF8.GetBytes("clipbridge-data-plane-after-shutdown");
        var receipt = CoreDataPlane.IngestBytes(instanceId, payload);
        var payloadPath = Path.Combine(temp.Root, "after-shutdown.bin");
        await File.WriteAllBytesAsync(payloadPath, payload);

        await host.ShutdownAsync();
        Assert.AreEqual(CoreState.NotLoaded, host.State, "shutdown must return to NotLoaded");

        var ingestError = Assert.Throws<CbDataException>(() =>
        {
            _ = CoreDataPlane.IngestBytes(instanceId, payload);
        });
        Assert.AreEqual(
            CbDataStatus.InvalidInstance,
            ingestError.Status,
            "cb_data_ingest_bytes after shutdown");

        var fileError = Assert.Throws<CbDataException>(() =>
        {
            _ = CoreDataPlane.IngestFile(instanceId, payloadPath);
        });
        Assert.AreEqual(
            CbDataStatus.InvalidInstance,
            fileError.Status,
            "cb_data_ingest_file after shutdown");

        var openError = Assert.Throws<CbDataException>(() =>
        {
            _ = CoreDataPlane.OpenBlobPath(instanceId, receipt.Blake3);
        });
        Assert.AreEqual(
            CbDataStatus.InvalidInstance,
            openError.Status,
            "cb_data_open_blob_path after shutdown");

        var readError = Assert.Throws<CbDataException>(() =>
        {
            _ = CoreDataPlane.ReadSlice(instanceId, receipt.LeaseId, 0, 1);
        });
        Assert.AreEqual(
            CbDataStatus.InvalidInstance,
            readError.Status,
            "cb_data_read_slice after shutdown");

        var releaseError = Assert.Throws<CbDataException>(
            () => CoreDataPlane.ReleaseLease(instanceId, receipt.LeaseId));
        Assert.AreEqual(
            CbDataStatus.InvalidInstance,
            releaseError.Status,
            "cb_data_release_lease after shutdown");
    }
}
