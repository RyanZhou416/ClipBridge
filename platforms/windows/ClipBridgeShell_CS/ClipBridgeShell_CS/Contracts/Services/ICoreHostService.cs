using System;
using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Interop;
using ClipBridgeShell_CS.Models;

namespace ClipBridgeShell_CS.Contracts.Services;

/// <summary>
/// Core Bridge：UI 层（ViewModels / Views）访问核心的唯一受支持入口。
/// </summary>
/// <remarks>
/// 该接口封装了所有 <c>CoreInterop</c> P/Invoke 调用、句柄生命周期保护与 JSON envelope 解析，
/// UI 层不得直接引用 <c>Interop.CoreInterop</c>。新增核心能力应在这里先暴露强类型方法，
/// 再由调用方使用，从而保证分层（Integration / Core Bridge / Projection+UX）不被绕过。
/// </remarks>
public interface ICoreHostService
{
    CoreState State
    {
        get;
    }
    string? LastError
    {
        get;
    }
    CoreDiagnostics Diagnostics
    {
        get;
    }

    event Action<CoreState>? StateChanged;

    Task InitializeAsync(CancellationToken ct = default);
    Task ShutdownAsync(CancellationToken ct = default);
    /// <summary>
    /// 本地采集命令（核心文档 4.5.1）：只返回 Core 是否**接受**该命令以及 <c>request_id</c>。
    /// 业务结果（<c>ITEM_META_ADDED</c> / <c>INGEST_REJECTED</c>）走事件，
    /// 调用方不得用返回值推进去重状态。
    /// </summary>
    Task<IngestAck> IngestLocalCopy(string snapshotJson);
    string GetDiagnosticsText();
    Task<HistoryPage> ListHistoryAsync(HistoryQuery query);

    // -------------------- 设备管理 (Devices) --------------------
    //
    // 全部走 Task 返回、内部在线程池执行：调用方（View/ViewModel）可以在 UI 线程上
    // fire-and-await，而不会同步等待 FFI / SQLite。这里不暴露裸句柄或同步 P/Invoke
    // 入口，避免 UI 层再次绕过 Core Bridge 并引入 TOCTOU。

    /// <summary>查询设备列表；核心未就绪时返回空列表。</summary>
    Task<List<PeerMetaPayload>> ListPeersAsync();

    /// <summary>设置单个设备策略；核心未就绪或核心返回错误时任务失败。</summary>
    Task SetPeerPolicyAsync(string peerId, bool? shareTo, bool? acceptFrom);

    /// <summary>清除单个设备的指纹；核心未就绪或核心返回错误时任务失败。</summary>
    Task ClearPeerFingerprintAsync(string peerId);

    /// <summary>清除本地证书；核心未就绪或核心返回错误时任务失败。</summary>
    Task ClearLocalCertAsync();

    /// <summary>
    /// 读取尚未被核心确认的设备策略意图（纯内存，不触达 FFI）。
    /// 设备页刷新快照时用它覆盖核心的旧状态，避免把用户刚切换的开关又刷回去；
    /// 跨页面时也由这里保留最后意图，直到对应写入成功或失败。
    /// </summary>
    bool TryGetPendingPeerPolicy(string peerId, out bool? shareTo, out bool? acceptFrom);

    /// <summary>
    /// 设备策略变更版本（纯内存，不触达 FFI）。入队、结算或 Core 生命周期切换都会递增；
    /// 设备页在读取快照前捕获、在真正应用前复核，避免旧快照覆盖刚提交的策略状态。
    /// </summary>
    long PeerPolicyMutationVersion
    {
        get;
    }

    Task DeleteItemLocalAsync(string itemId);
    Task DeleteItemGlobalAsync(string itemId);

    // -------------------- 日志 (Logs) --------------------

    /// <summary>写入一条核心日志，返回核心分配的日志 ID；核心未就绪时返回 0。</summary>
    Task<long> WriteLogAsync(int level, string component, string category, string messageEn,
        string? messageZhCn = null, string? exception = null, string? propsJson = null, long tsUtc = 0);

    /// <summary>查询最新日志；核心未就绪时返回空列表。</summary>
    Task<List<LogRow>> QueryLogsLatestAsync(int levelMin, string? like, int limit, string? lang = null);

    /// <summary>查询 ID 之后的新增日志；核心未就绪时返回空列表。</summary>
    Task<List<LogRow>> QueryLogsAfterIdAsync(long afterId, int levelMin, string? like, int limit, string? lang = null);

    /// <summary>查询 ID 之前的更早日志；核心未就绪时返回空列表。</summary>
    Task<List<LogRow>> QueryLogsBeforeIdAsync(long beforeId, int levelMin, string? like, int limit, string? lang = null);

    /// <summary>按时间范围分页查询日志；核心未就绪时返回空列表。</summary>
    Task<List<LogRow>> QueryLogsRangeAsync(long startMs, long endMs, int levelMin, string? like, int limit, int offset, string? lang = null);

    /// <summary>删除早于 <paramref name="cutoffMs"/> 的日志，返回删除条数；核心未就绪时返回 0。</summary>
    Task<long> DeleteLogsBeforeAsync(long cutoffMs);

    /// <summary>按 ID 列表删除日志，返回删除条数；核心未就绪时返回 0。</summary>
    Task<long> DeleteLogsByIdsAsync(long[] ids);

    /// <summary>查询日志统计；核心未就绪时返回空统计。</summary>
    Task<LogStats> GetLogsStatsAsync();

    /// <summary>查询日志来源统计；核心未就绪时返回空统计。</summary>
    Task<SourceStats> GetLogsSourceStatsAsync();

    /// <summary>清空日志数据库；核心未就绪或句柄不可用时返回 false。</summary>
    Task<bool> ClearLogsDbAsync();

    // -------------------- 统计 (Stats) --------------------

    /// <summary>查询缓存统计；核心未就绪时返回空结果。</summary>
    Task<CacheStatsResult> QueryCacheStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 10);

    /// <summary>查询网络统计；核心未就绪时返回空结果。</summary>
    Task<NetworkStatsResult> QueryNetStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 10);

    /// <summary>查询活动统计；核心未就绪时返回空结果。</summary>
    Task<ActivityStatsResult> QueryActivityStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 60);

    /// <summary>清空核心数据库；核心未就绪或句柄不可用时返回 false。</summary>
    Task<bool> ClearCoreDbAsync();

    /// <summary>清空缓存；核心未就绪或句柄不可用时返回 false。</summary>
    Task<bool> ClearCacheAsync();

    /// <summary>
    /// 单向导出备份到 <paramref name="destDir"/>（目标必须为空目录或不存在）。
    /// </summary>
    /// <param name="destDir">备份目标目录。</param>
    /// <param name="includeContent">是否同时复制 CAS 缓存内容（文件/图片等）。</param>
    /// <returns>导出结果的路径、各数据库尺寸与行数。</returns>
    /// <exception cref="InvalidOperationException">核心未就绪或核心返回错误 envelope。</exception>
    Task<BackupInfo> ExportBackupAsync(string destDir, bool includeContent);

    /// <summary>
    /// 从备份**覆盖式恢复**（F3：`cb_restore_backup` 的 pre-init 入口）。
    ///
    /// <para>编排由实现负责：先关闭 Core（恢复会 rename 整个 data_dir，运行中的
    /// Core 不能持有 core.db/logs.db），再在**没有句柄**时调用恢复入口，最后重新
    /// <c>cb_init</c>（新 instance_id 会让外壳整体丢弃旧投影）。</para>
    ///
    /// <para>恢复失败时原数据保持不变（Core 侧是“先复制到 *.restore-partial、
    /// 再 rename 原子替换、失败回滚”），实现会把 Core 重新拉起后再抛出。</para>
    /// </summary>
    /// <param name="backupDir">`cb_export_backup` 产出的备份目录。</param>
    /// <param name="ct">取消令牌（只作用于尚未开始的工作）。</param>
    /// <returns>恢复结果（目标目录、各库字节数、是否替换了已有数据）。</returns>
    /// <exception cref="InvalidOperationException">
    /// 恢复被拒绝（`CORE_BUSY` / `INVALID_MESSAGE` / `INTERNAL_ERROR`），消息里带错误码。
    /// </exception>
    Task<RestoreBackupInfo> RestoreBackupAsync(string backupDir, CancellationToken ct = default);
}
