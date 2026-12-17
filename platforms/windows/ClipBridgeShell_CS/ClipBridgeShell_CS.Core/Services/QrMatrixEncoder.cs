using System.Diagnostics.CodeAnalysis;
using System.Text;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>Immutable square QR Code module matrix produced by <see cref="QrMatrixEncoder"/>.</summary>
public sealed class QrMatrix
{
    private readonly bool[] _modules;

    internal QrMatrix(int version, int size, bool[] modules)
    {
        Version = version;
        Size = size;
        _modules = modules;
    }

    public int Size
    {
        get;
    }

    public int Version
    {
        get;
    }

    public bool GetModule(int x, int y)
    {
        ArgumentOutOfRangeException.ThrowIfGreaterThanOrEqual((uint)x, (uint)Size, nameof(x));
        ArgumentOutOfRangeException.ThrowIfGreaterThanOrEqual((uint)y, (uint)Size, nameof(y));
        return _modules[(y * Size) + x];
    }
}

/// <summary>
/// Zero-dependency, Native-AOT-safe ISO/IEC 18004 Byte-mode QR Code encoder
/// (ECC Level L, Versions 1..25). Rejects empty or oversized input without truncation.
/// </summary>
public static class QrMatrixEncoder
{
    public const int MaxUtf8Bytes = 1273;

    private const int MaxVersion = 25;
    private const int EccLevelLFormatBits = 1; // ISO/IEC 18004 Level L = 01

    private static readonly byte[] EccCodewordsPerBlockL =
    [
        0, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24,
        26, 30, 22, 24, 28, 30, 28, 28, 28, 28, 30, 30, 26,
    ];

    private static readonly byte[] NumErrorCorrectionBlocksL =
    [
        0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4,
        4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12,
    ];

    public static bool TryEncode(string text, [NotNullWhen(true)] out QrMatrix? matrix)
    {
        matrix = null;
        var byteCount = string.IsNullOrEmpty(text) ? 0 : Encoding.UTF8.GetByteCount(text);
        var version = byteCount is > 0 and <= MaxUtf8Bytes ? SelectVersion(byteCount) : 0;
        if (version == 0)
        {
            return false;
        }

        var allCodewords = AddEccAndInterleave(version, EncodeDataCodewords(version, Encoding.UTF8.GetBytes(text)));
        var size = (version * 4) + 17;
        var modules = new bool[size * size];
        var canvas = new QrCanvas(size, modules, new bool[size * size]);

        canvas.DrawFunctionPatterns(version);
        canvas.DrawCodewords(allCodewords);

        var bestMask = 0;
        var minPenalty = int.MaxValue;
        for (var mask = 0; mask < 8; mask++)
        {
            canvas.ApplyMask(mask);
            canvas.DrawFormatBits(mask);
            var penalty = canvas.ComputePenaltyScore();
            if (penalty < minPenalty)
            {
                minPenalty = penalty;
                bestMask = mask;
            }

            canvas.ApplyMask(mask);
        }

        canvas.ApplyMask(bestMask);
        canvas.DrawFormatBits(bestMask);
        matrix = new QrMatrix(version, size, modules);
        return true;
    }

    private static int SelectVersion(int byteCount)
    {
        for (var v = 1; v <= MaxVersion; v++)
        {
            if ((v <= 9 ? 12 : 20) + (byteCount * 8) <= GetNumDataCodewords(v) * 8)
            {
                return v;
            }
        }

        return 0;
    }

    private static int GetNumRawDataModules(int v)
    {
        var n = (v / 7) + 2;
        return ((((16 * v) + 128) * v) + 64)
            - (v >= 2 ? (((25 * n) - 10) * n) - 55 : 0)
            - (v >= 7 ? 36 : 0);
    }

    private static int GetNumDataCodewords(int v) =>
        (GetNumRawDataModules(v) / 8) - (EccCodewordsPerBlockL[v] * NumErrorCorrectionBlocksL[v]);

    private static byte[] EncodeDataCodewords(int version, byte[] utf8)
    {
        var dataCodewords = GetNumDataCodewords(version);
        var data = new byte[dataCodewords];
        var len = utf8.Length;
        var pos = version <= 9 ? 1 : 2;
        if (version <= 9)
        {
            data[0] = (byte)(0x40 | (len >> 4));
            data[1] = (byte)(len << 4);
        }
        else
        {
            data[0] = (byte)(0x40 | (len >> 12));
            data[1] = (byte)(len >> 4);
            data[2] = (byte)(len << 4);
        }

        for (var i = 0; i < len; i++)
        {
            data[pos++] |= (byte)(utf8[i] >> 4);
            data[pos] = (byte)(utf8[i] << 4);
        }

        var padByte = (byte)0xEC;
        for (var i = pos + 1; i < dataCodewords; i++)
        {
            data[i] = padByte;
            padByte = padByte == 0xEC ? (byte)0x11 : (byte)0xEC;
        }

        return data;
    }

    private static byte[] AddEccAndInterleave(int version, byte[] data)
    {
        var rawCodewords = GetNumRawDataModules(version) / 8;
        var numBlocks = (int)NumErrorCorrectionBlocksL[version];
        var blockEccLen = (int)EccCodewordsPerBlockL[version];
        var numShortBlocks = numBlocks - (rawCodewords % numBlocks);
        var shortDataLen = (rawCodewords / numBlocks) - blockEccLen;

        var rsDivisor = ReedSolomonDivisor(blockEccLen);
        var blockOffsets = new int[numBlocks];
        var blockLens = new int[numBlocks];
        var eccBlocks = new byte[numBlocks][];

        var offset = 0;
        for (var i = 0; i < numBlocks; i++)
        {
            var blockDataLen = shortDataLen + (i < numShortBlocks ? 0 : 1);
            blockOffsets[i] = offset;
            blockLens[i] = blockDataLen;
            eccBlocks[i] = ReedSolomonRemainder(data.AsSpan(offset, blockDataLen), rsDivisor);
            offset += blockDataLen;
        }

        var result = new byte[rawCodewords];
        var outIndex = 0;
        for (var col = 0; col <= shortDataLen; col++)
        {
            for (var b = 0; b < numBlocks; b++)
            {
                if (col < blockLens[b])
                {
                    result[outIndex++] = data[blockOffsets[b] + col];
                }
            }
        }

        for (var col = 0; col < blockEccLen; col++)
        {
            for (var b = 0; b < numBlocks; b++)
            {
                result[outIndex++] = eccBlocks[b][col];
            }
        }

        return result;
    }

    private static byte[] ReedSolomonDivisor(int degree)
    {
        var result = new byte[degree];
        result[degree - 1] = 1;
        var root = (byte)1;
        for (var i = 0; i < degree; i++)
        {
            for (var j = 0; j < degree; j++)
            {
                result[j] = (byte)(ReedSolomonMultiply(result[j], root) ^ (j + 1 < degree ? result[j + 1] : 0));
            }

            root = ReedSolomonMultiply(root, 0x02);
        }

        return result;
    }

    private static byte[] ReedSolomonRemainder(ReadOnlySpan<byte> data, byte[] divisor)
    {
        var result = new byte[divisor.Length];
        for (var d = 0; d < data.Length; d++)
        {
            var factor = (byte)(data[d] ^ result[0]);
            Buffer.BlockCopy(result, 1, result, 0, result.Length - 1);
            result[^1] = 0;
            for (var i = 0; i < divisor.Length; i++)
            {
                result[i] ^= ReedSolomonMultiply(divisor[i], factor);
            }
        }

        return result;
    }

    private static byte ReedSolomonMultiply(byte x, byte y)
    {
        var z = 0;
        for (var i = 7; i >= 0; i--)
        {
            z = (z << 1) ^ ((z >> 7) * 0x11D);
            z ^= ((y >> i) & 1) * x;
        }

        return (byte)z;
    }

    private static bool GetBit(int value, int bitIndex) => ((value >> bitIndex) & 1) != 0;

    private readonly ref struct QrCanvas(int size, bool[] modules, bool[] isFunction)
    {
        private readonly int _size = size;
        private readonly bool[] _modules = modules;
        private readonly bool[] _isFunction = isFunction;

        public void DrawFunctionPatterns(int version)
        {
            for (var i = 0; i < _size; i++)
            {
                SetFunction(6, i, (i & 1) == 0);
                SetFunction(i, 6, (i & 1) == 0);
            }

            DrawSquare(3, 3, 4);
            DrawSquare(_size - 4, 3, 4);
            DrawSquare(3, _size - 4, 4);

            if (version >= 2)
            {
                var n = (version / 7) + 2;
                var step = (((version * 4) + (n * 2) + 1) / ((n * 2) - 2)) * 2;
                var alignPos = new int[n];
                alignPos[0] = 6;
                for (var i = n - 1; i >= 1; i--)
                {
                    alignPos[i] = _size - 7 - ((n - 1 - i) * step);
                }

                for (var i = 0; i < n; i++)
                {
                    for (var j = 0; j < n; j++)
                    {
                        if ((i != 0 || j != 0) && (i != 0 || j != n - 1) && (i != n - 1 || j != 0))
                        {
                            DrawSquare(alignPos[i], alignPos[j], 2);
                        }
                    }
                }
            }

            DrawFormatBits(0);
            if (version >= 7)
            {
                var rem = version;
                for (var i = 0; i < 12; i++)
                {
                    rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
                }

                var bits = (version << 12) | rem;
                for (var i = 0; i < 18; i++)
                {
                    var bit = GetBit(bits, i);
                    SetFunction(_size - 11 + (i % 3), i / 3, bit);
                    SetFunction(i / 3, _size - 11 + (i % 3), bit);
                }
            }
        }

        public void DrawFormatBits(int mask)
        {
            var data = (EccLevelLFormatBits << 3) | mask;
            var rem = data;
            for (var i = 0; i < 10; i++)
            {
                rem = (rem << 1) ^ ((rem >> 9) * 0x537);
            }

            var bits = ((data << 10) | rem) ^ 0x5412;
            for (var i = 0; i < 15; i++)
            {
                var bit = GetBit(bits, i);
                var (x1, y1) = i < 6 ? (8, i) : i == 6 ? (8, 7) : i == 7 ? (8, 8) : i == 8 ? (7, 8) : (14 - i, 8);
                SetFunction(x1, y1, bit);
                var (x2, y2) = i < 8 ? (_size - 1 - i, 8) : (8, _size - 15 + i);
                SetFunction(x2, y2, bit);
            }

            SetFunction(8, _size - 8, true);
        }

        public void DrawCodewords(byte[] data)
        {
            var bitIndex = 0;
            var totalBits = data.Length * 8;
            for (var right = _size - 1; right >= 1; right -= 2)
            {
                if (right == 6)
                {
                    right = 5;
                }

                for (var vert = 0; vert < _size; vert++)
                {
                    var y = ((right + 1) & 2) == 0 ? _size - 1 - vert : vert;
                    for (var j = 0; j < 2; j++)
                    {
                        var idx = (y * _size) + right - j;
                        if (!_isFunction[idx] && bitIndex < totalBits)
                        {
                            _modules[idx] = GetBit(data[bitIndex >> 3], 7 - (bitIndex & 7));
                            bitIndex++;
                        }
                    }
                }
            }
        }

        public void ApplyMask(int mask)
        {
            for (var y = 0; y < _size; y++)
            {
                var row = y * _size;
                for (var x = 0; x < _size; x++)
                {
                    var idx = row + x;
                    var invert = mask switch
                    {
                        0 => ((x + y) & 1) == 0,
                        1 => (y & 1) == 0,
                        2 => x % 3 == 0,
                        3 => (x + y) % 3 == 0,
                        4 => (((x / 3) + (y / 2)) & 1) == 0,
                        5 => ((x * y) & 1) + ((x * y) % 3) == 0,
                        6 => ((((x * y) & 1) + ((x * y) % 3)) & 1) == 0,
                        _ => ((((x + y) & 1) + ((x * y) % 3)) & 1) == 0,
                    };
                    _modules[idx] ^= !_isFunction[idx] && invert;
                }
            }
        }

        public int ComputePenaltyScore()
        {
            var penalty = 0;
            var darkCount = 0;
            for (var i = 0; i < _size; i++)
            {
                penalty += ScoreLine(i * _size, 1, ref darkCount);
                var ignoredDark = 0;
                penalty += ScoreLine(i, _size, ref ignoredDark);
            }

            for (var y = 0; y < _size - 1; y++)
            {
                var row = y * _size;
                var next = row + _size;
                for (var x = 0; x < _size - 1; x++)
                {
                    var c = _modules[row + x];
                    penalty += c == _modules[row + x + 1] && c == _modules[next + x] && c == _modules[next + x + 1] ? 3 : 0;
                }
            }

            var total = _modules.Length;
            var k = ((Math.Abs((darkCount * 20) - (total * 10)) + total - 1) / total) - 1;
            return k > 0 ? penalty + (k * 10) : penalty;
        }

        private void DrawSquare(int cx, int cy, int radius)
        {
            for (var y = Math.Max(0, cy - radius); y <= Math.Min(_size - 1, cy + radius); y++)
            {
                for (var x = Math.Max(0, cx - radius); x <= Math.Min(_size - 1, cx + radius); x++)
                {
                    var dist = Math.Max(Math.Abs(x - cx), Math.Abs(y - cy));
                    SetFunction(x, y, radius == 4 ? dist != 2 && dist != 4 : dist != 1);
                }
            }
        }

        private int ScoreLine(int start, int step, ref int darkCount)
        {
            var penalty = 0;
            var runColor = _modules[start];
            var runLength = 1;
            var window = runColor ? 1 : 0;
            darkCount += runColor ? 1 : 0;

            for (var i = 1; i < _size; i++)
            {
                var color = _modules[start + (i * step)];
                darkCount += color ? 1 : 0;
                if (color == runColor)
                {
                    runLength++;
                    penalty += runLength == 5 ? 3 : runLength > 5 ? 1 : 0;
                }
                else
                {
                    runColor = color;
                    runLength = 1;
                }

                window = ((window << 1) | (color ? 1 : 0)) & 0x7FF;
                penalty += i >= 10 && (window == 0x5D0 || window == 0x05D) ? 40 : 0;
            }

            return penalty;
        }

        private void SetFunction(int x, int y, bool isDark)
        {
            var idx = (y * _size) + x;
            _modules[idx] = isDark;
            _isFunction[idx] = true;
        }
    }
}
