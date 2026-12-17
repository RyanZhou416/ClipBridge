using System.Text;

using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Services;

using Windows.Storage.Pickers;

using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.ViewModels;

// Export, diagnostics, prune/delete and the page-intent actions for the Logs page.
// Copy operations use ClipboardAdapter internal writes (no echo, no history item).
public sealed partial class LogsViewModel
{
    public async Task ExportCsvAsync()
    {
        if (_projection.Entries.Count == 0)
        {
            SetStatus("当前窗口没有可导出的日志。");
            return;
        }

        try
        {
            var picker = new FileSavePicker
            {
                SuggestedStartLocation = PickerLocationId.DocumentsLibrary,
                SuggestedFileName = "clipbridge-logs-" + DateTime.Now.ToString("yyyyMMdd-HHmmss"),
            };
            picker.FileTypeChoices.Add("CSV", new List<string> { ".csv" });
            if (App.MainWindow is not { } window)
            {
                SetStatus("无法定位主窗口。");
                return;
            }

            WinRT.Interop.InitializeWithWindow.Initialize(
                picker, WinRT.Interop.WindowNative.GetWindowHandle(window));
            var file = await picker.PickSaveFileAsync();
            if (file is null) return;
            var records = new NativeLog.StoredLogEntry[_projection.Entries.Count];
            for (var index = 0; index < records.Length; index++)
            {
                records[index] = _projection.Entries[index].Record;
            }

            var csv = LogExportFormatter.FormatCsv(records);
            await File.WriteAllTextAsync(file.Path, csv, new UTF8Encoding(true));
            SetStatus($"已导出当前窗口的 {records.Length} 条日志到 {file.Name}。");
        }
        catch (Exception error)
        {
            SetStatus("导出 CSV 失败: " + Describe(error));
        }
    }

    public async Task CopyDiagnosticsAsync()
    {
        NativeLog.LogStats? stats = null;
        try
        {
            stats = _logs.Stats();
        }
        catch (Exception)
        {
            // Diagnostics still copy when the store cannot report stats.
        }

        var version = typeof(App).Assembly.GetName().Version?.ToString() ?? "unknown";
        var summary = LogExportFormatter.BuildDiagnosticsSummary(
            version,
            Core.ProfileId ?? "(none)",
            Core.EndpointId ?? "(none)",
            Core.State.ToString(),
            _policy.Current,
            stats);
        await CopyInternalAsync(summary, "已复制诊断信息");
    }

    public async Task DeleteEntriesAsync(IReadOnlyList<long> logIds)
    {
        if (logIds.Count == 0) return;
        try
        {
            var removed = _logs.DeleteIds(logIds.ToArray());
            SetStatus($"已从 logs.db 删除 {removed} 条日志记录。");
            await RefreshAsync();
        }
        catch (Exception error)
        {
            SetStatus("删除日志失败: " + Describe(error));
        }
    }

    public async Task PruneOlderThanAsync(int days)
    {
        var boundedDays = Math.Max(1, days);
        var cutoff = DateTimeOffset.UtcNow.AddDays(-boundedDays).ToUnixTimeMilliseconds();
        try
        {
            var removed = _logs.PruneBefore(cutoff);
            SetStatus($"已清理 {removed} 条 {boundedDays} 天前的日志。");
            await RefreshAsync();
        }
        catch (Exception error)
        {
            SetStatus("清理日志失败: " + Describe(error));
        }
    }

    private async void OnHostIntent(object? sender, LogHostIntent intent)
    {
        try
        {
            // Mouse menus carry pointerOffset; keyboard menus only carry the caret.
            var targetOffset = intent.PointerOffset
                ?? (intent.Start == intent.End ? intent.Caret : null);
            switch (intent.Action)
            {
                case "copySelection":
                    {
                        var text = _projection.ExtractSelectionText(intent.Start, intent.End);
                        if (text.Length == 0)
                        {
                            SetStatus("没有选中文本。");
                            return;
                        }

                        await CopyInternalAsync(text, $"已复制选中文本（{text.Length} 字符）");
                        break;
                    }
                case "copyRecords":
                case "copyMessages":
                    {
                        var entries = _projection.ResolveSelection(intent.Start, intent.End, targetOffset);
                        if (entries.Count == 0)
                        {
                            SetStatus("没有匹配到日志记录。");
                            return;
                        }

                        var records = new NativeLog.StoredLogEntry[entries.Count];
                        for (var index = 0; index < records.Length; index++)
                        {
                            records[index] = entries[index].Record;
                        }

                        var text = intent.Action == "copyRecords"
                            ? LogDocumentProjection.FormatFullRecords(records)
                            : LogDocumentProjection.FormatMessagesOnly(records);
                        await CopyInternalAsync(
                            text,
                            intent.Action == "copyRecords"
                                ? $"已复制 {records.Length} 条完整记录"
                                : $"已复制 {records.Length} 条消息");
                        break;
                    }
                case "inspect":
                    {
                        var entries = _projection.ResolveSelection(intent.Start, intent.End, targetOffset);
                        if (entries.Count == 0)
                        {
                            SetStatus("没有可查看的记录。");
                            return;
                        }

                        InspectRequested?.Invoke(this, entries[0].Record);
                        break;
                    }
                case "deleteSelected":
                    {
                        var entries = _projection.ResolveSelection(intent.Start, intent.End, targetOffset);
                        if (entries.Count == 0)
                        {
                            SetStatus("没有选中的记录。");
                            return;
                        }

                        DeleteRequested?.Invoke(
                            this,
                            entries.Select(entry => entry.Record.LogId).Distinct().ToArray());
                        break;
                    }
            }
        }
        catch (Exception error)
        {
            SetStatus("日志操作失败: " + Describe(error));
        }
    }

    private async Task CopyInternalAsync(string text, string successMessage)
    {
        var result = await _adapter.WriteInternalTextAsync(text);
        SetStatus(result.Succeeded
            ? successMessage + "（内部写入，不进入剪贴板历史）"
            : result.ErrorMessage ?? "复制失败。");
    }

    private void UpdateFallback()
    {
        if (!_isFallbackVisible) return;
        var entries = _projection.Entries;
        var builder = new StringBuilder();
        var start = Math.Max(0, entries.Count - 500);
        for (var index = start; index < entries.Count; index++)
        {
            if (builder.Length > 200_000) break;
            builder.AppendLine(entries[index].DisplayLine);
        }

        _fallbackText = entries.Count == 0 ? "（当前窗口没有日志）" : builder.ToString();
        OnPropertyChanged(nameof(FallbackText));
    }

    private void UpdateStats()
    {
        try
        {
            var stats = _logs.Stats();
            var health = _logs.IsAvailable ? string.Empty : $" · 日志层不可用（{_logs.LastError}）";
            StatsText = $"总行数 {stats.TotalRows} · 数据库 {TransferTaskItemView.FormatBytes(stats.DbBytes)}"
                + $" · 丢弃 {stats.DroppedTotal} · 刷新失败 {stats.FlushFailures}{health}";
        }
        catch (Exception error)
        {
            StatsText = "日志统计不可用: " + Describe(error);
        }
    }

    private static string Describe(Exception error) => error is NativeLog.LogStoreException
        ? $"日志层错误（{error.GetType().Name}）"
        : $"{error.GetType().Name}: {error.Message}";
}
