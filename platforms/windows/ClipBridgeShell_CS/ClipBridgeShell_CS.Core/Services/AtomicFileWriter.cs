using System.Text;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Collision-free atomic file replacement with orphan staging cleanup.
/// Writes to a freshly created sibling <c>&lt;name&gt;.&lt;pid&gt;-&lt;seq&gt;.tmp</c>
/// opened with <see cref="FileMode.CreateNew"/>, flushes to disk, and atomically
/// moves over the target path so concurrent writers or sudden power loss never
/// produce a truncated file.
/// </summary>
public static class AtomicFileWriter
{
    private static long _sequence;

    public static Task WriteAllTextAtomicAsync(
        string targetPath,
        string content,
        Encoding? encoding = null,
        CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(targetPath);
        ArgumentNullException.ThrowIfNull(content);
        var bytes = (encoding ?? new UTF8Encoding(encoderShouldEmitUTF8Identifier: false)).GetBytes(content);
        return WriteAllBytesAtomicAsync(targetPath, bytes, cancellationToken);
    }

    public static async Task WriteAllBytesAtomicAsync(
        string targetPath,
        ReadOnlyMemory<byte> bytes,
        CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(targetPath);
        var fullTarget = Path.GetFullPath(targetPath);
        var dir = Path.GetDirectoryName(fullTarget);
        if (!string.IsNullOrEmpty(dir))
        {
            Directory.CreateDirectory(dir);
        }

        var baseName = Path.GetFileName(fullTarget);
        var stagingPath = CreateUniqueStagingPath(dir ?? ".", baseName);
        var succeeded = false;
        try
        {
            await using (var stream = new FileStream(
                stagingPath,
                FileMode.CreateNew,
                FileAccess.Write,
                FileShare.None,
                bufferSize: 4096,
                useAsync: true))
            {
                await stream.WriteAsync(bytes, cancellationToken).ConfigureAwait(false);
                await stream.FlushAsync(cancellationToken).ConfigureAwait(false);
                stream.Flush(flushToDisk: true);
            }

            File.Move(stagingPath, fullTarget, overwrite: true);
            succeeded = true;
            SweepOrphanStaging(dir ?? ".", baseName, stagingPath);
        }
        finally
        {
            if (!succeeded)
            {
                try { File.Delete(stagingPath); } catch (IOException) { } catch (UnauthorizedAccessException) { }
            }
        }
    }

    private static string CreateUniqueStagingPath(string directory, string baseName)
    {
        var pid = Environment.ProcessId;
        for (var attempt = 0; attempt < 16; attempt++)
        {
            var seq = Interlocked.Increment(ref _sequence);
            var candidate = Path.Combine(directory, $"{baseName}.{pid}-{seq}.tmp");
            if (!File.Exists(candidate))
            {
                return candidate;
            }
        }

        return Path.Combine(directory, $"{baseName}.{pid}-{Guid.NewGuid():N}.tmp");
    }

    private static void SweepOrphanStaging(string directory, string baseName, string activePath)
    {
        try
        {
            var prefix = baseName + ".";
            foreach (var candidate in Directory.EnumerateFiles(directory, prefix + "*.tmp"))
            {
                if (string.Equals(candidate, activePath, StringComparison.OrdinalIgnoreCase))
                {
                    continue;
                }

                try { File.Delete(candidate); } catch (IOException) { } catch (UnauthorizedAccessException) { }
            }
        }
        catch (IOException)
        {
        }
        catch (UnauthorizedAccessException)
        {
        }
    }
}
