namespace ClipBridgeShell_CS.Services;

/// <summary>
/// ingest 去重的单写者账本（核心文档 4.5.1 / 4.5.6）。
///
/// <para>
/// <c>cb_ingest_local_copy</c> 是**命令**：同步返回只表达“入口层接受”，业务结果随后以
/// <c>ITEM_META_ADDED(origin=local)</c> 或 <c>INGEST_REJECTED{request_id}</c> 事件到达。
/// 因此去重状态 <b>不得</b>在命令返回时推进，只能在事件到达时推进：
/// </para>
/// <list type="bullet">
///   <item>命令被接受 → <see cref="RegisterPending"/> 记录 (request_id, fingerprint) 到 FIFO；</item>
///   <item><c>ITEM_META_ADDED(origin=local)</c> → <see cref="CommitNext"/> 把最早一条 pending 落为“已提交”，
///         <see cref="LastCommittedFingerprint"/> 随之推进；</item>
///   <item><c>INGEST_REJECTED</c> → <see cref="Reject"/> 丢弃对应 pending，去重状态保持不变
///         （同一内容下次仍会重试）。</item>
/// </list>
///
/// <para>
/// 事件可能在命令应答（<c>request_id</c>）返回之前就到达：此时 <see cref="CommitNext"/> /
/// <see cref="Reject"/> 记一次“未匹配”，由下一次 <see cref="RegisterPending"/> 立即消费，
/// 避免 FIFO 错位一拍。
/// </para>
/// </summary>
public sealed class IngestLedger
{
    private readonly object _gate = new();
    private readonly LinkedList<PendingIngest> _pending = new();
    private string? _lastCommittedFingerprint;
    private int _unmatchedCommits;
    private int _unmatchedRejects;

    /// <summary>最近一次被确认落库的本地指纹（连续去重的唯一依据）。</summary>
    public string? LastCommittedFingerprint
    {
        get
        {
            lock (_gate)
            {
                return _lastCommittedFingerprint;
            }
        }
    }

    /// <summary>尚未由事件结算的 ingest 命令数（诊断用）。</summary>
    public int PendingCount
    {
        get
        {
            lock (_gate)
            {
                return _pending.Count;
            }
        }
    }

    /// <summary>
    /// 登记一条已被 Core 接受、但结果尚未通过事件到达的 ingest 命令。
    /// </summary>
    public void RegisterPending(string? requestId, string? fingerprint)
    {
        if (string.IsNullOrEmpty(fingerprint))
        {
            // 没有指纹就没有去重语义；仍然消费一次“未匹配”计数以免后续错位。
            lock (_gate)
            {
                if (_unmatchedCommits > 0)
                {
                    _unmatchedCommits--;
                }
                else if (_unmatchedRejects > 0)
                {
                    _unmatchedRejects--;
                }
            }

            return;
        }

        lock (_gate)
        {
            // 事件的到达顺序可能早于命令应答：先到的事件已经把“这一次”结算掉了。
            if (_unmatchedRejects > 0)
            {
                _unmatchedRejects--;
                return;
            }

            if (_unmatchedCommits > 0)
            {
                _unmatchedCommits--;
                _lastCommittedFingerprint = fingerprint;
                return;
            }

            _pending.AddLast(new PendingIngest(requestId, fingerprint));
        }
    }

    /// <summary>
    /// <c>ITEM_META_ADDED(origin=local)</c>：把最早一条 pending 落为已提交。
    /// 返回被提交的指纹；没有 pending 时返回 <c>null</c> 并记一次未匹配。
    /// </summary>
    public string? CommitNext()
    {
        lock (_gate)
        {
            var node = _pending.First;
            if (node is null)
            {
                _unmatchedCommits++;
                return null;
            }

            _pending.RemoveFirst();
            _lastCommittedFingerprint = node.Value.Fingerprint;
            return node.Value.Fingerprint;
        }
    }

    /// <summary>
    /// 直接提交一个指纹（无 request_id 关联的场景，例如测试或同步拒绝后的补偿路径）。
    /// </summary>
    public void Commit(string? fingerprint)
    {
        if (string.IsNullOrEmpty(fingerprint))
        {
            return;
        }

        lock (_gate)
        {
            _lastCommittedFingerprint = fingerprint;
        }
    }

    /// <summary>
    /// <c>INGEST_REJECTED{request_id}</c>：丢弃对应 pending，且**不**推进去重状态。
    /// </summary>
    /// <returns>是否匹配到 pending。</returns>
    public bool Reject(string? requestId)
    {
        lock (_gate)
        {
            if (string.IsNullOrEmpty(requestId))
            {
                // 事件没带 request_id：按 FIFO 丢弃最早一条，保持与提交路径同序。
                if (_pending.First is not null)
                {
                    _pending.RemoveFirst();
                    return true;
                }

                _unmatchedRejects++;
                return false;
            }

            for (var node = _pending.First; node is not null; node = node.Next)
            {
                if (string.Equals(node.Value.RequestId, requestId, StringComparison.Ordinal))
                {
                    _pending.Remove(node);
                    return true;
                }
            }

            _unmatchedRejects++;
            return false;
        }
    }

    /// <summary>
    /// Core 实例变化/关停：旧实例的 pending 永远不会被结算，必须整体丢弃。
    /// </summary>
    public void Clear()
    {
        lock (_gate)
        {
            _pending.Clear();
            _lastCommittedFingerprint = null;
            _unmatchedCommits = 0;
            _unmatchedRejects = 0;
        }
    }

    private readonly struct PendingIngest
    {
        public PendingIngest(string? requestId, string fingerprint)
        {
            RequestId = requestId;
            Fingerprint = fingerprint;
        }

        public string? RequestId
        {
            get;
        }

        public string Fingerprint
        {
            get;
        }
    }
}
