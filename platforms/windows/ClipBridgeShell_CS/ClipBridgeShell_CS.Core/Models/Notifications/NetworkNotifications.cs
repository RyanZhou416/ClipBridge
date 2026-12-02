using System;
using System.Text;

namespace ClipBridgeShell_CS.Core.Models.Notifications;

/// <summary>
/// 应用通知（Toast）里 <c>action</c> 的取值：与 <c>arguments="action=..."</c> 逐字一致。
/// 激活处理器按这里的常量分发，避免两侧各写一份字符串。
/// </summary>
public static class NotificationActions
{
    /// <summary>打开设置页（网络不可用 → 让用户去设置里重试/排查）。</summary>
    public const string Settings = "settings";
}

/// <summary>
/// 网络自愈事件（<c>NET_UNRECOVERABLE</c> / <c>CORE_PHASE{RUNNING}</c>）对应的应用通知载荷。
///
/// <para>为什么单独抽出来：<see cref="IAppNotificationService.Show"/> 只接受**原始 toast XML**，
/// 拼装作在 ViewModel/Service 里会让“标题/正文/action”三件事分叉，也没法在 MSTest 里断言
/// （测试进程没有 WinRT 通知运行时）。这里只做**纯字符串**构造：无 IO、无 WinRT 依赖。</para>
///
/// <para>安全口径：<c>reason</c> 来自 Core（端点死亡原因），但仍按“外部文本”处理 ——
/// 必须做 XML 转义，否则一个含 <c>&lt;</c>/<c>&amp;</c> 的原因会让整条 toast 解析失败。</para>
/// </summary>
public static class NetworkNotificationPayload
{
    /// <summary>“网络不可用”的标题（与设置页的“网络已恢复”成对）。</summary>
    public const string UnavailableTitle = "网络不可用";

    /// <summary>“网络已恢复”的标题。</summary>
    public const string RecoveredTitle = "网络已恢复";

    private const string SettingsActionLabel = "打开设置";

    /// <summary>
    /// 网络不可用通知：标题固定 + 正文含原因（<paramref name="reason"/> 为空时用兜底文案），
    /// 带一个 <c>action=settings</c> 的前台按钮，点击后由
    /// <c>AppNotificationActivationHandler</c> 跳到设置页。
    /// </summary>
    public static string Unavailable(string? reason)
    {
        var detail = string.IsNullOrWhiteSpace(reason)
            ? "网络端点已不可用，自动重建多次失败。请检查网络后重试。"
            : $"原因：{reason!.Trim()}";

        return BuildToast(
            UnavailableTitle,
            detail,
            actionArgument: $"action={NotificationActions.Settings}",
            actionLabel: SettingsActionLabel);
    }

    /// <summary>
    /// 网络已恢复通知：从 <c>Degraded</c> 回到 <c>Running</c> 时发一条，
    /// 同样给一个 <c>action=settings</c> 的按钮（用户可去看健康状态）。
    /// </summary>
    public static string Recovered()
    {
        return BuildToast(
            RecoveredTitle,
            "网络连接已自动恢复，设备同步继续。",
            actionArgument: $"action={NotificationActions.Settings}",
            actionLabel: SettingsActionLabel);
    }

    /// <summary>
    /// 解析通知激活参数（<c>AppNotificationActivatedEventArgs.Argument</c>）里的 <c>action</c>。
    ///
    /// 形如 <c>"action=settings"</c> 或 <c>"action=settings&amp;foo=1"</c>；未知/缺失一律
    /// 返回 <c>null</c>（调用方什么都不做，绝不弹“TODO”对话框）。
    /// 手写解析而不是 <c>HttpUtility</c>：本类在 <c>.Core</c> 程序集里，不能依赖 Web 运行时。
    /// </summary>
    public static string? TryParseAction(string? argument)
    {
        if (string.IsNullOrWhiteSpace(argument))
        {
            return null;
        }

        foreach (var pair in argument!.Split('&', StringSplitOptions.RemoveEmptyEntries))
        {
            var separator = pair.IndexOf('=');
            if (separator <= 0)
            {
                continue;
            }

            var key = pair[..separator].Trim();
            if (!string.Equals(key, "action", StringComparison.OrdinalIgnoreCase))
            {
                continue;
            }

            var value = pair[(separator + 1)..].Trim();
            return string.IsNullOrEmpty(value) ? null : Uri.UnescapeDataString(value);
        }

        return null;
    }

    private static string BuildToast(
        string title,
        string body,
        string actionArgument,
        string actionLabel)
    {
        // launch 也带 action：用户点**正文**（不是按钮）时同样能落到设置页。
        var builder = new StringBuilder();
        builder.Append("<toast launch=\"").Append(Escape(actionArgument)).Append("\">");
        builder.Append("<visual><binding template=\"ToastGeneric\">");
        builder.Append("<text>").Append(Escape(title)).Append("</text>");
        builder.Append("<text>").Append(Escape(body)).Append("</text>");
        builder.Append("</binding></visual>");
        builder.Append("<actions><action content=\"")
            .Append(Escape(actionLabel))
            .Append("\" arguments=\"")
            .Append(Escape(actionArgument))
            .Append("\" activationType=\"foreground\"/></actions>");
        builder.Append("</toast>");
        return builder.ToString();
    }

    /// <summary>XML 属性/文本转义（<c>&lt; &gt; &amp; " '</c> + 非法控制字符）。</summary>
    private static string Escape(string value)
    {
        var builder = new StringBuilder(value.Length);
        foreach (var ch in value)
        {
            switch (ch)
            {
                case '&':
                    builder.Append("&amp;");
                    break;
                case '<':
                    builder.Append("&lt;");
                    break;
                case '>':
                    builder.Append("&gt;");
                    break;
                case '"':
                    builder.Append("&quot;");
                    break;
                case '\'':
                    builder.Append("&apos;");
                    break;
                default:
                    // XML 1.0 不允许的字符直接丢弃：留着会让 AppNotificationManager.Show 抛异常。
                    if (char.IsControl(ch) && ch is not ('\t' or '\n' or '\r'))
                    {
                        builder.Append(' ');
                        break;
                    }

                    builder.Append(ch);
                    break;
            }
        }

        return builder.ToString();
    }
}
