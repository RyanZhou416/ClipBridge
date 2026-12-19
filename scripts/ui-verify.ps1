#Requires -Version 7.0
<#
.SYNOPSIS
    Non-intrusive real-window UI verification & WGC screenshot audit for ClipBridge
    (migrated from Argus's ui-shots / ui-smoke workflow).

.DESCRIPTION
    Launches ClipBridgeShell_CS in isolated --test-mode (separate temp data root,
    no single-instance collision, no tray icon, no global hotkey, HWND_BOTTOM +
    SW_SHOWNOACTIVATE so the user's active desktop and focus are never disturbed).
    Drives navigation, theme/language switches, deterministic fixture seeding,
    resizes, QuickPaste and AuthGate over a named pipe, inspects the live WinUI
    visual tree, captures single-window PNGs via Windows.Graphics.Capture (WGC),
    and enforces machine-verifiable assertions.
#>
[CmdletBinding()]
param(
    [string]$Label = '',
    [ValidateSet('smoke', 'full')]
    [string]$Suite = 'smoke',
    [string]$Exe = '',
    [string]$ProbeExe = '',
    [switch]$SkipCapture,
    [switch]$AllowForeground,
    [switch]$KeepData
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if ([string]::IsNullOrWhiteSpace($Label)) {
    $Label = "$Suite-" + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss')
}
if ($Label -notmatch '^[a-zA-Z0-9._-]+$') {
    throw "Invalid label '$Label': use alphanumeric, dot, underscore, or hyphen."
}

if ([string]::IsNullOrWhiteSpace($Exe)) {
    $Exe = Join-Path $repo 'platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/bin/x64/Release/net10.0-windows10.0.26100.0/win-x64/ClipBridgeShell_CS.exe'
}
$Exe = [IO.Path]::GetFullPath($Exe)
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    throw "ClipBridgeShell_CS.exe not found at '$Exe'. Build Release x64 Shell first."
}

$probeProject = Join-Path $repo 'tools/window-probe/ClipBridge.WindowProbe.csproj'
if ([string]::IsNullOrWhiteSpace($ProbeExe)) {
    $ProbeExe = Join-Path $repo 'tools/window-probe/bin/x64/Release/net10.0-windows10.0.26100.0/ClipBridge.WindowProbe.exe'
}
if (-not (Test-Path -LiteralPath $ProbeExe -PathType Leaf)) {
    Write-Host '==> Building ClipBridge.WindowProbe...' -ForegroundColor Cyan
    & dotnet build $probeProject -c Release -p:Platform=x64 | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Failed to build ClipBridge.WindowProbe (exit $LASTEXITCODE)." }
}
$ProbeExe = [IO.Path]::GetFullPath($ProbeExe)

$outDir = Join-Path $repo "dist/ui-verify/$Label"
$shotsDir = Join-Path $outDir 'shots'
$null = New-Item -ItemType Directory -Force -Path $shotsDir

$failures = [System.Collections.Generic.List[string]]::new()
$stepResults = [System.Collections.Generic.List[object]]::new()

function Add-Failure([string]$Step, [string]$Message) {
    $entry = "[$Step] $Message"
    $failures.Add($entry)
    Write-Host "FAIL $entry" -ForegroundColor Red
}

function Invoke-Probe {
    param([string[]]$Arguments)
    $raw = & $ProbeExe @Arguments 2>&1
    $text = ($raw | ForEach-Object { [string]$_ }) -join "`n"
    $jsonLine = ($raw | ForEach-Object { [string]$_ } | Where-Object { $_.Trim().StartsWith('{') } | Select-Object -Last 1)
    if ([string]::IsNullOrWhiteSpace($jsonLine)) {
        throw "WindowProbe returned non-JSON output (exit=$LASTEXITCODE): $text"
    }
    return ($jsonLine | ConvertFrom-Json -Depth 16)
}

function Send-Control {
    param([string]$PipeName, [hashtable]$Payload, [int]$TimeoutMs = 15000)
    $json = $Payload | ConvertTo-Json -Compress -Depth 8
    return Invoke-Probe -Arguments @('pipe', '--name', $PipeName, '--json', $json, '--timeout-ms', "$TimeoutMs")
}

function Wait-ControlReady {
    param([string]$PipeName, [System.Diagnostics.Process]$Proc, [bool]$RequireUnlocked, [int]$TimeoutSeconds = 30)
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    $lastResp = $null
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($Proc.HasExited) {
            throw "ClipBridgeShell_CS exited prematurely with code $($Proc.ExitCode)."
        }
        try {
            $resp = Send-Control -PipeName $PipeName -Payload @{ cmd = 'ping' } -TimeoutMs 2000
            $lastResp = $resp
            if ($resp.ok -eq $true -and $resp.window.hwnd -gt 0) {
                if (-not $RequireUnlocked -or $resp.window.isUnlocked -eq $true) {
                    return $resp
                }
            }
        } catch {
            # Pipe not listening yet.
        }
        Start-Sleep -Milliseconds 250
    }
    $state = if ($lastResp) { $lastResp | ConvertTo-Json -Compress -Depth 6 } else { 'no response' }
    throw "Timed out waiting for ClipBridgeShell_CS test pipe '$PipeName' (last=$state)."
}

function Start-IsolatedInstance {
    param(
        [string]$TestId,
        [string]$DataRoot,
        [string]$PipeName,
        [string]$Theme = 'Default',
        [string]$Lang = 'zh-CN',
        [int]$Width = 1280,
        [int]$Height = 760,
        [switch]$AuthGate
    )

    if (Test-Path -LiteralPath $DataRoot) {
        Remove-Item -LiteralPath $DataRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
    $null = New-Item -ItemType Directory -Force -Path $DataRoot

    $argList = @(
        '--test-mode',
        "--test-id=$TestId",
        "--data-root=$DataRoot",
        "--test-pipe=$PipeName",
        "--theme=$Theme",
        "--lang=$Lang",
        "--width=$Width",
        "--height=$Height"
    )
    if ($AuthGate) { $argList += '--auth-gate' }

    $psi = [System.Diagnostics.ProcessStartInfo]::new($Exe)
    $psi.WorkingDirectory = Split-Path -Parent $Exe
    $psi.UseShellExecute = $false
    foreach ($a in $argList) { $psi.ArgumentList.Add($a) }
    $psi.Environment['CB_TEST_LOOPBACK_ONLY'] = '1'
    $proc = [System.Diagnostics.Process]::Start($psi)
    if ($null -eq $proc) { throw "Failed to start $Exe" }
    return $proc
}

function Stop-IsolatedInstance {
    param([System.Diagnostics.Process]$Proc, [string]$PipeName, [string]$DataRoot)
    if ($null -ne $Proc -and -not $Proc.HasExited) {
        try { $null = Send-Control -PipeName $PipeName -Payload @{ cmd = 'shutdown' } -TimeoutMs 3000 } catch { }
        if (-not $Proc.WaitForExit(5000)) {
            try { $Proc.Kill($true) } catch { }
            $null = $Proc.WaitForExit(3000)
        }
    }
    if ($null -ne $Proc) { $Proc.Dispose() }
    if (-not $KeepData -and (Test-Path -LiteralPath $DataRoot)) {
        Start-Sleep -Milliseconds 200
        Remove-Item -LiteralPath $DataRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Audit-Step {
    param(
        [string]$Name,
        [object]$Layout,
        [System.Diagnostics.Process]$Proc,
        [switch]$CheckNavigationMica,
        [switch]$CheckSettingsAlignment,
        [string]$ExpectedPage = '',
        [string]$ExpectedTheme = '',
        [string]$ExpectedLang = '',
        [int]$MinSettingsCards = 0,
        [int]$MinCanvases = 0,
        [int]$MinImages = 0
    )

    Write-Host "==> [step] $Name" -ForegroundColor Cyan
    if (-not $Layout.ok) {
        Add-Failure $Name "inspectLayout failed: $($Layout.error)"
        return
    }

    $win = $Layout.window
    if ($ExpectedPage -and $win.currentPage -ne $ExpectedPage) {
        Add-Failure $Name "expected page '$ExpectedPage', got '$($win.currentPage)'"
    }
    if ($ExpectedTheme -and $win.actualTheme -ne $ExpectedTheme) {
        Add-Failure $Name "expected ActualTheme '$ExpectedTheme', got '$($win.actualTheme)'"
    }
    if ($ExpectedLang -and $win.language -ne $ExpectedLang) {
        Add-Failure $Name "expected language '$ExpectedLang', got '$($win.language)'"
    }

    if (-not $AllowForeground) {
        $fg = Invoke-Probe -Arguments @('check-foreground', '--pid', "$($Proc.Id)")
        if ($fg.ownedBecameForeground -eq $true -or $win.isForeground -eq $true) {
            Add-Failure $Name "test window stole foreground focus (pid=$($Proc.Id))"
        }
    }

    if ($CheckNavigationMica -and $Layout.PSObject.Properties.Name -contains 'navigationContentGrid') {
        $cg = $Layout.navigationContentGrid
        if (-not $cg.found) {
            Add-Failure $Name 'NavigationView ContentGrid was not found in visual tree'
        } else {
            if ([int]$cg.backgroundAlpha -ne 0) {
                Add-Failure $Name "NavigationView ContentGrid background is NOT transparent ($($cg.backgroundRgba), alpha=$($cg.backgroundAlpha)); opaque gray box regression!"
            }
            if ([int]$cg.borderBrushAlpha -ne 0 -and $cg.borderThickness -ne '0,0,0,0') {
                Add-Failure $Name "NavigationView ContentGrid border is visible (brush=$($cg.borderBrushRgba), thickness=$($cg.borderThickness))"
            }
        }
    }

    if ($CheckSettingsAlignment -and $Layout.PSObject.Properties.Name -contains 'alignment') {
        $al = $Layout.alignment
        if ([int]$al.settingsCardCount -lt 8) {
            Add-Failure $Name "expected >= 8 SettingsCards on SettingsPage, got $($al.settingsCardCount)"
        } elseif ($al.PSObject.Properties.Name -contains 'headerToCardLeftDelta') {
            $delta = [double]$al.headerToCardLeftDelta
            if ($delta -gt 2.5) {
                Add-Failure $Name "SettingsPage header-to-card misalignment: headerLeft=$($al.titleLeft), cardLeft=$($al.firstCardLeft), delta=${delta}px (>2.5px)"
            }
            $gapDiff = [Math]::Abs([double]$al.cardLeftGapInPage - [double]$al.cardRightGapInPage)
            if ($gapDiff -gt 4.0) {
                Add-Failure $Name "SettingsPage centered column is skewed: leftGap=$($al.cardLeftGapInPage), rightGap=$($al.cardRightGapInPage), diff=${gapDiff}px"
            }
        } else {
            Add-Failure $Name 'SettingsPage alignment telemetry missing headerToCardLeftDelta'
        }
    }

    if ($Layout.PSObject.Properties.Name -contains 'textAudit') {
        $ta = $Layout.textAudit
        if ([int]$ta.rawKeyLeakCount -gt 0) {
            Add-Failure $Name "raw localization key leak detected: $(($ta.rawKeyLeaks | ConvertTo-Json -Compress))"
        }
        if ([int]$ta.overflowCount -gt 0) {
            Add-Failure $Name "horizontal text overflow ($($ta.overflowCount) items): $(($ta.overflows | ConvertTo-Json -Compress))"
        }
    }

    if ($Layout.PSObject.Properties.Name -contains 'elementCounts') {
        $ec = $Layout.elementCounts
        if ($MinSettingsCards -gt 0 -and [int]$ec.settingsCards -lt $MinSettingsCards) {
            Add-Failure $Name "expected >= $MinSettingsCards SettingsCards, got $($ec.settingsCards)"
        }
        if ($MinCanvases -gt 0 -and [int]$ec.canvases -lt $MinCanvases) {
            Add-Failure $Name "expected >= $MinCanvases visible Canvases, got $($ec.canvases)"
        }
        if ($MinImages -gt 0 -and [int]$ec.images -lt $MinImages) {
            Add-Failure $Name "expected >= $MinImages visible Images, got $($ec.images)"
        }
    }

    $captureResult = $null
    if (-not $SkipCapture) {
        $shotPath = Join-Path $shotsDir "$Name.png"
        try {
            $captureResult = Invoke-Probe -Arguments @('capture', '--hwnd', "$($win.hwnd)", '--out', $shotPath, '--timeout-ms', '6000')
            if (-not $captureResult.ok) {
                Add-Failure $Name "WGC capture failed: $($captureResult.error)"
            } else {
                if ([int]$captureResult.contrast -lt 8) {
                    Add-Failure $Name "captured PNG appears blank/flat (contrast=$($captureResult.contrast) < 8): $shotPath"
                }
                if ($CheckNavigationMica -and $win.micaActive -eq $true -and $captureResult.samples) {
                    $delta = [int]$captureResult.samples.maxDeltaLeftPaneVsRightMargin
                    Write-Host ("   WGC {0}x{1} contrast={2} leftPane={3} rightMargin={4} delta={5}" -f `
                        $captureResult.width, $captureResult.height, $captureResult.contrast, `
                        $captureResult.samples.leftPane.hex, $captureResult.samples.rightMargin.hex, $delta)
                } else {
                    Write-Host ("   WGC {0}x{1} contrast={2}" -f $captureResult.width, $captureResult.height, $captureResult.contrast)
                }
            }
        } catch {
            Add-Failure $Name "WGC capture exception: $($_.Exception.Message)"
        }
    }

    $stepResults.Add([ordered]@{
        name    = $Name
        layout  = $Layout
        capture = $captureResult
    })
}

$runId = [guid]::NewGuid().ToString('N').Substring(0, 10)
$mainPipe = "ClipBridge.UiVerify.$runId"
$mainData = Join-Path ([IO.Path]::GetTempPath()) "ClipBridge-UiVerify-$runId"
$mainProc = $null

try {
    Write-Host "==> Starting isolated ClipBridgeShell_CS (suite=$Suite, data=$mainData)..." -ForegroundColor Cyan
    $mainProc = Start-IsolatedInstance -TestId "verify-$runId" -DataRoot $mainData -PipeName $mainPipe -Theme 'Default' -Lang 'zh-CN' -Width 1280 -Height 760
    $ready = Wait-ControlReady -PipeName $mainPipe -Proc $mainProc -RequireUnlocked $true -TimeoutSeconds 35
    Write-Host ("   Ready pid={0} hwnd=0x{1:X} dpi={2} theme={3} lang={4} mica={5}" -f `
        $mainProc.Id, [long]$ready.window.hwnd, $ready.window.dpi, $ready.window.actualTheme, $ready.window.language, $ready.window.micaActive)

    # Seed deterministic text + pinned + image history items.
    $seeded = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'seedFixture' }
    if (-not $seeded.ok) { Add-Failure 'seedFixture' "failed to seed fixture: $($seeded.error)" }
    else { Write-Host "   Seeded fixture items: $($seeded.seededCount)" }

    # Ensure logs page is enabled for verification.
    $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'setLogsEnabled'; enabled = $true }

    # 1. SettingsPage (Follow System / Default theme) — verifies Mica transparency & alignment.
    $sDefault = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'navigate'; page = 'Settings' }
    Audit-Step -Name 'settings-default-zh' -Layout $sDefault -Proc $mainProc -CheckNavigationMica -CheckSettingsAlignment -ExpectedPage 'SettingsPage' -ExpectedLang 'zh-CN' -MinSettingsCards 10

    # 2. SettingsPage Dark + Light + en-US live switch.
    $sDark = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'setTheme'; theme = 'Dark' }
    Audit-Step -Name 'settings-dark-zh' -Layout $sDark -Proc $mainProc -CheckNavigationMica -CheckSettingsAlignment -ExpectedPage 'SettingsPage' -ExpectedTheme 'Dark'

    $sLight = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'setTheme'; theme = 'Light' }
    Audit-Step -Name 'settings-light-zh' -Layout $sLight -Proc $mainProc -CheckNavigationMica -CheckSettingsAlignment -ExpectedPage 'SettingsPage' -ExpectedTheme 'Light'

    $sEn = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'setLanguage'; language = 'en-US' }
    Audit-Step -Name 'settings-light-en' -Layout $sEn -Proc $mainProc -CheckNavigationMica -CheckSettingsAlignment -ExpectedPage 'SettingsPage' -ExpectedTheme 'Light' -ExpectedLang 'en-US'

    # Switch back to Dark + zh-CN for remaining pages.
    $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'setTheme'; theme = 'Dark' }
    $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'setLanguage'; language = 'zh-CN' }

    # 3. HomePage
    $homeLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'navigate'; page = 'Home' }
    Audit-Step -Name 'home-dark-zh' -Layout $homeLayout -Proc $mainProc -CheckNavigationMica -ExpectedPage 'HomePage' -ExpectedTheme 'Dark' -MinCanvases 3

    # 4. HistoryPage (select text & image)
    $histLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'navigate'; page = 'History' }
    $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'selectHistory'; kind = 'Text' }
    $histLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'inspectLayout' }
    Audit-Step -Name 'history-text-dark-zh' -Layout $histLayout -Proc $mainProc -CheckNavigationMica -ExpectedPage 'HistoryPage'

    $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'selectHistory'; kind = 'Image' }
    Start-Sleep -Milliseconds 350
    $histImgLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'inspectLayout' }
    Audit-Step -Name 'history-image-dark-zh' -Layout $histImgLayout -Proc $mainProc -CheckNavigationMica -ExpectedPage 'HistoryPage' -MinImages 1

    # 5. TransfersPage
    $txLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'navigate'; page = 'Transfers' }
    Audit-Step -Name 'transfers-dark-zh' -Layout $txLayout -Proc $mainProc -CheckNavigationMica -ExpectedPage 'TransfersPage'

    # 6. DevicesPage
    $devLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'navigate'; page = 'Devices' }
    Audit-Step -Name 'devices-dark-zh' -Layout $devLayout -Proc $mainProc -CheckNavigationMica -ExpectedPage 'DevicesPage'

    # 7. LogsPage
    $logsLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'navigate'; page = 'Logs' }
    Audit-Step -Name 'logs-dark-zh' -Layout $logsLayout -Proc $mainProc -CheckNavigationMica -ExpectedPage 'LogsPage'

    if ($Suite -eq 'full') {
        # Narrow layout (760x700) across key pages.
        $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'resize'; width = 760; height = 700 }
        foreach ($pair in @(@('Settings', 'SettingsPage'), @('Home', 'HomePage'), @('History', 'HistoryPage'), @('Devices', 'DevicesPage'), @('Transfers', 'TransfersPage'))) {
            $nLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'navigate'; page = $pair[0] }
            $checkAlign = ($pair[0] -eq 'Settings')
            Audit-Step -Name ("narrow-{0}-dark-zh" -f $pair[0].ToLowerInvariant()) -Layout $nLayout -Proc $mainProc -CheckNavigationMica -CheckSettingsAlignment:$checkAlign -ExpectedPage $pair[1]
        }

        # Restore wide layout, check Light + en-US across pages.
        $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'resize'; width = 1280; height = 760 }
        $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'setTheme'; theme = 'Light' }
        $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'setLanguage'; language = 'en-US' }
        foreach ($pair in @(@('Home', 'HomePage'), @('History', 'HistoryPage'), @('Devices', 'DevicesPage'), @('Transfers', 'TransfersPage'))) {
            $enLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'navigate'; page = $pair[0] }
            Audit-Step -Name ("{0}-light-en" -f $pair[0].ToLowerInvariant()) -Layout $enLayout -Proc $mainProc -CheckNavigationMica -ExpectedPage $pair[1] -ExpectedTheme 'Light' -ExpectedLang 'en-US'
        }

        # QuickPaste popup window check.
        $qpLayout = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'showQuickPaste' }
        Audit-Step -Name 'quickpaste-popup' -Layout $qpLayout -Proc $mainProc
        $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'hideQuickPaste' }
    }
} finally {
    Stop-IsolatedInstance -Proc $mainProc -PipeName $mainPipe -DataRoot $mainData
}

if ($Suite -eq 'full') {
    $authPipe = "ClipBridge.UiVerify.Auth.$runId"
    $authData = Join-Path ([IO.Path]::GetTempPath()) "ClipBridge-UiVerify-Auth-$runId"
    $authProc = $null
    try {
        Write-Host '==> Starting isolated AuthGate instance...' -ForegroundColor Cyan
        $authProc = Start-IsolatedInstance -TestId "auth-$runId" -DataRoot $authData -PipeName $authPipe -Theme 'Dark' -Lang 'zh-CN' -Width 1100 -Height 720 -AuthGate
        $authReady = Wait-ControlReady -PipeName $authPipe -Proc $authProc -RequireUnlocked $false -TimeoutSeconds 25
        Start-Sleep -Milliseconds 600
        $authLayout = Send-Control -PipeName $authPipe -Payload @{ cmd = 'inspectLayout' }
        Audit-Step -Name 'authgate-dark-zh' -Layout $authLayout -Proc $authProc
    } finally {
        Stop-IsolatedInstance -Proc $authProc -PipeName $authPipe -DataRoot $authData
    }
}

$summary = [ordered]@{
    schemaVersion  = 1
    label          = $Label
    suite          = $Suite
    exe            = $Exe
    skipCapture    = [bool]$SkipCapture
    status         = if ($failures.Count -eq 0) { 'passed' } else { 'failed' }
    stepCount      = $stepResults.Count
    failureCount   = $failures.Count
    failures       = @($failures)
    steps          = @($stepResults)
    generatedAtUtc = [DateTime]::UtcNow.ToString('o')
}

$summaryPath = Join-Path $outDir 'summary.json'
[IO.File]::WriteAllText($summaryPath, ($summary | ConvertTo-Json -Depth 16), [Text.UTF8Encoding]::new($false))

Write-Host ''
Write-Host ("UI Verify summary: status={0} steps={1} failures={2}" -f $summary.status, $summary.stepCount, $summary.failureCount) -ForegroundColor $(if ($failures.Count -eq 0) { 'Green' } else { 'Red' })
Write-Host "Summary JSON: $summaryPath"
Write-Host "Screenshots : $shotsDir"

if ($failures.Count -gt 0) {
    exit 1
}
exit 0
