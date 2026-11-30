using System.Collections.ObjectModel;
using ClipBridgeShell_CS.Core.Models.Events;
using Microsoft.UI.Dispatching;

namespace ClipBridgeShell_CS.Stores;

public class PeerStore
{
    // UI 直接绑定这个集合
    public ObservableCollection<PeerMetaPayload> Peers { get; } = new();

    public void Upsert(PeerMetaPayload peer)
    {
        // 必须切回 UI 线程操作 ObservableCollection
        TryEnqueue(() =>
        {
            // 查找是否已存在该设备
            var existing = Peers.FirstOrDefault(p => p.DeviceId == peer.DeviceId);
            if (existing != null)
            {
                // 更新现有条目
                var index = Peers.IndexOf(existing);
                Peers[index] = peer;
            }
            else
            {
                // 新设备加入
                Peers.Add(peer);
            }
        });
    }

    /// <summary>
    /// 只更新策略字段（PEER_CHANGED），保留既有的在线状态/名称/别名等已知信息。
    /// </summary>
    public void ApplyPolicy(string deviceId, bool shareToPeer, bool acceptFromPeer)
    {
        if (string.IsNullOrEmpty(deviceId))
        {
            return;
        }

        TryEnqueue(() =>
        {
            var existing = Peers.FirstOrDefault(p => p.DeviceId == deviceId);
            if (existing is null)
            {
                Peers.Add(new PeerMetaPayload
                {
                    DeviceId = deviceId,
                    ShareToPeer = shareToPeer,
                    AcceptFromPeer = acceptFromPeer,
                    IsOnline = false,
                    ConnectionState = "Offline",
                });
                return;
            }

            existing.ShareToPeer = shareToPeer;
            existing.AcceptFromPeer = acceptFromPeer;
        });
    }

    /// <summary>
    /// 标记设备离线（PEER_OFFLINE）。未知设备也补一行 Offline，避免 UI 仍显示在线。
    /// </summary>
    public void MarkOffline(string deviceId)
    {
        if (string.IsNullOrEmpty(deviceId))
        {
            return;
        }

        TryEnqueue(() =>
        {
            var existing = Peers.FirstOrDefault(p => p.DeviceId == deviceId);
            if (existing is null)
            {
                Peers.Add(new PeerMetaPayload
                {
                    DeviceId = deviceId,
                    IsOnline = false,
                    ConnectionState = "Offline",
                });
                return;
            }

            existing.IsOnline = false;
            existing.ConnectionState = "Offline";
        });
    }

    /// <summary>
    /// 清空本地投影：Core <c>instance_id</c> 变化时必须整体丢弃旧实例数据（核心文档 4.8.1）。
    /// </summary>
    public void Clear()
    {
        TryEnqueue(() => Peers.Clear());
    }

    // 辅助方法：确保在 UI 线程执行 (复用 HistoryStore 的逻辑)
    private void TryEnqueue(DispatcherQueueHandler handler)
    {
        var dispatcher = App.MainWindow?.DispatcherQueue;
        if (dispatcher != null && !dispatcher.HasThreadAccess)
        {
            dispatcher.TryEnqueue(handler);
        }
        else
        {
            handler();
        }
    }
}
