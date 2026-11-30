using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text.Json;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Services;
using Windows.Storage;

namespace ClipBridgeShell_CS.Services.Logging;

/// <summary>
/// 暂存日志管理器，用于在核心未就绪时暂存日志
/// </summary>
public sealed class StashLogManager
{
    private readonly Lazy<string> _stashFilePath;
    private readonly object _lock = new();
    private readonly List<LogEntry> _inMemoryLogs = new();
    private readonly ConcurrentQueue<LogEntry> _pendingWrites = new();
    private int _writerRunning;

    public StashLogManager()
        : this(new DefaultDataRootProvider())
    {
    }

    /// <summary>
    /// 用注入的数据根创建暂存日志。生产 DI 传入 <see cref="IDataRootProvider"/>；
    /// 测试宿主可传临时根，保证核心未就绪时的日志同样不写真实用户目录。
    /// </summary>
    public StashLogManager(IDataRootProvider dataRootProvider)
    {
        ArgumentNullException.ThrowIfNull(dataRootProvider);

        // Resolving portable paths may probe the disk. Do not resolve them while creating the logger on the UI thread.
        _stashFilePath = new Lazy<string>(() => Path.Combine(
            ClipBridgeShell_CS.Helpers.RuntimeHelper.IsMSIX
                ? ApplicationData.Current.LocalFolder.Path
                : dataRootProvider.Current.Root,
            "logs", "stash.log"));
    }

    /// <summary>
    /// 写入暂存日志（JSON Lines格式）
    /// </summary>
    public void WriteLog(LogEntry entry)
    {
        _pendingWrites.Enqueue(entry);
        ScheduleWriter();
    }

    private void ScheduleWriter()
    {
        if (Interlocked.CompareExchange(ref _writerRunning, 1, 0) != 0)
        {
            return;
        }

        _ = Task.Run(() =>
        {
            try
            {
                lock (_lock)
                {
                    DrainWritesLocked();
                }
            }
            finally
            {
                Volatile.Write(ref _writerRunning, 0);
                if (!_pendingWrites.IsEmpty)
                {
                    ScheduleWriter();
                }
            }
        });
    }

    internal Task FlushAsync() => Task.Run(() =>
    {
        lock (_lock)
        {
            DrainWritesLocked();
        }
    });

    private void DrainWritesLocked()
    {
        while (_pendingWrites.TryDequeue(out var entry))
        {
            _inMemoryLogs.Add(entry);
            try
            {
                var path = _stashFilePath.Value;
                Directory.CreateDirectory(Path.GetDirectoryName(path)!);
                var json = JsonSerializer.Serialize(entry);
                File.AppendAllText(path, json + Environment.NewLine);
            }
            catch (Exception ex)
            {
                // 如果写入失败，至少保留在内存中。
                System.Diagnostics.Debug.WriteLine($"[StashLogManager] Failed to write to file: {ex.Message}");
            }
        }
    }

    /// <summary>
    /// 读取所有暂存日志（按时间戳排序）
    /// </summary>
    public List<LogEntry> ReadAllLogs()
    {
        lock (_lock)
        {
            DrainWritesLocked();
            var logs = new List<LogEntry>();

            // 从内存读取
            logs.AddRange(_inMemoryLogs);

            // 从文件读取（如果文件存在）
            try
            {
                var path = _stashFilePath.Value;
                if (File.Exists(path))
                {
                    var lines = File.ReadAllLines(path);
                    foreach (var line in lines)
                    {
                        if (string.IsNullOrWhiteSpace(line)) continue;
                        try
                        {
                            // 使用默认命名策略（PascalCase），与LogEntry属性名匹配
                            var entry = JsonSerializer.Deserialize<LogEntry>(line);
                            if (entry != null)
                            {
                                // 避免重复（内存中可能已有）
                                if (!logs.Any(l => l.Id == entry.Id && l.TsUtc == entry.TsUtc))
                                {
                                    logs.Add(entry);
                                }
                            }
                        }
                        catch
                        {
                            // 忽略无效行
                        }
                    }
                }
            }
            catch (Exception ex)
            {
                System.Diagnostics.Debug.WriteLine($"[StashLogManager] Failed to read file: {ex.Message}");
            }

            // 按时间戳排序
            return logs.OrderBy(l => l.TsUtc).ThenBy(l => l.Id).ToList();
        }
    }

    /// <summary>
    /// 清空暂存日志
    /// </summary>
    public void Clear()
    {
        lock (_lock)
        {
            DrainWritesLocked();
            _inMemoryLogs.Clear();
            try
            {
                File.Delete(_stashFilePath.Value);
            }
            catch (Exception ex)
            {
                System.Diagnostics.Debug.WriteLine($"[StashLogManager] Failed to delete file: {ex.Message}");
            }
        }
    }

    /// <summary>
    /// 检查是否有暂存日志
    /// </summary>
    public bool HasStashedLogs()
    {
        lock (_lock)
        {
            if (!_pendingWrites.IsEmpty || _inMemoryLogs.Count > 0)
            {
                return true;
            }

            var path = _stashFilePath.Value;
            return File.Exists(path) && new FileInfo(path).Length > 0;
        }
    }
}

/// <summary>
/// 暂存日志条目
/// </summary>
public sealed class LogEntry
{
    public long Id
    {
        get; set;
    }
    public long TsUtc
    {
        get; set;
    }
    public int Level
    {
        get; set;
    }
    public string Component { get; set; } = "";
    public string Category { get; set; } = "";

    /// <summary>
    /// 消息（向后兼容，如果 MessageEn 和 MessageZhCn 为空则使用此字段）
    /// </summary>
    public string Message { get; set; } = "";

    /// <summary>
    /// 英文消息
    /// </summary>
    public string? MessageEn
    {
        get; set;
    }

    /// <summary>
    /// 中文消息
    /// </summary>
    public string? MessageZhCn
    {
        get; set;
    }

    public string? Exception
    {
        get; set;
    }
    public string? PropsJson
    {
        get; set;
    }

    /// <summary>
    /// 获取英文消息（优先使用 MessageEn，否则使用 Message）
    /// </summary>
    public string GetMessageEn() => !string.IsNullOrEmpty(MessageEn) ? MessageEn : Message;

    /// <summary>
    /// 获取中文消息
    /// </summary>
    public string? GetMessageZhCn() => MessageZhCn;
}
