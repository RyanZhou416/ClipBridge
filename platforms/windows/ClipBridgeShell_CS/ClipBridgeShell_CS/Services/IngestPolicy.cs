using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;

namespace ClipBridgeShell_CS.Services;

public enum IngestDecisionType
{
    Allow,
    Deny
}

public class IngestDecision
{
    public IngestDecisionType Type
    {
        get; set;
    }
    public string Reason { get; set; } = string.Empty;
}

/// <summary>
/// 采集策略：空数据/自写回环/连续重复三道闸门。
///
/// <para>
/// 去重状态由 <see cref="IngestLedger"/> 持有，并且**只由 Core 事件推进**
/// （<c>ITEM_META_ADDED(origin=local)</c> 提交、<c>INGEST_REJECTED</c> 丢弃）：
/// <c>cb_ingest_local_copy</c> 立即返回的 <c>request_id</c> 并不代表已经落库，
/// 用它推进去重会把被拒绝的内容误判为已采集。
/// </para>
/// </summary>
public class IngestPolicy
{
    private readonly IClipboardService _clipboardService;
    private readonly IngestLedger _ledger;

    /// <summary>便利构造：自带私有账本（仅用于纯策略单测）。</summary>
    public IngestPolicy(IClipboardService clipboardService)
        : this(clipboardService, new IngestLedger())
    {
    }

    public IngestPolicy(IClipboardService clipboardService, IngestLedger ledger)
    {
        _clipboardService = clipboardService ?? throw new ArgumentNullException(nameof(clipboardService));
        _ledger = ledger ?? throw new ArgumentNullException(nameof(ledger));
    }

    public IngestLedger Ledger => _ledger;

    public IngestDecision Decide(ClipboardSnapshot snapshot)
    {
        // 1. 空数据检查（文本看 Data；图片看 ImageBytes；文件列表看 Files）
        if (string.IsNullOrEmpty(snapshot.Data)
            && snapshot.ImageBytes is not { Length: > 0 }
            && snapshot.Files is not { Count: > 0 })
        {
            return new IngestDecision { Type = IngestDecisionType.Deny, Reason = "EmptyData" };
        }

        // 2. 回环防护：检查是否是我们自己刚才写入的
        // 如果当前快照指纹 == 最后一次写入的指纹，说明是 Self-Writeback
        if (!string.IsNullOrEmpty(snapshot.Fingerprint) &&
            snapshot.Fingerprint == _clipboardService.LastWriteFingerprint)
        {
            return new IngestDecision { Type = IngestDecisionType.Deny, Reason = "SelfWriteback" };
        }

        // 3. 连续去重：只与“已被 Core 事件确认落地”的指纹比较
        if (!string.IsNullOrEmpty(snapshot.Fingerprint)
            && snapshot.Fingerprint == _ledger.LastCommittedFingerprint)
        {
            return new IngestDecision { Type = IngestDecisionType.Deny, Reason = "Duplicate" };
        }

        return new IngestDecision { Type = IngestDecisionType.Allow, Reason = "Pass" };
    }

    /// <summary>
    /// Core 已接受本次 ingest 命令（拿到 <paramref name="requestId"/>）：
    /// 只登记 pending，**不**推进去重状态。结算发生在事件到达时。
    /// </summary>
    public void OnCommandAccepted(ClipboardSnapshot snapshot, string? requestId)
    {
        _ledger.RegisterPending(requestId, snapshot.Fingerprint);
    }

    /// <summary>
    /// 已由 <c>ITEM_META_ADDED(origin=local)</c> 确认落库：推进连续去重状态。
    /// </summary>
    public void OnIngestSuccess(ClipboardSnapshot snapshot)
    {
        _ledger.Commit(snapshot.Fingerprint);
    }
}
