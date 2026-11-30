using System.Diagnostics;
using System.Security.Cryptography;
using System.Text;
using System.Xml;
using System.Xml.Linq;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// 随包 .resw 与用户数据目录中缓存副本的同步逻辑（无 UI、无全局路径依赖）。
///
/// 设计目标：
/// 1. 应用版本变化、甚至版本号保持不变但随包文案新增键时，缓存都能补齐新键；
/// 2. 缓存里已有的条目（包括用户手工修改过的翻译和自定义键）永不覆盖、永不删除；
/// 3. 随包内容没变时不做任何写入，避免每次启动重写 LocalFolder；
/// 4. 缓存 XML 损坏时只返回失败，交给调用方记录日志，绝不覆盖用户现有文件。
///
/// 版本戳同时记录应用版本和随包内容的 SHA-256，因此“版本号不变、只加文案键”的
/// 发布也能被识别。新的戳格式写成纯文本三行，旧版仅含应用版本号的
/// <c>.Resources.resw.&lt;language&gt;.version</c> 会被识别并迁移到新戳。
///
/// 行为取舍（与改动前的“版本变化就整体替换”不同）：本类在所有需要更新缓存的
/// 场景都只合并随包中存在、而缓存中缺失的 &lt;data name="..."&gt; 条目。这样即使
/// 应用版本变化，用户改过的翻译也不会丢失；代价是随包文案对已有键的修改不会
/// 自动覆盖缓存；用户已有译文可自行修订，本同步器只负责补齐新键。
/// </summary>
public static class LocalizedResourceCache
{
    /// <summary>WinUI3Localizer 使用的资源文件名。</summary>
    public const string ResourceFileName = "Resources.resw";

    private const string StampFormat = "cb-localized-resource-cache-v1";
    private static readonly UTF8Encoding Utf8NoBom = new(encoderShouldEmitUTF8Identifier: false);

    /// <summary>
    /// 将随包资源内容同步到 <paramref name="stringsDirectoryPath"/>/<paramref name="language"/>/
    /// <paramref name="resourceFileName"/>。
    /// </summary>
    /// <param name="stringsDirectoryPath">本地化缓存根目录（例如 &lt;dataRoot&gt;\Strings）。</param>
    /// <param name="language">语言目录名，例如 en-US、zh-CN。</param>
    /// <param name="resourceFileName">资源文件名，通常为 Resources.resw。</param>
    /// <param name="bundledResourceContent">随包资源的完整 XML 文本。</param>
    /// <param name="appVersion">应用版本号，用于版本戳。</param>
    /// <returns>同步结果；失败时保证不修改现有缓存。</returns>
    public static LocalizedResourceCacheResult Synchronize(
        string stringsDirectoryPath,
        string language,
        string resourceFileName,
        string bundledResourceContent,
        string appVersion)
    {
        if (string.IsNullOrWhiteSpace(stringsDirectoryPath))
        {
            throw new ArgumentException("Strings directory path must not be empty.", nameof(stringsDirectoryPath));
        }

        EnsureSafeFileNameComponent(language, nameof(language));
        EnsureSafeFileNameComponent(resourceFileName, nameof(resourceFileName));

        if (bundledResourceContent is null)
        {
            throw new ArgumentNullException(nameof(bundledResourceContent));
        }

        if (string.IsNullOrWhiteSpace(appVersion))
        {
            throw new ArgumentException("App version must not be empty.", nameof(appVersion));
        }

        try
        {
            var languageDirectory = Path.Combine(stringsDirectoryPath, language);
            Directory.CreateDirectory(languageDirectory);

            var targetPath = Path.Combine(languageDirectory, resourceFileName);
            var stampPath = GetCacheStampFilePath(stringsDirectoryPath, language, resourceFileName);
            var legacyStampPath = GetLegacyVersionStampFilePath(stringsDirectoryPath, language, resourceFileName);

            var contentHash = ComputeContentHash(bundledResourceContent);
            var expectedStamp = BuildStamp(appVersion, contentHash);

            // 快路径：缓存和版本戳都存在，且戳里的“应用版本 + 随包内容哈希”都匹配。
            // 这里仍然读取并校验缓存 XML，避免损坏的缓存被静默当成最新（不写任何文件）。
            if (File.Exists(targetPath) && File.Exists(stampPath)
                && StampMatches(File.ReadAllText(stampPath), appVersion, contentHash))
            {
                if (!TryLoadResourceXml(File.ReadAllText(targetPath), out _, out var cachedError))
                {
                    return LocalizedResourceCacheResult.Failed(
                        $"Cached resource '{targetPath}' is not valid XML: {cachedError}");
                }

                return LocalizedResourceCacheResult.UpToDate(0);
            }

            if (!TryLoadResourceXml(bundledResourceContent, out var bundledDocument, out var bundledError))
            {
                return LocalizedResourceCacheResult.Failed(
                    $"Bundled resource '{resourceFileName}' for '{language}' is not valid XML: {bundledError}");
            }

            // 缓存缺失：直接写入随包内容（这是唯一一次原样复制），并记录新戳。
            if (!File.Exists(targetPath))
            {
                WriteAtomically(targetPath, bundledResourceContent);
                File.WriteAllText(stampPath, expectedStamp, Utf8NoBom);
                TryDeleteLegacyStamp(legacyStampPath);
                return LocalizedResourceCacheResult.Created(0);
            }

            if (!TryLoadResourceXml(File.ReadAllText(targetPath), out var cachedDocument, out var cachedContentError))
            {
                // 不覆盖损坏的缓存：用户可能手工编辑过，保留现场并让调用方记录日志。
                return LocalizedResourceCacheResult.Failed(
                    $"Cached resource '{targetPath}' is not valid XML: {cachedContentError}");
            }

            var addedKeyCount = MergeMissingDataEntries(cachedDocument, bundledDocument);
            if (addedKeyCount > 0)
            {
                WriteAtomically(targetPath, SerializeDocument(cachedDocument));
            }

            // 即使没有新增键也刷新版本戳：下次启动即可走快路径，不再解析文件。
            File.WriteAllText(stampPath, expectedStamp, Utf8NoBom);
            TryDeleteLegacyStamp(legacyStampPath);

            return addedKeyCount > 0
                ? LocalizedResourceCacheResult.Merged(addedKeyCount)
                : LocalizedResourceCacheResult.UpToDate(0);
        }
        catch (Exception ex) when (ex is IOException
            or UnauthorizedAccessException
            or XmlException
            or CryptographicException)
        {
            return LocalizedResourceCacheResult.Failed(ex.Message);
        }
    }

    /// <summary>新版版本戳文件路径（内容：格式头、应用版本、随包内容 SHA-256）。</summary>
    public static string GetCacheStampFilePath(
        string stringsDirectoryPath,
        string language,
        string resourceFileName)
    {
        return Path.Combine(stringsDirectoryPath, $".{resourceFileName}.{language}.cache");
    }

    /// <summary>旧版版本戳文件路径（内容只有应用版本号）；同步成功后会删除。</summary>
    public static string GetLegacyVersionStampFilePath(
        string stringsDirectoryPath,
        string language,
        string resourceFileName)
    {
        return Path.Combine(stringsDirectoryPath, $".{resourceFileName}.{language}.version");
    }

    private static string ComputeContentHash(string content)
    {
        return Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(content)));
    }

    private static string BuildStamp(string appVersion, string contentHash)
    {
        return string.Join('\n', StampFormat, appVersion, contentHash, string.Empty);
    }

    private static bool StampMatches(string stampContent, string appVersion, string contentHash)
    {
        var lines = stampContent.Split('\n', StringSplitOptions.TrimEntries);
        return lines.Length >= 3
            && string.Equals(lines[0], StampFormat, StringComparison.Ordinal)
            && string.Equals(lines[1], appVersion, StringComparison.Ordinal)
            && string.Equals(lines[2], contentHash, StringComparison.Ordinal);
    }

    private static bool TryLoadResourceXml(string xml, out XDocument document, out string? error)
    {
        try
        {
            // DTD 一律禁止，且不给外部实体解析器：本地缓存/随包文件都不应包含 DOCTYPE。
            var settings = new XmlReaderSettings
            {
                DtdProcessing = DtdProcessing.Prohibit,
                XmlResolver = null,
                IgnoreWhitespace = false,
                IgnoreComments = false,
                CloseInput = true,
            };

            using var reader = XmlReader.Create(new StringReader(xml), settings);
            document = XDocument.Load(reader);
            if (document.Root is null || document.Root.Name != "root")
            {
                error = "The resource XML must have a root element named 'root'.";
                return false;
            }

            var names = new HashSet<string>(StringComparer.Ordinal);
            foreach (var entry in document.Root.Elements("data"))
            {
                var name = (string?)entry.Attribute("name");
                if (string.IsNullOrWhiteSpace(name) || !names.Add(name) || entry.Element("value") is null)
                {
                    error = "Resource entries require unique names and a value element.";
                    return false;
                }
            }

            error = null;
            return true;
        }
        catch (XmlException ex)
        {
            document = null!;
            error = ex.Message;
            return false;
        }
    }

    /// <summary>
    /// 只把随包中存在、按 name 在缓存中尚不存在的 data 条目追加到缓存。
    /// 已有条目（包括用户改过的值和自定义键）原样保留。
    /// </summary>
    private static int MergeMissingDataEntries(XDocument cachedDocument, XDocument bundledDocument)
    {
        var cachedRoot = cachedDocument.Root!;
        var bundledRoot = bundledDocument.Root!;

        var existingNames = new HashSet<string>(StringComparer.Ordinal);
        foreach (var data in cachedRoot.Elements("data"))
        {
            var name = (string?)data.Attribute("name");
            if (!string.IsNullOrEmpty(name))
            {
                existingNames.Add(name);
            }
        }

        var added = 0;
        foreach (var data in bundledRoot.Elements("data"))
        {
            var name = (string?)data.Attribute("name");
            if (string.IsNullOrEmpty(name) || !existingNames.Add(name))
            {
                continue;
            }

            // new XElement(...) 深拷贝整个条目（value/comment 及 xml:space 等属性）。
            cachedRoot.Add(new XElement(data));
            added++;
        }

        return added;
    }

    private static string SerializeDocument(XDocument document)
    {
        document.Declaration ??= new XDeclaration("1.0", "utf-8", null);

        var settings = new XmlWriterSettings
        {
            OmitXmlDeclaration = false,
            Indent = true,
            IndentChars = "  ",
            NewLineChars = "\r\n",
            Encoding = Utf8NoBom,
        };

        using var buffer = new MemoryStream();
        using (var writer = XmlWriter.Create(buffer, settings))
        {
            document.Save(writer);
        }

        return Utf8NoBom.GetString(buffer.ToArray());
    }

    private static void WriteAtomically(string path, string content)
    {
        var directory = Path.GetDirectoryName(path)
            ?? throw new IOException($"Cannot determine directory for '{path}'.");
        var tempPath = Path.Combine(directory, $".{Path.GetFileName(path)}.{Guid.NewGuid():N}.tmp");

        try
        {
            File.WriteAllText(tempPath, content, Utf8NoBom);
            File.Move(tempPath, path, overwrite: true);
        }
        finally
        {
            TryDeleteFile(tempPath);
        }
    }

    private static void TryDeleteLegacyStamp(string legacyStampPath)
    {
        TryDeleteFile(legacyStampPath);
    }

    private static void TryDeleteFile(string path)
    {
        try
        {
            if (File.Exists(path))
            {
                File.Delete(path);
            }
        }
        catch (IOException ex)
        {
            Debug.WriteLine($"[LocalizedResourceCache] Failed to delete '{path}': {ex.Message}");
        }
        catch (UnauthorizedAccessException ex)
        {
            Debug.WriteLine($"[LocalizedResourceCache] Failed to delete '{path}': {ex.Message}");
        }
    }

    private static void EnsureSafeFileNameComponent(string value, string parameterName)
    {
        if (string.IsNullOrWhiteSpace(value)
            || value.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0
            || value.Contains(Path.DirectorySeparatorChar)
            || value.Contains(Path.AltDirectorySeparatorChar)
            || value is "." or "..")
        {
            throw new ArgumentException($"'{value}' is not a valid file name component.", parameterName);
        }
    }
}

/// <summary>本地化资源缓存同步的结果分类。</summary>
public enum LocalizedResourceCacheOutcome
{
    /// <summary>缓存已是最新，或没有新增键；未重写资源文件。</summary>
    UpToDate,

    /// <summary>缓存文件原本不存在，已按随包内容创建。</summary>
    Created,

    /// <summary>缓存已存在，追加了至少一个随包中存在而缓存缺失的键。</summary>
    Merged,

    /// <summary>读取/解析/写入失败；现有缓存未被覆盖。</summary>
    Failed,
}

/// <summary>本地化资源缓存同步结果。</summary>
public sealed class LocalizedResourceCacheResult
{
    private LocalizedResourceCacheResult(
        LocalizedResourceCacheOutcome outcome,
        int addedKeyCount,
        string? error)
    {
        Outcome = outcome;
        AddedKeyCount = addedKeyCount;
        Error = error;
    }

    public LocalizedResourceCacheOutcome Outcome
    {
        get;
    }

    public int AddedKeyCount
    {
        get;
    }

    public string? Error
    {
        get;
    }

    public bool Succeeded => Outcome != LocalizedResourceCacheOutcome.Failed;

    internal static LocalizedResourceCacheResult UpToDate(int addedKeyCount)
    {
        return new LocalizedResourceCacheResult(LocalizedResourceCacheOutcome.UpToDate, addedKeyCount, null);
    }

    internal static LocalizedResourceCacheResult Created(int addedKeyCount)
    {
        return new LocalizedResourceCacheResult(LocalizedResourceCacheOutcome.Created, addedKeyCount, null);
    }

    internal static LocalizedResourceCacheResult Merged(int addedKeyCount)
    {
        return new LocalizedResourceCacheResult(LocalizedResourceCacheOutcome.Merged, addedKeyCount, null);
    }

    internal static LocalizedResourceCacheResult Failed(string error)
    {
        return new LocalizedResourceCacheResult(LocalizedResourceCacheOutcome.Failed, 0, error);
    }
}
