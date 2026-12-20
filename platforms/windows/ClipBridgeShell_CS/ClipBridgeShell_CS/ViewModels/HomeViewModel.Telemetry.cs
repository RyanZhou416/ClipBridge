using ClipBridgeShell_CS.Core.ViewLogic;

namespace ClipBridgeShell_CS.ViewModels;

public sealed partial class HomeViewModel
{
    private const int MaxResourceSamples = 32;
    private readonly List<ResourceSamplePoint> _resourceSamples = new(MaxResourceSamples);
    private DashboardTimeWindow _selectedTimeWindow = DashboardTimeWindow.OneHour;
    private DashboardChartsSnapshot _chartsSnapshot = null!;
    private string _liveMemoryChipText = "0 B";
    private string _liveCoreLedgerChipText = "0 B";
    private string _liveBoundedOpsChipText = "0 · 0 TO";
    private string _liveMcpStatusChipText = "Off";

    public DashboardChartsSnapshot ChartsSnapshot => _chartsSnapshot;

    public DashboardTimeWindow SelectedTimeWindow => _selectedTimeWindow;

    public bool IsWindow1h => _selectedTimeWindow == DashboardTimeWindow.OneHour;

    public bool IsWindow24h => _selectedTimeWindow == DashboardTimeWindow.TwentyFourHours;

    public bool IsWindow7d => _selectedTimeWindow == DashboardTimeWindow.SevenDays;

    public string CacheChartPeakText => _chartsSnapshot.CacheBytesSeries.PeakLabel;

    public string ActivityChartPeakText => _chartsSnapshot.ActivitySeries.PeakLabel;

    public string TransferChartPeakText => _chartsSnapshot.TransferSeries.PeakLabel;

    public string ResourceChartPeakText => _chartsSnapshot.ResourceSeries.LatestLabel;

    public string LiveMemoryChipText
    {
        get => _liveMemoryChipText;
        private set => SetProperty(ref _liveMemoryChipText, value);
    }

    public string LiveCoreLedgerChipText
    {
        get => _liveCoreLedgerChipText;
        private set => SetProperty(ref _liveCoreLedgerChipText, value);
    }

    public string LiveBoundedOpsChipText
    {
        get => _liveBoundedOpsChipText;
        private set => SetProperty(ref _liveBoundedOpsChipText, value);
    }

    public string LiveMcpStatusChipText
    {
        get => _liveMcpStatusChipText;
        private set => SetProperty(ref _liveMcpStatusChipText, value);
    }

    public void SelectTimeWindow(DashboardTimeWindow window)
    {
        var changed = _selectedTimeWindow != window;
        _selectedTimeWindow = window;
        OnPropertyChanged(nameof(SelectedTimeWindow));
        OnPropertyChanged(nameof(IsWindow1h));
        OnPropertyChanged(nameof(IsWindow24h));
        OnPropertyChanged(nameof(IsWindow7d));
        if (changed)
        {
            RefreshCharts();
        }
    }

    public void SampleLiveTelemetry()
    {
        var sample = _diagnostics.CaptureLiveSample();
        _resourceSamples.Add(new ResourceSamplePoint(
            sample.TimestampMs,
            sample.ProcessPrivateBytes,
            sample.CoreSubsystemsBytes,
            sample.HandleCount));
        while (_resourceSamples.Count > MaxResourceSamples)
        {
            _resourceSamples.RemoveAt(0);
        }

        var memText = FormatBytes((ulong)Math.Max(0, sample.ProcessPrivateBytes));
        LiveMemoryChipText = $"{memText} · {sample.HandleCount} H";
        LiveCoreLedgerChipText = sample.CoreAvailable
            ? $"{FormatBytes((ulong)Math.Max(0, sample.CoreSubsystemsBytes))} · {sample.CoreSubsystemCount} sub"
            : Core.State.ToString();
        LiveBoundedOpsChipText = $"{sample.BoundedOps.TotalCalls} ops · {sample.BoundedOps.Timeouts} TO";
        RefreshMcpStatusChip();
        RefreshCharts();
    }

    private void InitializeTelemetry()
    {
        _chartsSnapshot = BuildCharts();
        SampleLiveTelemetry();
    }

    private void RefreshMcpStatusChip()
    {
        var prefs = _settings.Current;
        LiveMcpStatusChipText = !prefs.EnableLocalMcp
            ? "Off"
            : prefs.LocalMcpAllowWrite ? "Read/Write" : "Read-only";
    }

    private DashboardChartsSnapshot BuildCharts() =>
        DashboardChartSeries.Build(
            _history.GetSnapshot(),
            _transfers.GetSnapshot(),
            DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(),
            bucketCount: DashboardChartSeries.GetBucketCount(_selectedTimeWindow),
            windowMs: DashboardChartSeries.GetWindowMs(_selectedTimeWindow),
            resourceSamples: _resourceSamples);

    private void RefreshCharts()
    {
        _chartsSnapshot = BuildCharts();
        OnPropertyChanged(nameof(ChartsSnapshot));
        OnPropertyChanged(nameof(CacheChartPeakText));
        OnPropertyChanged(nameof(ActivityChartPeakText));
        OnPropertyChanged(nameof(TransferChartPeakText));
        OnPropertyChanged(nameof(ResourceChartPeakText));
        ChartsUpdated?.Invoke(this, EventArgs.Empty);
    }
}
