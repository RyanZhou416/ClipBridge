using System;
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

    /// <summary>
    /// 与当前内容逐项比较后再替换：内容完全一致时不发任何通知，直接返回 <c>false</c>。
    /// 首页统计每 5 秒刷新一次，但多数轮次的数据并没有变化；无条件 Reset 会让订阅者
    /// （三张图表）清空并重建可视树，纯属浪费。返回是否真的发生了替换。
    /// </summary>
    public bool ReplaceAllIfChanged(IReadOnlyList<T> items, Func<T, T, bool> areEqual)
    {
        ArgumentNullException.ThrowIfNull(items);
        ArgumentNullException.ThrowIfNull(areEqual);

        if (Items.Count == items.Count)
        {
            var identical = true;
            for (var i = 0; i < items.Count; i++)
            {
                if (!areEqual(Items[i], items[i]))
                {
                    identical = false;
                    break;
                }
            }

            if (identical)
            {
                return false;
            }
        }

        ReplaceAll(items);
        return true;
    }
}
