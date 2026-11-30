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
}
