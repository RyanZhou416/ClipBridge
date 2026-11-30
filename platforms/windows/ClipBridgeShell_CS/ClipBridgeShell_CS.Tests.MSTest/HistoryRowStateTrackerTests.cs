using ClipBridgeShell_CS.Helpers;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class HistoryRowStateTrackerTests
{
    [TestMethod]
    public void LockChangeRefreshesOnlyPreviousAndNewLockedRows()
    {
        var tracker = new HistoryRowStateTracker();
        tracker.Reset("old", null);

        CollectionAssert.AreEqual(new[] { "old", "new" }, tracker.UpdateLockedItemId("new").ToArray());
    }

    [TestMethod]
    public void SelectionChangeRefreshesOnlyPreviousAndNewSelectedRows()
    {
        var tracker = new HistoryRowStateTracker();
        tracker.Reset(null, "first");

        CollectionAssert.AreEqual(new[] { "first", "second" }, tracker.UpdateSelectedItemId("second").ToArray());
    }

    [TestMethod]
    public void SettingAHighlightFromNoneRefreshesOnlyTheNewRow()
    {
        var tracker = new HistoryRowStateTracker();

        CollectionAssert.AreEqual(new[] { "locked" }, tracker.UpdateLockedItemId("locked").ToArray());
        CollectionAssert.AreEqual(new[] { "selected" }, tracker.UpdateSelectedItemId("selected").ToArray());
    }

    [TestMethod]
    public void RepeatingTheSameIdDoesNotRequestARefresh()
    {
        var tracker = new HistoryRowStateTracker();
        tracker.Reset("locked", "selected");

        Assert.AreEqual(0, tracker.UpdateLockedItemId("locked").Count);
        Assert.AreEqual(0, tracker.UpdateSelectedItemId("selected").Count);
    }

    [TestMethod]
    public void NullAndEmptyIdsAreTreatedAsNoHighlight()
    {
        var tracker = new HistoryRowStateTracker();
        tracker.Reset(null, null);

        Assert.AreEqual(0, tracker.UpdateLockedItemId(null).Count);
        Assert.AreEqual(0, tracker.UpdateLockedItemId(string.Empty).Count);

        tracker.Reset("item", null);
        CollectionAssert.AreEqual(new[] { "item" }, tracker.UpdateLockedItemId(string.Empty).ToArray());
    }

    [TestMethod]
    public void LockAndSelectionAreTrackedIndependently()
    {
        var tracker = new HistoryRowStateTracker();
        tracker.Reset("locked", "selected");

        CollectionAssert.AreEqual(new[] { "locked" }, tracker.UpdateLockedItemId(null).ToArray());
        CollectionAssert.AreEqual(new[] { "selected", "next" }, tracker.UpdateSelectedItemId("next").ToArray());
        CollectionAssert.AreEqual(new[] { "next" }, tracker.UpdateSelectedItemId(null).ToArray());
    }

    [TestMethod]
    public void ResetRefreshesBothHighlightedRowsWithoutDuplicates()
    {
        var tracker = new HistoryRowStateTracker();

        CollectionAssert.AreEqual(new[] { "same" }, tracker.Reset("same", "same").ToArray());
        CollectionAssert.AreEqual(new[] { "locked", "selected" }, tracker.Reset("locked", "selected").ToArray());
        Assert.AreEqual(0, tracker.Reset(null, null).Count);
    }
}
