using System;
using System.Collections.Generic;
using System.Collections.Specialized;

using ClipBridgeShell_CS.Helpers;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// 图表快照提交依赖“一次替换只发一次 Reset”。这里只验证集合自身的通知契约，
/// 不需要 DispatcherQueue 或 WinUI 页面。
/// </summary>
[TestClass]
public class BatchObservableCollectionTests
{
    [TestMethod]
    public void ReplaceAll_ReplacesItemsAndRaisesSingleReset()
    {
        var collection = new BatchObservableCollection<int> { 9 };
        var changes = new List<NotifyCollectionChangedEventArgs>();
        collection.CollectionChanged += (_, e) => changes.Add(e);

        collection.ReplaceAll(new[] { 1, 2, 3 });

        Assert.AreEqual(1, changes.Count);
        Assert.AreEqual(NotifyCollectionChangedAction.Reset, changes[0].Action);
        Assert.AreEqual(3, collection.Count);
        Assert.AreEqual(1, collection[0]);
        Assert.AreEqual(2, collection[1]);
        Assert.AreEqual(3, collection[2]);
    }

    [TestMethod]
    public void ReplaceAll_Empty_ClearsItemsAndRaisesSingleReset()
    {
        var collection = new BatchObservableCollection<int> { 1, 2 };
        var changes = new List<NotifyCollectionChangedEventArgs>();
        collection.CollectionChanged += (_, e) => changes.Add(e);

        collection.ReplaceAll(Array.Empty<int>());

        Assert.AreEqual(1, changes.Count);
        Assert.AreEqual(NotifyCollectionChangedAction.Reset, changes[0].Action);
        Assert.AreEqual(0, collection.Count);
    }

    [TestMethod]
    public void ReplaceAllIfChanged_UnchangedContent_RaisesNothingAndKeepsInstances()
    {
        var collection = new BatchObservableCollection<Point> { new(1, 10), new(2, 20) };
        var changes = new List<NotifyCollectionChangedEventArgs>();
        collection.CollectionChanged += (_, e) => changes.Add(e);

        // 新对象、同值：按值比较后应判定为“没变化”，不发 Reset、不替换条目。
        var replaced = collection.ReplaceAllIfChanged(
            new[] { new Point(1, 10), new Point(2, 20) },
            static (a, b) => a.Ts == b.Ts && a.Bytes == b.Bytes);

        Assert.IsFalse(replaced);
        Assert.AreEqual(0, changes.Count);
        Assert.AreEqual(1, collection[0].Ts);
        Assert.AreEqual(2, collection[1].Ts);
    }

    [TestMethod]
    public void ReplaceAllIfChanged_ChangedContent_RaisesSingleReset()
    {
        var collection = new BatchObservableCollection<Point> { new(1, 10), new(2, 20) };
        var changes = new List<NotifyCollectionChangedEventArgs>();
        collection.CollectionChanged += (_, e) => changes.Add(e);

        var replaced = collection.ReplaceAllIfChanged(
            new[] { new Point(2, 20), new Point(3, 30) },
            static (a, b) => a.Ts == b.Ts && a.Bytes == b.Bytes);

        Assert.IsTrue(replaced);
        Assert.AreEqual(1, changes.Count);
        Assert.AreEqual(NotifyCollectionChangedAction.Reset, changes[0].Action);
        Assert.AreEqual(2, collection.Count);
        Assert.AreEqual(2, collection[0].Ts);
        Assert.AreEqual(3, collection[1].Ts);
    }

    [TestMethod]
    public void ReplaceAllIfChanged_DifferentLength_RaisesSingleReset()
    {
        var collection = new BatchObservableCollection<Point> { new(1, 10) };
        var changes = new List<NotifyCollectionChangedEventArgs>();
        collection.CollectionChanged += (_, e) => changes.Add(e);

        var replaced = collection.ReplaceAllIfChanged(
            new[] { new Point(1, 10), new Point(2, 20) },
            static (a, b) => a.Ts == b.Ts && a.Bytes == b.Bytes);

        Assert.IsTrue(replaced);
        Assert.AreEqual(1, changes.Count);
        Assert.AreEqual(2, collection.Count);
    }

    private readonly record struct Point(long Ts, long Bytes);
}
