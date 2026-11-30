namespace ClipBridgeShell_CS.Helpers;

/// <summary>
/// Tracks the row ids that currently carry the lock/selection highlight and reports only
/// the realized rows whose visuals must be refreshed after a clipboard-lock or selection
/// change. This is the diff used instead of walking the whole loaded history collection.
/// The history page owns one instance.
/// </summary>
internal sealed class HistoryRowStateTracker
{
    private string? _lockedItemId;
    private string? _selectedItemId;

    /// <summary>
    /// Seeds the tracker after the page is loaded and returns the ids that need an initial
    /// visual refresh (normally at most two).
    /// </summary>
    public IReadOnlyList<string> Reset(string? lockedItemId, string? selectedItemId)
    {
        _lockedItemId = Normalize(lockedItemId);
        _selectedItemId = Normalize(selectedItemId);
        return Distinct(_lockedItemId, _selectedItemId);
    }

    /// <summary>Records a new locked id and returns the previous/new rows to refresh.</summary>
    public IReadOnlyList<string> UpdateLockedItemId(string? lockedItemId) =>
        Diff(ref _lockedItemId, lockedItemId);

    /// <summary>Records a new selected id and returns the previous/new rows to refresh.</summary>
    public IReadOnlyList<string> UpdateSelectedItemId(string? selectedItemId) =>
        Diff(ref _selectedItemId, selectedItemId);

    private static string[] Diff(ref string? trackedItemId, string? itemId)
    {
        var next = Normalize(itemId);
        if (string.Equals(trackedItemId, next, StringComparison.Ordinal))
            return Array.Empty<string>();

        var previous = trackedItemId;
        trackedItemId = next;
        return Distinct(previous, next);
    }

    private static string[] Distinct(string? first, string? second)
    {
        if (first is null)
            return second is null ? Array.Empty<string>() : new[] { second };
        if (second is null || string.Equals(first, second, StringComparison.Ordinal))
            return new[] { first };
        return new[] { first, second };
    }

    private static string? Normalize(string? itemId) =>
        string.IsNullOrEmpty(itemId) ? null : itemId;
}
