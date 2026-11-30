using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.ComponentModel;

namespace ClipBridgeShell_CS.Helpers;

/// <summary>
/// 可整体替换内容的 <see cref="ObservableCollection{T}"/>：一次替换只发一次 Reset，
/// 而不是 Clear + 每项 Add 产生 N 次 CollectionChanged。首页图表用它在 UI 线程提交快照。
/// </summary>
internal sealed class BatchObservableCollection<T> : ObservableCollection<T>
{
    public void ReplaceAll(IReadOnlyList<T> items)
    {
        CheckReentrancy();

        Items.Clear();
        for (var i = 0; i < items.Count; i++)
        {
            Items.Add(items[i]);
        }

        OnPropertyChanged(new PropertyChangedEventArgs(nameof(Count)));
        OnPropertyChanged(new PropertyChangedEventArgs("Item[]"));
        OnCollectionChanged(new NotifyCollectionChangedEventArgs(NotifyCollectionChangedAction.Reset));
    }
}
