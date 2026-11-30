using System.Security;
using System.Text;
using System.Xml.Linq;

using ClipBridgeShell_CS.Core.Services;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// 本地化缓存同步的纯文件测试：全部路径来自 <see cref="TestDataDirectory"/> 的临时根，
/// 不读取/写入真实用户数据目录，也不启动 WinUI 本地化器。
/// </summary>
[TestClass]
public class LocalizedResourceCacheTests
{
    private const string AppVersion = "0.1.0";
    private const string LanguageEnglish = "en-US";
    private const string LanguageChinese = "zh-CN";
    private static readonly string Resw = LocalizedResourceCache.ResourceFileName;

    [TestMethod]
    public void Synchronize_WhenCacheMissing_CopiesBundledContentAndWritesStamp()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");
        var bundled = ResourceXml(
            ("Welcome.Title", "Welcome"),
            ("Logs.Title", "Logs"));

        var result = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageEnglish, Resw, bundled, AppVersion);

        Assert.IsTrue(result.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Created, result.Outcome);
        Assert.AreEqual(0, result.AddedKeyCount);

        var target = CachePath(stringsRoot, LanguageEnglish);
        Assert.IsTrue(File.Exists(target));
        Assert.AreEqual(bundled, File.ReadAllText(target));
        Assert.IsTrue(File.Exists(
            LocalizedResourceCache.GetCacheStampFilePath(stringsRoot, LanguageEnglish, Resw)));
        Assert.IsFalse(File.Exists(
            LocalizedResourceCache.GetLegacyVersionStampFilePath(stringsRoot, LanguageEnglish, Resw)));
    }

    [TestMethod]
    public void Synchronize_WhenBundleUnchanged_DoesNotRewriteCacheOrStamp()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");
        var bundled = ResourceXml(("Welcome.Title", "Welcome"));
        var first = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageEnglish, Resw, bundled, AppVersion);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Created, first.Outcome);

        var target = CachePath(stringsRoot, LanguageEnglish);
        var stamp = LocalizedResourceCache.GetCacheStampFilePath(stringsRoot, LanguageEnglish, Resw);
        var oldTimestamp = new DateTime(2001, 1, 1, 0, 0, 0, DateTimeKind.Utc);
        File.SetLastWriteTimeUtc(target, oldTimestamp);
        File.SetLastWriteTimeUtc(stamp, oldTimestamp);
        var targetBytes = File.ReadAllBytes(target);

        var second = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageEnglish, Resw, bundled, AppVersion);

        Assert.IsTrue(second.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.UpToDate, second.Outcome);
        Assert.AreEqual(0, second.AddedKeyCount);
        Assert.AreEqual(oldTimestamp, File.GetLastWriteTimeUtc(target), "缓存文件不得被重写");
        Assert.AreEqual(oldTimestamp, File.GetLastWriteTimeUtc(stamp), "版本戳不得被重写");
        CollectionAssert.AreEqual(targetBytes, File.ReadAllBytes(target));
    }

    [TestMethod]
    public void Synchronize_LegacySameVersionStamp_AddsOnlyMissingKeysAndKeepsUserEdits()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");

        // 典型现场：旧安装（只有 .version 戳、应用版本仍是 0.1.0），
        // 缓存里既有用户改过的译文，也有可能手工添加的自定义键。
        WriteCache(
            stringsRoot,
            LanguageChinese,
            ResourceXml(
                ("Welcome.Title", "欢迎（用户修改）"),
                ("User.Custom", "自定义")),
            legacyStampContent: AppVersion);

        var bundled = ResourceXml(
            ("Welcome.Title", "欢迎"),
            ("Logs.Title", "日志"),
            ("Logs.Empty", "暂无日志"));

        var result = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageChinese, Resw, bundled, AppVersion);

        Assert.IsTrue(result.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Merged, result.Outcome);
        Assert.AreEqual(2, result.AddedKeyCount);

        var target = CachePath(stringsRoot, LanguageChinese);
        Assert.AreEqual("欢迎（用户修改）", ReadValue(target, "Welcome.Title"));
        Assert.AreEqual("自定义", ReadValue(target, "User.Custom"));
        Assert.AreEqual("日志", ReadValue(target, "Logs.Title"));
        Assert.AreEqual("暂无日志", ReadValue(target, "Logs.Empty"));

        Assert.IsFalse(File.Exists(
            LocalizedResourceCache.GetLegacyVersionStampFilePath(stringsRoot, LanguageChinese, Resw)));
        Assert.IsTrue(File.Exists(
            LocalizedResourceCache.GetCacheStampFilePath(stringsRoot, LanguageChinese, Resw)));
    }

    [TestMethod]
    public void Synchronize_WhenVersionUnchangedButBundleGainsKeys_UsesContentHashAndKeepsEdits()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");

        // 先同步旧随包内容（版本 0.1.0 不变），再模拟用户修改缓存中的译文。
        var bundleV1 = ResourceXml(("Welcome.Title", "Welcome"));
        var first = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageChinese, Resw, bundleV1, AppVersion);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Created, first.Outcome);

        var target = CachePath(stringsRoot, LanguageChinese);
        File.WriteAllText(
            target,
            ResourceXml(("Welcome.Title", "欢迎（用户修改）")),
            new UTF8Encoding(false));

        // 同一应用版本，只给随包资源新增键。仅比较应用版本号的旧实现会跳过，
        // 内容哈希必须让这次同步仍然补齐新键。
        var bundleV2 = ResourceXml(
            ("Welcome.Title", "欢迎"),
            ("Logs.Title", "日志"));
        var second = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageChinese, Resw, bundleV2, AppVersion);

        Assert.IsTrue(second.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Merged, second.Outcome);
        Assert.AreEqual(1, second.AddedKeyCount);
        Assert.AreEqual("欢迎（用户修改）", ReadValue(target, "Welcome.Title"));
        Assert.AreEqual("日志", ReadValue(target, "Logs.Title"));
    }

    [TestMethod]
    public void Synchronize_WhenAppVersionChanges_MergesMissingKeysAndStillKeepsEdits()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");

        var bundleV1 = ResourceXml(
            ("Welcome.Title", "Welcome"),
            ("Logs.Title", "Logs"));
        var first = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageChinese, Resw, bundleV1, AppVersion);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Created, first.Outcome);

        var target = CachePath(stringsRoot, LanguageChinese);
        File.WriteAllText(
            target,
            ResourceXml(
                ("Welcome.Title", "用户译文"),
                ("Logs.Title", "用户日志")),
            new UTF8Encoding(false));

        var bundleV2 = ResourceXml(
            ("Welcome.Title", "Welcome"),
            ("Logs.Title", "Logs"),
            ("Logs.Empty", "No logs"));
        var second = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageChinese, Resw, bundleV2, "0.2.0");

        Assert.IsTrue(second.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Merged, second.Outcome);
        Assert.AreEqual(1, second.AddedKeyCount);
        Assert.AreEqual("用户译文", ReadValue(target, "Welcome.Title"));
        Assert.AreEqual("用户日志", ReadValue(target, "Logs.Title"));

        var stampText = File.ReadAllText(
            LocalizedResourceCache.GetCacheStampFilePath(stringsRoot, LanguageChinese, Resw));
        StringAssert.Contains(stampText, "0.2.0");
    }

    [TestMethod]
    public void Synchronize_EnglishAndChinese_EachGetEveryBundledKeyWithoutCrossContamination()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");

        WriteCache(
            stringsRoot,
            LanguageChinese,
            ResourceXml(
                ("Welcome.Title", "欢迎（用户修改）"),
                ("User.Custom", "自定义")),
            legacyStampContent: AppVersion);

        var bundled = ResourceXml(
            ("Welcome.Title", "Welcome"),
            ("Logs.Title", "Logs"),
            ("Logs.Empty", "No logs"));
        var bundledNames = new HashSet<string>(
            new[] { "Welcome.Title", "Logs.Title", "Logs.Empty" },
            StringComparer.Ordinal);

        var english = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageEnglish, Resw, bundled, AppVersion);
        var chinese = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageChinese, Resw, bundled, AppVersion);

        Assert.AreEqual(LocalizedResourceCacheOutcome.Created, english.Outcome);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Merged, chinese.Outcome);

        var englishTarget = CachePath(stringsRoot, LanguageEnglish);
        var chineseTarget = CachePath(stringsRoot, LanguageChinese);
        Assert.IsTrue(
            bundledNames.SetEquals(ReadNames(englishTarget)),
            "英文缓存必须包含全部随包键");
        var chineseNames = ReadNames(chineseTarget);
        Assert.IsTrue(
            bundledNames.IsSubsetOf(chineseNames),
            "中文缓存也必须包含全部随包键（同时保留用户自定义键）");
        Assert.IsTrue(chineseNames.Contains("User.Custom"));

        Assert.AreEqual("Welcome", ReadValue(englishTarget, "Welcome.Title"));
        Assert.AreEqual("欢迎（用户修改）", ReadValue(chineseTarget, "Welcome.Title"));
        Assert.AreEqual("自定义", ReadValue(chineseTarget, "User.Custom"));
    }

    [TestMethod]
    public void Synchronize_LegacyStampMigration_DoesNotRewriteCacheWhenNoKeysAreMissing()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");
        var bundled = ResourceXml(
            ("Welcome.Title", "Welcome"),
            ("Logs.Title", "Logs"));
        WriteCache(stringsRoot, LanguageEnglish, bundled, legacyStampContent: AppVersion);

        var target = CachePath(stringsRoot, LanguageEnglish);
        var oldTimestamp = new DateTime(2002, 2, 2, 0, 0, 0, DateTimeKind.Utc);
        File.SetLastWriteTimeUtc(target, oldTimestamp);
        var before = File.ReadAllBytes(target);

        var result = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageEnglish, Resw, bundled, AppVersion);

        Assert.IsTrue(result.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.UpToDate, result.Outcome);
        Assert.AreEqual(oldTimestamp, File.GetLastWriteTimeUtc(target));
        CollectionAssert.AreEqual(before, File.ReadAllBytes(target));
        Assert.IsFalse(File.Exists(
            LocalizedResourceCache.GetLegacyVersionStampFilePath(stringsRoot, LanguageEnglish, Resw)));
        Assert.IsTrue(File.Exists(
            LocalizedResourceCache.GetCacheStampFilePath(stringsRoot, LanguageEnglish, Resw)));
    }

    [TestMethod]
    public void Synchronize_InvalidCachedXml_ReturnsFailureWithoutOverwritingCache()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");
        const string malformed = "<?xml version=\"1.0\" encoding=\"utf-8\"?><root><data name=\"A\"><value>x</value></data>";
        WriteCache(stringsRoot, LanguageChinese, malformed, legacyStampContent: AppVersion);

        var target = CachePath(stringsRoot, LanguageChinese);
        var before = File.ReadAllBytes(target);

        var result = LocalizedResourceCache.Synchronize(
            stringsRoot,
            LanguageChinese,
            Resw,
            ResourceXml(("A", "bundled value")),
            AppVersion);

        Assert.IsFalse(result.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Failed, result.Outcome);
        Assert.IsFalse(string.IsNullOrWhiteSpace(result.Error));
        CollectionAssert.AreEqual(before, File.ReadAllBytes(target), "损坏缓存不得被覆盖");
        Assert.IsTrue(File.Exists(
            LocalizedResourceCache.GetLegacyVersionStampFilePath(stringsRoot, LanguageChinese, Resw)),
            "失败时不应消费/删除旧版本戳");
        Assert.IsFalse(File.Exists(
            LocalizedResourceCache.GetCacheStampFilePath(stringsRoot, LanguageChinese, Resw)),
            "失败时不应写入新版本戳");
    }

    [TestMethod]
    public void Synchronize_BundledXmlWithDtd_IsRejectedWithoutWritingCache()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");
        const string dtdBundled =
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>" +
            "<!DOCTYPE root [<!ENTITY xxe SYSTEM \"file:///C:/Windows/win.ini\">]>" +
            "<root><data name=\"A\"><value>&xxe;</value></data></root>";

        var result = LocalizedResourceCache.Synchronize(
            stringsRoot, LanguageEnglish, Resw, dtdBundled, AppVersion);

        Assert.IsFalse(result.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Failed, result.Outcome);
        Assert.IsFalse(File.Exists(CachePath(stringsRoot, LanguageEnglish)));
        Assert.IsFalse(File.Exists(
            LocalizedResourceCache.GetCacheStampFilePath(stringsRoot, LanguageEnglish, Resw)));
    }

    [TestMethod]
    public void Synchronize_CachedXmlWithDtd_IsRejectedAndLeftUntouched()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");
        const string dtdCached =
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>" +
            "<!DOCTYPE root [<!ENTITY xxe SYSTEM \"file:///C:/Windows/win.ini\">]>" +
            "<root><data name=\"A\"><value>&xxe;</value></data></root>";
        WriteCache(stringsRoot, LanguageChinese, dtdCached, legacyStampContent: AppVersion);

        var target = CachePath(stringsRoot, LanguageChinese);
        var before = File.ReadAllBytes(target);

        var result = LocalizedResourceCache.Synchronize(
            stringsRoot,
            LanguageChinese,
            Resw,
            ResourceXml(("A", "bundled value")),
            AppVersion);

        Assert.IsFalse(result.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Failed, result.Outcome);
        CollectionAssert.AreEqual(before, File.ReadAllBytes(target));
        Assert.IsFalse(File.Exists(
            LocalizedResourceCache.GetCacheStampFilePath(stringsRoot, LanguageChinese, Resw)));
    }

    [TestMethod]
    public void Synchronize_InvalidBundledXml_LeavesExistingCacheUntouched()
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");
        var cached = ResourceXml(("A", "cached value"));
        WriteCache(stringsRoot, LanguageEnglish, cached);

        var target = CachePath(stringsRoot, LanguageEnglish);
        var before = File.ReadAllBytes(target);

        var result = LocalizedResourceCache.Synchronize(
            stringsRoot,
            LanguageEnglish,
            Resw,
            "<root><data name=\"A\"><value>broken</value></data>",
            AppVersion);

        Assert.IsFalse(result.Succeeded);
        Assert.AreEqual(LocalizedResourceCacheOutcome.Failed, result.Outcome);
        CollectionAssert.AreEqual(before, File.ReadAllBytes(target));
        Assert.IsFalse(File.Exists(
            LocalizedResourceCache.GetCacheStampFilePath(stringsRoot, LanguageEnglish, Resw)));
    }

    [TestMethod]
    [DataRow("<wrong />")]
    [DataRow("<root><data name=\"A\"><value>one</value></data><data name=\"A\"><value>two</value></data></root>")]
    [DataRow("<root><data name=\"A\" /></root>")]
    public void Synchronize_InvalidResourceShape_LeavesCacheUntouched(string invalidXml)
    {
        using var data = new TestDataDirectory(nameof(LocalizedResourceCacheTests));
        var stringsRoot = data.PathUnderRoot("Strings");
        WriteCache(stringsRoot, LanguageEnglish, ResourceXml(("Existing", "user translation")));
        var target = CachePath(stringsRoot, LanguageEnglish);
        var before = File.ReadAllBytes(target);

        var result = LocalizedResourceCache.Synchronize(stringsRoot, LanguageEnglish, Resw, invalidXml, AppVersion);

        Assert.IsFalse(result.Succeeded);
        CollectionAssert.AreEqual(before, File.ReadAllBytes(target));
    }

    private static string CachePath(string stringsRoot, string language)
    {
        return Path.Combine(stringsRoot, language, Resw);
    }

    private static void WriteCache(
        string stringsRoot,
        string language,
        string content,
        string? legacyStampContent = null)
    {
        var path = CachePath(stringsRoot, language);
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllText(path, content, new UTF8Encoding(false));

        if (legacyStampContent is not null)
        {
            File.WriteAllText(
                LocalizedResourceCache.GetLegacyVersionStampFilePath(stringsRoot, language, Resw),
                legacyStampContent,
                new UTF8Encoding(false));
        }
    }

    private static string ResourceXml(params (string Name, string Value)[] entries)
    {
        var builder = new StringBuilder();
        builder.Append("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<root>\n");
        foreach (var (name, value) in entries)
        {
            builder.Append("  <data name=\"")
                .Append(SecurityElement.Escape(name))
                .Append("\" xml:space=\"preserve\"><value>")
                .Append(SecurityElement.Escape(value))
                .Append("</value></data>\n");
        }

        builder.Append("</root>\n");
        return builder.ToString();
    }

    private static HashSet<string> ReadNames(string path)
    {
        var document = XDocument.Load(path);
        var names = new HashSet<string>(StringComparer.Ordinal);
        foreach (var data in document.Root!.Elements("data"))
        {
            var name = (string?)data.Attribute("name");
            if (!string.IsNullOrEmpty(name))
            {
                names.Add(name);
            }
        }

        return names;
    }

    private static string? ReadValue(string path, string name)
    {
        var document = XDocument.Load(path);
        return document.Root!.Elements("data")
            .FirstOrDefault(element => string.Equals(
                (string?)element.Attribute("name"), name, StringComparison.Ordinal))
            ?.Element("value")?.Value;
    }
}
