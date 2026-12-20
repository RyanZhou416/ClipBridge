using System.Globalization;

using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.ViewLogic;

namespace ClipBridgeShell_CS.ViewModels;

public sealed partial class HomeViewModel
{
    private DashboardTimeWindow _selectedTimeWindow = DashboardTimeWindow.OneHour;
    private DashboardTelemetryBoard _telemetryBoard = null!;
    private string _liveMemoryChipText = "0 B";
    private string _liveObjectsChipText = "0 H · 0 GDI · 0 USER";
    private string _liveCoreLedgerChipText = "0 B";
    private string _liveQuotaChipText = "0 B";
    private string _liveBoundedOpsChipText = "0 ops · 0 ms";
    private string _liveMcpStatusChipText = "Off";

    public DashboardTelemetryBoard TelemetryBoard => _telemetryBoard;

    public DashboardTimeWindow SelectedTimeWindow => _selectedTimeWindow;

    public bool IsWindow15m => _selectedTimeWindow == DashboardTimeWindow.FifteenMinutes;

    public bool IsWindow1h => _selectedTimeWindow == DashboardTimeWindow.OneHour;

    public bool IsWindow24h => _selectedTimeWindow == DashboardTimeWindow.TwentyFourHours;

    public bool IsWindow7d => _selectedTimeWindow == DashboardTimeWindow.SevenDays;

    public bool IsSamplingPaused => _sampler.IsPaused;

    public string CacheChartPeakText => ChartCurveMath.FormatUnitValue(_telemetryBoard.CacheQuotaChart.Tracks[0].Stats.Max, ChartValueKind.Bytes);

    public string ActivityChartPeakText => ChartCurveMath.FormatUnitValue(
        _telemetryBoard.ActivityMixChart.Tracks[0].Stats.Max
        + _telemetryBoard.ActivityMixChart.Tracks[1].Stats.Max
        + _telemetryBoard.ActivityMixChart.Tracks[2].Stats.Max,
        ChartValueKind.CountPerSlot);

    public string TransferChartPeakText => string.Create(
        CultureInfo.InvariantCulture,
        $"{ChartCurveMath.FormatUnitValue(_telemetryBoard.TransferFlowChart.Tracks[0].Stats.Max, ChartValueKind.Bytes)} · {_telemetryBoard.TransferSuccessPercent:0.#}%");

    public string MemoryChartLatestText => ChartCurveMath.FormatUnitValue(_telemetryBoard.MemoryLedgerChart.Tracks[0].Stats.Latest, ChartValueKind.Bytes);

    public string CpuObjectsChartLatestText => string.Create(
        CultureInfo.InvariantCulture,
        $"{ChartCurveMath.FormatUnitValue(_telemetryBoard.CpuAndObjectsChart.Tracks[0].Stats.Latest, ChartValueKind.Percent)} · {(long)Math.Round(_telemetryBoard.CpuAndObjectsChart.Tracks[1].Stats.Latest)} H");

    public string LatencyChartLatestText => ChartCurveMath.FormatUnitValue(_telemetryBoard.PipelineLatencyChart.Tracks[0].Stats.Latest, ChartValueKind.Milliseconds);

    public string ContentBreakdownTotalText => _telemetryBoard.ContentTypeBytesBreakdown.TotalLabel;

    public string SizeBreakdownTotalText => _telemetryBoard.ItemSizeHistogramBreakdown.TotalLabel;

    public string LiveMemoryChipText
    {
        get => _liveMemoryChipText;
        private set => SetProperty(ref _liveMemoryChipText, value);
    }

    public string LiveObjectsChipText
    {
        get => _liveObjectsChipText;
        private set => SetProperty(ref _liveObjectsChipText, value);
    }

    public string LiveCoreLedgerChipText
    {
        get => _liveCoreLedgerChipText;
        private set => SetProperty(ref _liveCoreLedgerChipText, value);
    }

    public string LiveQuotaChipText
    {
        get => _liveQuotaChipText;
        private set => SetProperty(ref _liveQuotaChipText, value);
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
        OnPropertyChanged(nameof(IsWindow15m));
        OnPropertyChanged(nameof(IsWindow1h));
        OnPropertyChanged(nameof(IsWindow24h));
        OnPropertyChanged(nameof(IsWindow7d));
        if (changed)
        {
            RefreshCharts();
        }
    }

    public void ToggleSamplingPause()
    {
        _sampler.IsPaused = !_sampler.IsPaused;
        OnPropertyChanged(nameof(IsSamplingPaused));
        if (!_sampler.IsPaused)
        {
            _sampler.SampleNow();
        }
    }

    public void SampleLiveTelemetry()
    {
        if (!_sampler.IsPaused)
        {
            _sampler.SampleNow();
        }
        else
        {
            RefreshCharts();
        }
    }

    public async Task ExportTelemetryToFileAsync(string filePath, bool asCsv)
    {
        try
        {
            var samples = _sampler.GetSamplesSnapshot();
            var content = asCsv
                ? TelemetryExportFormatter.ToCsv(samples)
                : TelemetryExportFormatter.ToJson(samples, _telemetryBoard);
            await AtomicFileWriter.WriteAllTextAtomicAsync(filePath, content).ConfigureAwait(true);
            CopyStatusMessage = asCsv ? "Telemetry CSV exported" : "Telemetry JSON exported";
            CopyToastRequested?.Invoke(this, true);
        }
        catch (Exception ex)
        {
            CopyStatusMessage = $"Export failed: {ex.Message}";
            CopyToastRequested?.Invoke(this, false);
        }
    }

    private void InitializeTelemetry()
    {
        var existing = _sampler.GetSamplesSnapshot();
        if (existing.Count == 0)
        {
            _sampler.SampleNow();
        }

        RefreshCharts();
    }

    private void OnLiveSampleCaptured(object? sender, TelemetrySamplePoint sample) =>
        RunOnUi(RefreshCharts);

    private void RefreshMcpStatusChip()
    {
        var prefs = _settings.Current;
        LiveMcpStatusChipText = !prefs.EnableLocalMcp
            ? "Off"
            : prefs.LocalMcpAllowWrite ? "Read/Write" : "Read-only";
    }

    private void RefreshCharts()
    {
        var nowMs = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        var samples = _sampler.GetSamplesSnapshot();
        var windowQuery = _sampler.QueryWindow(_selectedTimeWindow, nowMs);
        var cacheMax = _policy.Current?.Cache.MaxBytes ?? 0UL;
        _telemetryBoard = TelemetryBoardBuilder.Build(
            _history.GetSnapshot(),
            _transfers.GetSnapshot(),
            samples,
            _selectedTimeWindow,
            nowMs,
            cacheMaxBytes: cacheMax,
            tieredWindowSamples: windowQuery.Samples,
            eventMarkers: windowQuery.Events);

        if (samples.Count > 0)
        {
            var s = samples[^1];
            var mem = FormatBytes((ulong)Math.Max(0, s.ProcessPrivateBytes));
            LiveMemoryChipText = string.Create(CultureInfo.InvariantCulture, $"{mem} · {s.CpuUsagePercent:0.#}% CPU");
            LiveObjectsChipText = $"{s.HandleCount} H · {s.GdiObjectCount} GDI · {s.UserObjectCount} USER";
            LiveCoreLedgerChipText = s.CoreAvailable
                ? string.Create(
                    CultureInfo.InvariantCulture,
                    $"{FormatBytes((ulong)Math.Max(0, s.CoreSubsystemsBytes))} · {s.CoreSubsystemCount} sub · Dedup {_telemetryBoard.DedupHitRatePercent:0.#}%")
                : Core.State.ToString();
            LiveBoundedOpsChipText = string.Create(
                CultureInfo.InvariantCulture,
                $"{s.BoundedTotalCalls} ops · P95 {s.BoundedP95Ms:0.#} ms · {s.BoundedTimeouts} TO");
        }

        LiveQuotaChipText = _telemetryBoard.CacheQuotaLabel;
        RefreshMcpStatusChip();

        OnPropertyChanged(nameof(TelemetryBoard));
        OnPropertyChanged(nameof(CacheChartPeakText));
        OnPropertyChanged(nameof(ActivityChartPeakText));
        OnPropertyChanged(nameof(TransferChartPeakText));
        OnPropertyChanged(nameof(MemoryChartLatestText));
        OnPropertyChanged(nameof(CpuObjectsChartLatestText));
        OnPropertyChanged(nameof(LatencyChartLatestText));
        OnPropertyChanged(nameof(ContentBreakdownTotalText));
        OnPropertyChanged(nameof(SizeBreakdownTotalText));
        ChartsUpdated?.Invoke(this, EventArgs.Empty);
    }
}
