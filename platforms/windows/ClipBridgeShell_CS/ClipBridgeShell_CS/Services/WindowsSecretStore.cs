using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Byte-level secret backend. Implementations protect values with Windows DPAPI
/// (CurrentUser) and never persist plaintext.
/// </summary>
public interface ISecretBackend
{
    byte[]? Read(string targetName);

    void Write(string targetName, byte[] secret);

    void Delete(string targetName);
}

/// <summary>
/// Windows Credential Manager (generic credential) backend. The credential blob
/// holds only DPAPI ciphertext; the target name is the domain-separated entropy tag.
/// </summary>
public sealed class WindowsCredentialManagerBackend : ISecretBackend
{
    private const int CredTypeGeneric = 1;
    private const uint CredPersistLocalMachine = 2;
    private const int ErrorNotFound = 1168;

    public byte[]? Read(string targetName)
    {
        if (!CredRead(targetName, CredTypeGeneric, 0, out var pointer))
        {
            var error = Marshal.GetLastPInvokeError();
            if (error == ErrorNotFound)
            {
                return null;
            }

            throw new CryptographicException(
                $"Windows Credential Manager read failed (Win32 error {error}).");
        }

        try
        {
            var credential = Marshal.PtrToStructure<CredentialW>(pointer);
            if (credential.CredentialBlobSize == 0 || credential.CredentialBlob == IntPtr.Zero)
            {
                return null;
            }

            var protectedBytes = new byte[credential.CredentialBlobSize];
            Marshal.Copy(credential.CredentialBlob, protectedBytes, 0, protectedBytes.Length);
            return WindowsDpapi.Unprotect(protectedBytes, targetName);
        }
        finally
        {
            CredFree(pointer);
        }
    }

    public void Write(string targetName, byte[] secret)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(targetName);
        ArgumentNullException.ThrowIfNull(secret);
        var protectedBytes = WindowsDpapi.Protect(secret, targetName);
        var blob = Marshal.AllocHGlobal(protectedBytes.Length);
        try
        {
            Marshal.Copy(protectedBytes, 0, blob, protectedBytes.Length);
            var credential = new CredentialW
            {
                Type = CredTypeGeneric,
                TargetName = targetName,
                Comment = "ClipBridge protected secret",
                CredentialBlobSize = (uint)protectedBytes.Length,
                CredentialBlob = blob,
                Persist = CredPersistLocalMachine,
                UserName = "ClipBridge",
            };
            if (!CredWrite(ref credential, 0))
            {
                throw new CryptographicException(
                    $"Windows Credential Manager write failed (Win32 error {Marshal.GetLastPInvokeError()}).");
            }
        }
        finally
        {
            Marshal.FreeHGlobal(blob);
            CryptographicOperations.ZeroMemory(protectedBytes);
        }
    }

    public void Delete(string targetName)
    {
        if (CredDelete(targetName, CredTypeGeneric, 0))
        {
            return;
        }

        var error = Marshal.GetLastPInvokeError();
        if (error == ErrorNotFound)
        {
            return;
        }

        throw new CryptographicException(
            $"Windows Credential Manager delete failed (Win32 error {error}).");
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct CredentialW
    {
        public uint Flags;
        public uint Type;
        [MarshalAs(UnmanagedType.LPWStr)] public string? TargetName;
        [MarshalAs(UnmanagedType.LPWStr)] public string? Comment;
        public long LastWritten;
        public uint CredentialBlobSize;
        public IntPtr CredentialBlob;
        public uint Persist;
        public uint AttributeCount;
        public IntPtr Attributes;
        [MarshalAs(UnmanagedType.LPWStr)] public string? TargetAlias;
        [MarshalAs(UnmanagedType.LPWStr)] public string? UserName;
    }

    [DllImport("advapi32.dll", EntryPoint = "CredReadW", SetLastError = true, CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CredRead(string target, int type, int flags, out IntPtr credential);

    [DllImport("advapi32.dll", EntryPoint = "CredWriteW", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CredWrite(ref CredentialW credential, uint flags);

    [DllImport("advapi32.dll", EntryPoint = "CredDeleteW", SetLastError = true, CharSet = CharSet.Unicode)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CredDelete(string target, int type, int flags);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern void CredFree(IntPtr buffer);
}

/// <summary>
/// DPAPI ciphertext file backend for portable mode and isolated test directories.
/// File names are hashed target names; file content is 100% DPAPI ciphertext.
/// </summary>
public sealed class DpapiFileSecretBackend : ISecretBackend
{
    private readonly string _directory;

    public DpapiFileSecretBackend(string directory)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(directory);
        _directory = Path.GetFullPath(directory);
    }

    public byte[]? Read(string targetName)
    {
        var path = FilePath(targetName);
        return File.Exists(path)
            ? WindowsDpapi.Unprotect(File.ReadAllBytes(path), targetName)
            : null;
    }

    public void Write(string targetName, byte[] secret)
    {
        ArgumentNullException.ThrowIfNull(secret);
        Directory.CreateDirectory(_directory);
        var protectedBytes = WindowsDpapi.Protect(secret, targetName);
        var path = FilePath(targetName);
        var temporaryPath = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
        try
        {
            File.WriteAllBytes(temporaryPath, protectedBytes);
            File.Move(temporaryPath, path, overwrite: true);
        }
        finally
        {
            try
            {
                if (File.Exists(temporaryPath))
                {
                    File.Delete(temporaryPath);
                }
            }
            catch (IOException)
            {
                // Best-effort cleanup of the ciphertext temp file.
            }

            CryptographicOperations.ZeroMemory(protectedBytes);
        }
    }

    public void Delete(string targetName)
    {
        var path = FilePath(targetName);
        if (File.Exists(path))
        {
            File.Delete(path);
        }
    }

    private string FilePath(string targetName)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(targetName);
        var hash = SHA256.HashData(Encoding.UTF8.GetBytes(targetName));
        return Path.Combine(_directory, Convert.ToHexString(hash).ToLowerInvariant() + ".dpapi");
    }
}
