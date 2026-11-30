using System.Collections.Specialized;
using ClipBridgeShell_CS.Collections;
using ClipBridgeShell_CS.Core.Models.Events;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class HistoryPinningTests
{
    [TestMethod]
    public void PinningAndUnpinningLoadedRowMovesItWithoutResetOrDuplicates()
    {
        var source = new HistoryIncrementalCollection(null!); // No Core calls for pinning.
        var newest = Item("new", 300);
        var middle = Item("middle", 200);
        var oldest = Item("old", 100);
        source.Add(newest);
        source.Add(middle);
        source.Add(oldest);
        var changes = new List<NotifyCollectionChangedAction>();
        source.CollectionChanged += (_, e) => changes.Add(e.Action);

        source.SetPinnedItem(oldest);
        CollectionAssert.AreEqual(new[] { oldest, newest, middle }, source.ToArray());
        source.SetPinnedItem(null);
        CollectionAssert.AreEqual(new[] { newest, middle, oldest }, source.ToArray());
        CollectionAssert.AreEqual(new[] { NotifyCollectionChangedAction.Move, NotifyCollectionChangedAction.Move }, changes);
    }

    [TestMethod]
    public void PinOutsideCurrentHistoryWindowIsRemovedOnUnpin()
    {
        var source = new HistoryIncrementalCollection(null!);
        var visible = Item("visible", 100);
        var outside = Item("outside", 200);
        source.Add(visible);
        source.SetPinnedItem(outside);
        CollectionAssert.AreEqual(new[] { outside, visible }, source.ToArray());
        source.SetPinnedItem(null);
        CollectionAssert.AreEqual(new[] { visible }, source.ToArray());
    }

    [TestMethod]
    public void DeletedPinnedRowDoesNotReappearWhenUnlocked()
    {
        var source = new HistoryIncrementalCollection(null!);
        var item = Item("pin", 100);
        source.Add(item);
        source.SetPinnedItem(item);
        source.RemoveItem(item.ItemId);
        source.SetPinnedItem(null);
        Assert.IsEmpty(source);
    }

    private static ItemMetaPayload Item(string id, long timestamp) => new() { ItemId = id, CreatedTsMs = timestamp };
}
