using System;
using System.Linq;
using ClipBridgeShell_CS.Models;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class LogDocumentProjectionTests
{
    private static readonly string[] EnglishLevels = ["Trace", "Debug", "Info", "Warn", "Error", "Critical", "Unknown"];
    private static readonly string[] ChineseLevels = ["跟踪", "调试", "信息", "警告", "错误", "严重", "未知"];

    [TestMethod]
    public void CrossRecordSelectionMatchesLfDocumentAndExcludesNextRecordAtBoundary()
    {
        var view = Build(Row(1, "测试 😀"), Row(2, "e\u0301 记录"), Row(3, "第三条"));
        var lines = view.GetLines();
        var start = lines[0].IndexOf("测试", StringComparison.Ordinal);
        var secondStart = lines[0].Length + 1;
        var thirdStart = secondStart + lines[1].Length + 1;
        var all = string.Join('\n', lines);

        Assert.AreEqual(all[start..thirdStart], view.GetSelectedText(start, thirdStart));
        CollectionAssert.AreEqual(new long[] { 1, 2 }, view.GetSelectedRows(start, thirdStart).Select(row => row.Id).ToArray());
        Assert.AreEqual("\n", view.GetSelectedText(lines[0].Length, secondStart));
        Assert.AreEqual(0, view.GetSelectedRows(lines[0].Length, secondStart).Count);
        Assert.AreEqual(2L, view.GetSelectedRows(start, start, secondStart).Single().Id);
        Assert.IsFalse(view.IsValidSelection(all.IndexOf("😀", StringComparison.Ordinal) + 1, thirdStart));
    }

    [TestMethod]
    public void PreviewCapDoesNotCutSurrogatePairsOrModifyOriginalRecord()
    {
        var row = Row(1, "x\r\ny\tz" + string.Concat(Enumerable.Repeat("😀", 600)));
        var view = Build(row);
        var preview = view.GetLines().Single();
        Assert.IsTrue(preview.Length <= LogDocumentProjection.MaxLineLength);
        StringAssert.Contains(preview, "x⏎⏎y⇥z");
        StringAssert.EndsWith(preview, "…");
        Assert.IsFalse(char.IsHighSurrogate(preview[^2]));
        Assert.IsTrue(row.Message.Length > LogDocumentProjection.MaxLineLength);
    }

    [TestMethod]
    public void FullRollingPatchPreservesStablePrefixAndFormatsOnlyAddedText()
    {
        var rows = Enumerable.Range(1, 5000).Select(id => Row(id, "message")).ToArray();
        var previous = Build(rows);
        var newRows = rows.Skip(40).Concat(Enumerable.Range(5001, 40).Select(id => Row(id, "new"))).ToArray();
        var next = LogDocumentProjection.Build(newRows, "en-US", EnglishLevels, previous);
        Assert.IsTrue(previous.TryGetTailPatch(next, out var remove, out var append));
        Assert.AreEqual(40, remove);
        Assert.AreEqual(40, append.Length);
        CollectionAssert.AreEqual(previous.GetLines(40).Concat(append).ToArray(), next.GetLines());
        Assert.AreEqual(1, next.FindLine(41));
        Assert.AreEqual(5000, next.FindLine(5040));
    }

    [TestMethod]
    public void LanguageOrMiddleEditsCannotBeMisrepresentedAsTailPatch()
    {
        var first = Row(1, "{\"en\":\"Connected\",\"zh-CN\":\"设备已连接\"}");
        var third = Row(3, "original");
        var english = Build(first, third);
        var chinese = LogDocumentProjection.Build([first, third], "zh-CN", ChineseLevels, english);
        Assert.IsFalse(english.TryGetTailPatch(chinese, out _, out _));
        StringAssert.Contains(chinese.GetLines()[0], "信息");
        StringAssert.Contains(chinese.GetLines()[0], "设备已连接");
        Assert.IsFalse(english.TryGetTailPatch(Build(first, Row(2, "middle"), third), out _, out _));
    }

    private static LogDocumentProjection Build(params LogRow[] rows) =>
        LogDocumentProjection.Build(rows, "en-US", EnglishLevels, LogDocumentProjection.Empty);

    private static LogRow Row(long id, string text) => new()
    {
        Id = id,
        Time_Unix = id,
        Level = 2,
        Component = "Core",
        Category = "Namespace.Example",
        Message = text
    };
}
