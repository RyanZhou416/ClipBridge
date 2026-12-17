using System.Buffers.Binary;
using System.IO.Compression;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Minimal dependency-free bitmap codec for clipboard images: wraps CF_DIB data
/// as a BMP file, reads bitmap dimensions, and encodes uncompressed 24/32-bit DIB
/// pixels as PNG so DIB-only clipboard sources can still round-trip through Core.
/// </summary>
internal static class DibImageCodec
{
    private const int FileHeaderSize = 14;

    private static readonly byte[] PngSignature = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

    private static readonly uint[] CrcTable = BuildCrcTable();

    public static (int Width, int Height)? ReadDimensions(byte[] dib)
    {
        if (dib.Length < 40) return null;
        var width = BinaryPrimitives.ReadInt32LittleEndian(dib.AsSpan(4, 4));
        var rawHeight = BinaryPrimitives.ReadInt32LittleEndian(dib.AsSpan(8, 4));
        var height = rawHeight < 0 ? -(long)rawHeight : rawHeight;
        return width > 0 && height > 0 && height <= int.MaxValue ? (width, (int)height) : null;
    }

    /// <summary>Adds a BMP file header to a DIB (CF_DIB / CF_DIBV5 payload).</summary>
    public static byte[]? WrapDibAsBmp(byte[] dib)
    {
        if (dib.Length < 40 || ReadDimensions(dib) is null) return null;
        var headerSize = BinaryPrimitives.ReadInt32LittleEndian(dib);
        if (headerSize < 40 || headerSize > dib.Length) return null;
        var bitCount = BinaryPrimitives.ReadUInt16LittleEndian(dib.AsSpan(14, 2));
        var compression = BinaryPrimitives.ReadUInt32LittleEndian(dib.AsSpan(16, 4));
        var paletteBytes = PaletteBytes(dib, headerSize, bitCount);
        if (compression == 3 && headerSize == 40) paletteBytes += 12;
        var offset = FileHeaderSize + headerSize + paletteBytes;
        if (offset > FileHeaderSize + dib.Length) offset = FileHeaderSize + headerSize;
        var bmp = new byte[FileHeaderSize + dib.Length];
        bmp[0] = (byte)'B';
        bmp[1] = (byte)'M';
        BinaryPrimitives.WriteInt32LittleEndian(bmp.AsSpan(2, 4), bmp.Length);
        BinaryPrimitives.WriteInt32LittleEndian(bmp.AsSpan(10, 4), offset);
        dib.CopyTo(bmp, FileHeaderSize);
        return bmp;
    }

    /// <summary>Returns the DIB slice of a BMP file (strips the 14-byte file header).</summary>
    public static byte[]? ExtractDib(byte[] imageBytes)
    {
        if (imageBytes.Length <= FileHeaderSize || imageBytes[0] != (byte)'B' || imageBytes[1] != (byte)'M')
        {
            return null;
        }

        if (imageBytes.Length < FileHeaderSize + 40) return null;
        var dib = new byte[imageBytes.Length - FileHeaderSize];
        imageBytes.AsSpan(FileHeaderSize).CopyTo(dib);
        return ReadDimensions(dib) is null ? null : dib;
    }

    /// <summary>
    /// Encodes a BI_RGB 24/32-bit or BI_BITFIELDS 32-bit DIB as PNG. Returns null for
    /// formats this minimal codec does not support (paletted, RLE, exotic masks).
    /// </summary>
    public static byte[]? TryEncodeDibToPng(byte[] dib)
    {
        if (dib.Length < 40) return null;
        if (ReadDimensions(dib) is not { } dimensions) return null;
        var headerSize = BinaryPrimitives.ReadInt32LittleEndian(dib);
        var width = dimensions.Width;
        var rawHeight = BinaryPrimitives.ReadInt32LittleEndian(dib.AsSpan(8, 4));
        var topDown = rawHeight < 0;
        var bitCount = BinaryPrimitives.ReadUInt16LittleEndian(dib.AsSpan(14, 2));
        var compression = BinaryPrimitives.ReadUInt32LittleEndian(dib.AsSpan(16, 4));
        if (headerSize < 40 || headerSize > dib.Length) return null;
        if (compression != 0 && compression != 3) return null;
        if (bitCount != 24 && bitCount != 32) return null;
        if (bitCount == 24 && compression != 0) return null;
        if (compression == 3 && !HasStandardBgraMasks(dib, headerSize)) return null;

        var pixelOffset = headerSize + (compression == 3 && headerSize == 40 ? 12 : 0);
        var bytesPerPixel = bitCount / 8;
        var stride = ((width * bytesPerPixel + 3) / 4) * 4;
        if (pixelOffset < 0 || (long)pixelOffset + (long)stride * dimensions.Height > dib.Length) return null;

        var alphaMask = compression == 3 ? ReadMasks(dib, headerSize).Alpha : 0xFF000000u;
        var alphaEligible = bitCount == 32 && (compression == 0 || alphaMask == 0xFF000000);
        var hasAlpha = alphaEligible && HasAlpha(dib, pixelOffset, stride, width, dimensions.Height);
        var colorType = hasAlpha ? (byte)6 : (byte)2;
        var channels = hasAlpha ? 4 : 3;
        var raw = new byte[(1 + width * channels) * dimensions.Height];
        var cursor = 0;
        for (var y = 0; y < dimensions.Height; y++)
        {
            raw[cursor++] = 0;
            var row = topDown ? y : dimensions.Height - 1 - y;
            var source = pixelOffset + row * stride;
            for (var x = 0; x < width; x++)
            {
                var p = source + x * bytesPerPixel;
                raw[cursor++] = dib[p + 2];
                raw[cursor++] = dib[p + 1];
                raw[cursor++] = dib[p];
                if (hasAlpha) raw[cursor++] = dib[p + 3];
            }
        }

        byte[] compressed;
        using (var memory = new MemoryStream())
        {
            using (var zlib = new ZLibStream(memory, CompressionLevel.Optimal, leaveOpen: true))
            {
                zlib.Write(raw);
            }

            compressed = memory.ToArray();
        }

        using var png = new MemoryStream();
        png.Write(PngSignature);
        Span<byte> ihdr = stackalloc byte[13];
        BinaryPrimitives.WriteInt32BigEndian(ihdr[..4], width);
        BinaryPrimitives.WriteInt32BigEndian(ihdr.Slice(4, 4), dimensions.Height);
        ihdr[8] = 8;
        ihdr[9] = colorType;
        WriteChunk(png, "IHDR", ihdr);
        WriteChunk(png, "IDAT", compressed);
        WriteChunk(png, "IEND", ReadOnlySpan<byte>.Empty);
        return png.ToArray();
    }

    private static (uint Red, uint Green, uint Blue, uint Alpha) ReadMasks(byte[] dib, int headerSize)
    {
        if (dib.Length < 52) return (0, 0, 0, 0);
        var red = BinaryPrimitives.ReadUInt32LittleEndian(dib.AsSpan(40, 4));
        var green = BinaryPrimitives.ReadUInt32LittleEndian(dib.AsSpan(44, 4));
        var blue = BinaryPrimitives.ReadUInt32LittleEndian(dib.AsSpan(48, 4));
        var alpha = headerSize >= 56 && dib.Length >= 56
            ? BinaryPrimitives.ReadUInt32LittleEndian(dib.AsSpan(52, 4))
            : 0u;
        return (red, green, blue, alpha);
    }

    private static bool HasStandardBgraMasks(byte[] dib, int headerSize)
    {
        var masks = ReadMasks(dib, headerSize);
        return masks.Red == 0x00FF0000 && masks.Green == 0x0000FF00 && masks.Blue == 0x000000FF
            && (masks.Alpha == 0 || masks.Alpha == 0xFF000000);
    }

    private static bool HasAlpha(byte[] dib, int pixelOffset, int stride, int width, int height)
    {
        for (var y = 0; y < height; y++)
        {
            var row = pixelOffset + y * stride;
            for (var x = 0; x < width; x++)
            {
                if (dib[row + x * 4 + 3] != 0) return true;
            }
        }

        return false;
    }

    private static int PaletteBytes(byte[] dib, int headerSize, int bitCount)
    {
        if (bitCount > 8) return 0;
        var used = BinaryPrimitives.ReadUInt32LittleEndian(dib.AsSpan(32, 4));
        var entries = used != 0 ? used : 1u << bitCount;
        var bytes = (long)entries * 4;
        return bytes > int.MaxValue - headerSize ? 0 : (int)bytes;
    }

    private static void WriteChunk(Stream output, string type, ReadOnlySpan<byte> data)
    {
        Span<byte> length = stackalloc byte[4];
        BinaryPrimitives.WriteInt32BigEndian(length, data.Length);
        output.Write(length);
        var typeBytes = new byte[4];
        for (var i = 0; i < 4; i++) typeBytes[i] = (byte)type[i];
        output.Write(typeBytes);
        output.Write(data);
        Span<byte> crc = stackalloc byte[4];
        BinaryPrimitives.WriteUInt32BigEndian(crc, Crc32(typeBytes, data));
        output.Write(crc);
    }

    private static uint Crc32(ReadOnlySpan<byte> type, ReadOnlySpan<byte> data)
    {
        var crc = 0xFFFFFFFFu;
        foreach (var value in type) crc = CrcTable[(crc ^ value) & 0xFF] ^ (crc >> 8);
        foreach (var value in data) crc = CrcTable[(crc ^ value) & 0xFF] ^ (crc >> 8);
        return ~crc;
    }

    private static uint[] BuildCrcTable()
    {
        var table = new uint[256];
        for (uint index = 0; index < 256; index++)
        {
            var value = index;
            for (var bit = 0; bit < 8; bit++)
            {
                value = (value & 1) != 0 ? 0xEDB88320u ^ (value >> 1) : value >> 1;
            }

            table[index] = value;
        }

        return table;
    }
}
