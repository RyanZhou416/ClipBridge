using ClipBridgeShell_CS.Models;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public class LogLocalizationTests
{
    private const string BilingualMessage = "{\"en\":\"Device connected\",\"zh-CN\":\"设备已连接\"}";

    [TestMethod]
    [DataRow("en")]
    [DataRow("en-US")]
    [DataRow("en-GB")]
    [DataRow("EN-us")]
    public void EnglishAliases_ResolveEnglishMessage(string language)
    {
        var row = new LogRow { Message = BilingualMessage };
        Assert.AreEqual("Device connected", row.GetMessageForLanguage(language));
    }

    [TestMethod]
    [DataRow("zh")]
    [DataRow("zh-CN")]
    [DataRow("zh-Hans")]
    [DataRow("ZH-cn")]
    public void ChineseAliases_ResolveChineseMessage(string language)
    {
        var row = new LogRow { Message = BilingualMessage };
        Assert.AreEqual("设备已连接", row.GetMessageForLanguage(language));
    }

    [TestMethod]
    [DataRow(null)]
    [DataRow("")]
    [DataRow("fr-FR")]
    public void MissingOrUnsupportedLanguage_FallsBackToEnglish(string? language)
    {
        var row = new LogRow { Message = BilingualMessage };
        Assert.AreEqual("Device connected", row.GetMessageForLanguage(language));
    }

    [TestMethod]
    public void MissingChineseTranslation_FallsBackWithoutShowingTranslationJson()
    {
        var row = new LogRow { Message = "{\"en\":\"Connection failed\"}" };
        Assert.AreEqual("Connection failed", row.GetMessageForLanguage("zh-CN"));
    }

    [TestMethod]
    [DataRow("已经由 Rust 选出的中文消息")]
    [DataRow("An already localized Rust message")]
    [DataRow("")]
    [DataRow("{malformed")]
    [DataRow("{\"error\":\"ordinary structured content, not translations\"}")]
    public void PlainAndNonTranslationMessages_AreNotReplaced(string message)
    {
        var row = new LogRow { Message = message };
        Assert.AreEqual(message, row.GetMessageForLanguage("zh-CN"));
        Assert.AreEqual(message, row.GetMessageForLanguage("en-US"));
    }

    [TestMethod]
    public void ResolvingLanguages_DoesNotMutateRawRecordOrExceptionProperties()
    {
        var row = new LogRow
        {
            Id = 42,
            Message = BilingualMessage,
            Exception = "Synthetic exception\n at Example.Run()",
            Props_Json = "{\"peer_id\":\"synthetic\"}",
            Category = "Example.Network",
            Component = "Core"
        };
        Assert.AreEqual("设备已连接", row.GetMessageForLanguage("zh-CN"));
        Assert.AreEqual("Device connected", row.GetMessageForLanguage("en-US"));
        Assert.AreEqual(BilingualMessage, row.Message);
        Assert.AreEqual("Synthetic exception\n at Example.Run()", row.Exception);
        Assert.AreEqual("{\"peer_id\":\"synthetic\"}", row.Props_Json);
        Assert.AreEqual(42L, row.Id);
    }
}
