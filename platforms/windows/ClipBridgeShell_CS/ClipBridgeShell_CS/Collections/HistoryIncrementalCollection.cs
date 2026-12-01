using System.Collections.ObjectModel;
using System.Runtime.InteropServices.WindowsRuntime;
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Models.Events;
using Microsoft.UI.Xaml.Data;

namespace ClipBridgeShell_CS.Collections;

public class HistoryIncrementalCollection : ObservableCollection<ItemMetaPayload>, ISupportIncrementalLoading
{
    private readonly ICoreHostService _coreService;

    // 增量水位（下一次“增量刷新”的 after_seq）。只服务 RefreshNewerAsync，绝不参与“加载更多”。
    private long? _afterSeq = null;
    // 历史浏览水位（下一次“加载更多”的 before_seq）。null = 首拉（最新一页，倒序）。
    private long? _beforeSeq = null;
    private bool _hasMoreItems = true;
    private bool _isLoading = false;
    private HistoryFilter? _activeFilter = null;

    // 增量插入时的上限，避免长时间运行后集合无限增长
    private const int MaxIncrementalItems = 2000;

    public string? PinnedItemId => _pinnedItem?.ItemId;

    public bool HasMoreItems => _hasMoreItems;

    /// <summary>刷新后的第一页真正加载完成（用于调用方做“在途只保留最新条件”的合并）。</summary>
    public event EventHandler? FirstPageLoaded;

    // 过滤代次：Refresh 递增；在途查询返回时若代次已变则丢弃，避免旧筛选结果插进新列表。
    private int _filterGeneration;
    private bool _firstPagePending;

    public HistoryIncrementalCollection(ICoreHostService coreService)
    {
        _coreService = coreService;
    }

    /// <summary>
    /// 当 ListView 滚动到底部时，WinUI 会自动调用此方法：向更旧方向翻页（before_seq/prev_seq）。
    /// </summary>
    public Windows.Foundation.IAsyncOperation<LoadMoreItemsResult> LoadMoreItemsAsync(uint count)
    {
        // 使用 AsyncInfo.Run 将 Task 转为 WinRT 需要的 IAsyncOperation
        return AsyncInfo.Run(async c =>
        {
            var added = await LoadPageAsync(count, incremental: false);
            return new LoadMoreItemsResult { Count = (uint)added };
        });
    }

    /// <summary>
    /// 增量刷新（after_seq）：拉取上一次 <see cref="HistoryPage.NextSeq"/> 之后的新条目并插到正确位置。
    /// 事件只是“有新数据”的唤醒信号（§4.5.6），真正数据以本方法为准；与“加载更多”
    /// （before_seq 向更旧浏览）互斥，两个游标永不混在同一个请求里。
    /// </summary>
    internal Task<int> RefreshNewerAsync(uint count = 20) => LoadPageAsync(count, incremental: true);

    /// <summary>
    /// 分页/增量查询的共用入口，返回实际新增条目数。方向互斥：浏览只带 <c>before_seq</c>，
    /// 增量只带 <c>after_seq</c>，首拉（刚 Refresh 过）两者都不带。
    /// </summary>
    internal async Task<int> LoadPageAsync(uint count, bool incremental)
    {
        if (_isLoading)
        {
            return 0;
        }

        // “加载更多”到底后不再向 Core 发请求；增量刷新不受浏览方向是否到底影响。
        if (!incremental && !_hasMoreItems)
        {
            return 0;
        }

        _isLoading = true;
        var loadGeneration = Volatile.Read(ref _filterGeneration);
        var firstPageRequested = !incremental && _firstPagePending;

        try
        {
            // 1. 构造查询参数
            var query = new HistoryQuery
            {
                // 限制最大请求数量，防止 UI 一次请求过多导致卡顿
                Limit = Math.Clamp((int)count, 20, 50),
                // 两个游标互斥（FFI 同时给非 0 → INVALID_MESSAGE）：增量只带 after_seq，
                // 浏览只带 before_seq；首拉（刷新后）两者都为 null。
                AfterSeq = incremental ? _afterSeq : null,
                BeforeSeq = incremental ? null : _beforeSeq,
                Filter = _activeFilter
            };

            // 2. 调用 Core API (我们在第一步封装的方法)；await 保持在后台线程
            var page = await _coreService.ListHistoryAsync(query);

            // 过期筛选：查询期间又发生了 Refresh，旧结果不得写入新列表（也不得推进水位）。
            if (loadGeneration != Volatile.Read(ref _filterGeneration))
            {
                return 0;
            }

            // 3. ObservableCollection 不是线程安全的：集合修改与水位更新统一回到 UI 线程
            var added = 0;
            await RunOnUiThreadAsync(() =>
            {
                if (incremental)
                {
                    // 增量页是升序（旧→新）：逐条按 CreatedTsMs 降序插到正确位置（去重/上限同 InsertItem）。
                    foreach (var item in page.Items)
                    {
                        if (InsertOrUpdate(item))
                        {
                            added++;
                        }
                    }

                    // §4.5.6：增量水位只由 next_seq 推进，且只在增量方向推进。
                    _afterSeq = page.NextSeq;

                    // 尚无浏览页（Refresh 后先走增量）：本请求等价首拉，顺带建立浏览水位，
                    // 否则之后的“加载更多”会把第一页再拉一遍。
                    if (_beforeSeq is null)
                    {
                        _beforeSeq = page.PrevSeq;
                        _hasMoreItems = page.HasMore;
                    }

                    return;
                }

                // 浏览页是倒序（新→旧），直接追加到列表尾部（列表本身按时间降序）。
                // 首拉（_beforeSeq == null）也走这里，返回的就是最新一页。
                foreach (var item in page.Items)
                {
                    if (_pinnedItem is not null && item.ItemId == _pinnedItem.ItemId)
                    {
                        _pinnedInHistory = true;
                        continue;
                    }
                    Add(item);
                    added++;
                }

                var previousBeforeSeq = _beforeSeq;
                _beforeSeq = page.PrevSeq;

                // 浏览页返回的 next_seq 是账号 MAX(change_seq)（v6 起；浏览不会推低水位），顺手同步增量水位，
                // 供后续事件驱动的增量刷新使用；它不参与本次请求。
                _afterSeq = page.NextSeq;

                // 4. 分页终止：该方向没有下一页（has_more == false）即到底；
                //    兜底：本页 0 条、或 prev_seq 没有推进（再拉只会重复同一页）也终止。
                if (!page.HasMore || page.Items.Count == 0 || page.PrevSeq == previousBeforeSeq)
                {
                    _hasMoreItems = false;
                }
            });

            // 首屏加载完成：允许调用方提交在途期间积压的最新筛选条件。
            if (firstPageRequested)
            {
                _firstPagePending = false;
                FirstPageLoaded?.Invoke(this, EventArgs.Empty);
            }

            // Count 反映实际添加到集合中的条目数（跳过锁定项、原地更新不计入）
            return added;
        }
        catch (Exception ex)
        {
            // 实际生产中可能需要通知 UI 显示错误条
            System.Diagnostics.Debug.WriteLine($"Error loading history: {ex}");
            return 0;
        }
        finally
        {
            _isLoading = false;
        }
    }

    public void Refresh(HistoryFilter? newFilter = null)
    {
        if (newFilter != null)
        {
            _activeFilter = newFilter;
        }

        // 新一代筛选：旧的在途查询结果会被代次校验丢弃。
        Interlocked.Increment(ref _filterGeneration);
        _firstPagePending = true;

        _afterSeq = null;
        _beforeSeq = null;
        _hasMoreItems = true;
        _isLoading = false;

        // Clear/Add 同样必须在 UI 线程执行
        RunOnUiThread(() =>
        {
            Clear();
            _pinnedInHistory = false;

            // Insert pinned item at position 0 before incremental loading starts
            if (_pinnedItem != null)
            {
                Add(_pinnedItem);
            }
        });
    }

    /// <summary>
    /// 单条增量插入（新历史项到达时使用，避免整表 Refresh）。
    /// 列表按 CreatedTsMs 降序，锁定项固定在 index 0。
    /// </summary>
    public void InsertItem(ItemMetaPayload item)
    {
        if (item == null) return;

        RunOnUiThread(() => InsertOrUpdate(item));
    }

    /// <summary>
    /// UI 线程内执行：按 CreatedTsMs 降序插入（已有同 ID 则原地更新，锁定项固定在第 0 位）。
    /// 返回 true 表示真正新增了一条；锁定项跳过与原地更新都返回 false。
    /// </summary>
    private bool InsertOrUpdate(ItemMetaPayload item)
    {
        // 锁定项固定在第 0 位，不重复插入
        if (_pinnedItem is not null && item.ItemId == PinnedItemId)
        {
            _pinnedInHistory = true;
            return false;
        }

        // 已存在则原地更新，保持现有位置
        var existing = IndexOfItem(item.ItemId);
        if (existing >= 0)
        {
            this[existing] = item;
            return false;
        }

        var startIndex = !string.IsNullOrEmpty(PinnedItemId) && Count > 0 && this[0].ItemId == PinnedItemId
            ? 1
            : 0;

        var index = startIndex;
        while (index < Count && this[index].CreatedTsMs >= item.CreatedTsMs)
        {
            index++;
        }

        Insert(index, item);

        // 上限保护：超出时裁掉最旧的尾部项
        while (Count > MaxIncrementalItems)
        {
            RemoveAt(Count - 1);
        }

        return true;
    }

    /// <summary>按 ItemId 移除单条项（历史项删除时使用）。</summary>
    public void RemoveItem(string? itemId)
    {
        if (string.IsNullOrEmpty(itemId)) return;

        RunOnUiThread(() =>
        {
            var index = IndexOfItem(itemId);
            if (index >= 0)
            {
                RemoveAt(index);
            }
        });
    }

    private int IndexOfItem(string? itemId)
    {
        if (string.IsNullOrEmpty(itemId)) return -1;

        for (var i = 0; i < Count; i++)
        {
            if (this[i].ItemId == itemId) return i;
        }

        return -1;
    }

    /// <summary>确保集合修改发生在 UI 线程上（窗口尚未创建时直接执行）。</summary>
    private static void RunOnUiThread(Action action)
    {
        var dispatcher = App.MainWindow?.DispatcherQueue;
        if (dispatcher == null || dispatcher.HasThreadAccess)
        {
            action();
            return;
        }

        dispatcher.TryEnqueue(() => action());
    }

    /// <summary>同上，但等待 UI 线程执行完成，便于调用方拿到准确的添加数量。</summary>
    private static Task RunOnUiThreadAsync(Action action)
    {
        var dispatcher = App.MainWindow?.DispatcherQueue;
        if (dispatcher == null || dispatcher.HasThreadAccess)
        {
            action();
            return Task.CompletedTask;
        }

        var tcs = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        if (!dispatcher.TryEnqueue(() =>
        {
            try
            {
                action();
                tcs.TrySetResult(null);
            }
            catch (Exception ex)
            {
                tcs.TrySetException(ex);
            }
        }))
        {
            // 入队失败（窗口正在销毁）：不再修改集合
            tcs.TrySetResult(null);
        }

        return tcs.Task;
    }

    private ItemMetaPayload? _pinnedItem;
    private bool _pinnedInHistory;

    public void SetPinnedItem(ItemMetaPayload? item)
    {
        RunOnUiThread(() =>
        {
            var previous = _pinnedItem;
            if (previous?.ItemId == item?.ItemId) return;

            var returnPrevious = _pinnedInHistory;
            _pinnedItem = item;
            _pinnedInHistory = false;

            var oldIndex = IndexOfItem(previous?.ItemId);
            if (oldIndex >= 0)
            {
                if (returnPrevious)
                {
                    // Restore the normal timestamp order without resetting the loaded page or either watermark.
                    var target = oldIndex;
                    while (target + 1 < Count && this[target + 1].CreatedTsMs >= this[oldIndex].CreatedTsMs)
                        target++;
                    if (target != oldIndex) Move(oldIndex, target);
                }
                else
                {
                    // This row bypassed the current filter/window only because it was pinned.
                    RemoveAt(oldIndex);
                }
            }

            if (item is null) return;
            var existing = IndexOfItem(item.ItemId);
            if (existing < 0)
            {
                Insert(0, item);
            }
            else
            {
                _pinnedInHistory = true;
                if (existing != 0) Move(existing, 0);
            }
        });
    }
}
