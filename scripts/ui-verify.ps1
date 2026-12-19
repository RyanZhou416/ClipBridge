#Requires -Version 7.0
<#
.SYNOPSIS
    100% offscreen (hidden-desktop) real-window UI verification & screenshot audit
    for ClipBridge (migrated from Argus's ui-shots / ui-smoke + CreateDesktop workflow).

.DESCRIPTION
    By default, runs ClipBridgeShell_CS inside a dedicated invisible Win32 Desktop
    (CreateDesktopW, never SwitchDesktop) under a 2 GiB KILL_ON_JOB_CLOSE Job Object.
    Zero pixels appear on the user's screen, zero taskbar buttons flash, and focus is
    physically isolated. Offscreen frames are captured via PrintWindow(PW_RENDERFULLCONTENT)
    from a worker thread attached to the hidden desktop.

    Pass -VisibleWgc only when explicitly testing live desktop wallpaper Mica sampling
    via Windows.Graphics.Capture (still strictly bottom-most, WS_EX_NOACTIVATE |
    WS_EX_TOOLWINDOW, EnableWindow(false), and guarded by a 50ms foreground watchdog).
#>
[CmdletBinding()]
param(
    [string]$Label = '',
    [ValidateSet('smoke', 'full')]
    [string]$Suite = 'smoke',
    [string]$StepsFile = '',
    [string]$Exe = '',
    [string]$ProbeExe = '',
    [switch]$VisibleWgc,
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

if ([string]::IsNullOrWhiteSpace($StepsFile)) {
    $StepsFile = Join-Path $repo "tools/window-probe/steps/$Suite.json"
}
$StepsFile = [IO.Path]::GetFullPath($StepsFile)
if (-not (Test-Path -LiteralPath $StepsFile -PathType Leaf)) {
    throw "Steps file not found: $StepsFile"
}
$plan = [IO.File]::ReadAllText($StepsFile) | ConvertFrom-Json -Depth 16

$allowPath = Join-Path $repo 'tools/window-probe/audit-allow.json'
$allowEntries = @()
if (Test-Path -LiteralPath $allowPath -PathType Leaf) {
    $allowDoc = [IO.File]::ReadAllText($allowPath) | ConvertFrom-Json -Depth 8
    if ($null -ne $allowDoc -and $null -ne $allowDoc.PSObject.Properties['entries'] -and $null -ne $allowDoc.entries) {
        $allowEntries = @($allowDoc.entries)
    }
}

function Test-HasProp([object]$Obj, [string]$Key) {
    return ($null -ne $Obj) -and ($null -ne $Obj.PSObject.Properties[$Key])
}

$useHiddenDesktop = -not [bool]$VisibleWgc
$modeLabel = if ($useHiddenDesktop) { 'hidden-desktop (offscreen)' } else { 'visible-bottom (WGC)' }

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

function Test-IsAllowed([string]$StepName, [string]$Rule, [string]$Needle = '') {
    foreach ($entry in $allowEntries) {
        if ([string]$entry.step -ne $StepName -and [string]$entry.step -ne '*') { continue }
        if ([string]$entry.rule -ne $Rule) { continue }
        if (-not [string]::IsNullOrWhiteSpace([string]$entry.match) -and $Needle -notlike "*$($entry.match)*") { continue }
        return $true
    }
    return $false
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

function Send-HostCommand {
    param([object]$Session, [hashtable]$Payload)
    $json = $Payload | ConvertTo-Json -Compress -Depth 8
    $Session.HostProc.StandardInput.WriteLine($json)
    $Session.HostProc.StandardInput.Flush()
    $line = $Session.HostProc.StandardOutput.ReadLine()
    if ([string]::IsNullOrWhiteSpace($line)) {
        throw 'WindowProbe host closed stdout unexpectedly.'
    }
    return ($line | ConvertFrom-Json -Depth 16)
}

function Wait-ControlReady {
    param([string]$PipeName, [object]$Session, [bool]$RequireUnlocked, [int]$TimeoutSeconds = 35)
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    $lastResp = $null
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($Session.HostProc.HasExited) {
            throw "WindowProbe host exited prematurely (code=$($Session.HostProc.ExitCode))."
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

function Start-IsolatedSession {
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
        'host',
        '--exe', $Exe,
        $(if ($useHiddenDesktop) { '--hidden-desktop' } else { '--visible-bottom' }),
        '--',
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

    $psi = [System.Diagnostics.ProcessStartInfo]::new($ProbeExe)
    $psi.WorkingDirectory = Split-Path -Parent $ProbeExe
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($a in $argList) { $psi.ArgumentList.Add($a) }
    $psi.Environment['CB_TEST_LOOPBACK_ONLY'] = '1'
    $hostProc = [System.Diagnostics.Process]::Start($psi)
    if ($null -eq $hostProc) { throw "Failed to start $ProbeExe host" }
    $startedLine = $hostProc.StandardOutput.ReadLine()
    if ([string]::IsNullOrWhiteSpace($startedLine)) {
        $err = $hostProc.StandardError.ReadToEnd()
        throw "WindowProbe host failed to start: $err"
    }
    $started = $startedLine | ConvertFrom-Json -Depth 8
    if ($started.ok -ne $true) {
        throw "WindowProbe host error: $($started.error)"
    }
    return [pscustomobject]@{
        HostProc      = $hostProc
        ChildPid      = [int]$started.pid
        HiddenDesktop = [bool]$started.hiddenDesktop
        DesktopName   = [string]$started.desktopName
        PipeName      = $PipeName
        DataRoot      = $DataRoot
    }
}

function Stop-IsolatedSession {
    param([object]$Session)
    if ($null -eq $Session) { return }
    if ($null -ne $Session.HostProc -and -not $Session.HostProc.HasExited) {
        try { $null = Send-Control -PipeName $Session.PipeName -Payload @{ cmd = 'shutdown' } -TimeoutMs 3000 } catch { }
        try { $null = Send-HostCommand -Session $Session -Payload @{ cmd = 'stop'; waitMs = 4000 } } catch { }
        if (-not $Session.HostProc.WaitForExit(5000)) {
            try { $Session.HostProc.Kill($true) } catch { }
            $null = $Session.HostProc.WaitForExit(3000)
        }
    }
    if ($null -ne $Session.HostProc) { $Session.HostProc.Dispose() }
    if (-not $KeepData -and (Test-Path -LiteralPath $Session.DataRoot)) {
        Start-Sleep -Milliseconds 200
        Remove-Item -LiteralPath $Session.DataRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function ConvertTo-Hashtable([object]$Obj) {
    $ht = @{}
    foreach ($prop in $Obj.PSObject.Properties) {
        $ht[$prop.Name] = $prop.Value
    }
    return $ht
}

function Audit-Step {
    param(
        [string]$Name,
        [object]$Layout,
        [object]$Session,
        [object]$Expect
    )

    Write-Host "==> [step] $Name" -ForegroundColor Cyan
    if (-not $Layout.ok) {
        Add-Failure $Name "inspectLayout failed: $($Layout.error)"
        return
    }

    $win = $Layout.window
    $getExp = {
        param([string]$Key, $Default = $null)
        if (Test-HasProp $Expect $Key) { return $Expect.$Key }
        return $Default
    }

    $expPage = [string](& $getExp 'page' '')
    $expTheme = [string](& $getExp 'theme' '')
    $expLang = [string](& $getExp 'lang' '')
    $checkMica = [bool](& $getExp 'checkMica' $false)
    $checkAlign = [bool](& $getExp 'checkSettingsAlignment' $false)
    $minCards = [int](& $getExp 'minSettingsCards' 0)
    $minCanvases = [int](& $getExp 'minCanvases' 0)
    $minImages = [int](& $getExp 'minImages' 0)
    $minMatches = & $getExp 'minMatches' $null
    $maxMatches = & $getExp 'maxMatches' $null
    $expectToggled = & $getExp 'expectToggled' $null

    if ($expPage -and $win.currentPage -ne $expPage) {
        Add-Failure $Name "expected page '$expPage', got '$($win.currentPage)'"
    }
    if ($expTheme -and $win.actualTheme -ne $expTheme) {
        Add-Failure $Name "expected ActualTheme '$expTheme', got '$($win.actualTheme)'"
    }
    if ($expLang -and $win.language -ne $expLang) {
        Add-Failure $Name "expected language '$expLang', got '$($win.language)'"
    }

    if (-not $AllowForeground) {
        $st = Send-HostCommand -Session $Session -Payload @{ cmd = 'status' }
        if ([int]$st.foregroundTheftCount -gt 0 -or (-not $Session.HiddenDesktop -and $win.isForeground -eq $true)) {
            Add-Failure $Name "test window stole foreground focus on user desktop (count=$($st.foregroundTheftCount), pid=$($Session.ChildPid))"
        }
    }

    if ($checkMica -and (Test-HasProp $Layout 'navigationContentGrid')) {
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

    if ($checkAlign -and (Test-HasProp $Layout 'alignment')) {
        $al = $Layout.alignment
        if ([int]$al.settingsCardCount -lt 8) {
            Add-Failure $Name "expected >= 8 SettingsCards on SettingsPage, got $($al.settingsCardCount)"
        } elseif (Test-HasProp $al 'headerToCardLeftDelta') {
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

    if (Test-HasProp $Layout 'textAudit') {
        $ta = $Layout.textAudit
        if ([int]$ta.rawKeyLeakCount -gt 0) {
            Add-Failure $Name "raw localization key leak detected: $(($ta.rawKeyLeaks | ConvertTo-Json -Compress))"
        }
        if ([int]$ta.overflowCount -gt 0 -and -not (Test-IsAllowed $Name 'overflow')) {
            Add-Failure $Name "horizontal text overflow ($($ta.overflowCount) items): $(($ta.overflows | ConvertTo-Json -Compress))"
        }
        if ((Test-HasProp $ta 'overlapCount') -and [int]$ta.overlapCount -gt 0) {
            $unallowed = @($ta.overlaps | Where-Object { -not (Test-IsAllowed $Name 'overlap' "$($_.first)|$($_.second)") })
            if ($unallowed.Count -gt 0) {
                Add-Failure $Name "overlapping text detected ($($unallowed.Count) pair(s)): $(($unallowed | ConvertTo-Json -Compress))"
            }
        }
    }

    if ($null -ne $minMatches -or $null -ne $maxMatches -or $null -ne $expectToggled) {
        if (-not (Test-HasProp $Layout 'interaction')) {
            Add-Failure $Name 'interaction telemetry missing from response'
        } else {
            $inter = $Layout.interaction
            if ($null -ne $minMatches -and [int]$inter.matchCount -lt [int]$minMatches) {
                Add-Failure $Name "expected matchCount >= $minMatches, got $($inter.matchCount)"
            }
            if ($null -ne $maxMatches -and [int]$inter.matchCount -gt [int]$maxMatches) {
                Add-Failure $Name "expected matchCount <= $maxMatches, got $($inter.matchCount)"
            }
            if ($null -ne $expectToggled -and [bool]$inter.toggled -ne [bool]$expectToggled) {
                Add-Failure $Name "expected pin toggled=$expectToggled, got $($inter.toggled)"
            }
        }
    }

    if (Test-HasProp $Layout 'elementCounts') {
        $ec = $Layout.elementCounts
        if ($minCards -gt 0 -and [int]$ec.settingsCards -lt $minCards) {
            Add-Failure $Name "expected >= $minCards SettingsCards, got $($ec.settingsCards)"
        }
        if ($minCanvases -gt 0 -and [int]$ec.canvases -lt $minCanvases) {
            Add-Failure $Name "expected >= $minCanvases visible Canvases, got $($ec.canvases)"
        }
        if ($minImages -gt 0 -and [int]$ec.images -lt $minImages) {
            Add-Failure $Name "expected >= $minImages visible Images, got $($ec.images)"
        }
    }

    $captureResult = $null
    if (-not $SkipCapture) {
        $shotPath = Join-Path $shotsDir "$Name.png"
        try {
            $capMethod = if ($Session.HiddenDesktop) { 'print' } else { 'auto' }
            $captureResult = Send-HostCommand -Session $Session -Payload @{
                cmd       = 'capture'
                hwnd      = [long]$win.hwnd
                out       = $shotPath
                method    = $capMethod
                timeoutMs = 6000
            }
            if (-not $captureResult.ok) {
                Add-Failure $Name "capture failed: $($captureResult.error)"
            } else {
                if ([int]$captureResult.contrast -lt 8) {
                    Add-Failure $Name "captured PNG appears blank/flat (contrast=$($captureResult.contrast) < 8): $shotPath"
                }
                if ($checkMica -and $win.micaActive -eq $true -and $captureResult.samples) {
                    $delta = [int]$captureResult.samples.maxDeltaLeftPaneVsRightMargin
                    Write-Host ("   [{0}] {1}x{2} contrast={3} leftPane={4} rightMargin={5} delta={6}" -f `
                        $captureResult.method, $captureResult.width, $captureResult.height, $captureResult.contrast, `
                        $captureResult.samples.leftPane.hex, $captureResult.samples.rightMargin.hex, $delta)
                } else {
                    Write-Host ("   [{0}] {1}x{2} contrast={3}" -f $captureResult.method, $captureResult.width, $captureResult.height, $captureResult.contrast)
                }
            }
        } catch {
            Add-Failure $Name "capture exception: $($_.Exception.Message)"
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
$mainSession = $null

try {
    Write-Host "==> Starting isolated ClipBridgeShell_CS (mode=$modeLabel, steps=$($plan.steps.Count), data=$mainData)..." -ForegroundColor Cyan
    $winCfg = $plan.window
    $mainSession = Start-IsolatedSession `
        -TestId "verify-$runId" `
        -DataRoot $mainData `
        -PipeName $mainPipe `
        -Theme ([string]$winCfg.theme) `
        -Lang ([string]$winCfg.lang) `
        -Width ([int]$winCfg.width) `
        -Height ([int]$winCfg.height)
    $ready = Wait-ControlReady -PipeName $mainPipe -Session $mainSession -RequireUnlocked $true -TimeoutSeconds 35
    Write-Host ("   Ready pid={0} hwnd=0x{1:X} hidden={2} dpi={3} theme={4} lang={5} mica={6}" -f `
        $mainSession.ChildPid, [long]$ready.window.hwnd, $mainSession.HiddenDesktop, `
        $ready.window.dpi, $ready.window.actualTheme, $ready.window.language, $ready.window.micaActive)

    if ($plan.seedFixture -eq $true) {
        $seeded = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'seedFixture' }
        if (-not $seeded.ok) { Add-Failure 'seedFixture' "failed to seed fixture: $($seeded.error)" }
        else { Write-Host "   Seeded fixture items: $($seeded.seededCount)" }
    }

    if ($plan.enableLogsPage -eq $true) {
        $null = Send-Control -PipeName $mainPipe -Payload @{ cmd = 'setLogsEnabled'; enabled = $true }
    }

    foreach ($step in @($plan.steps)) {
        $lastResp = $null
        foreach ($action in @($step.actions)) {
            $lastResp = Send-Control -PipeName $mainPipe -Payload (ConvertTo-Hashtable $action)
        }
        if ((Test-HasProp $step 'waitMs') -and [int]$step.waitMs -gt 0) {
            Start-Sleep -Milliseconds ([int]$step.waitMs)
            $lastResp = $null
        }
        $target = if ((Test-HasProp $step 'target') -and $step.target) { [string]$step.target } else { 'main' }
        $layout = if ((Test-HasProp $lastResp 'window')) {
            $lastResp
        } else {
            Send-Control -PipeName $mainPipe -Payload @{ cmd = 'inspectLayout'; target = $target }
        }
        $expectObj = if (Test-HasProp $step 'expect') { $step.expect } else { $null }
        Audit-Step -Name ([string]$step.name) -Layout $layout -Session $mainSession -Expect $expectObj

        if ((Test-HasProp $step 'afterActions') -and $null -ne $step.afterActions) {
            foreach ($after in @($step.afterActions)) {
                $null = Send-Control -PipeName $mainPipe -Payload (ConvertTo-Hashtable $after)
            }
        }
    }
} finally {
    Stop-IsolatedSession -Session $mainSession
}

if ($plan.includeAuthGate -eq $true) {
    $authPipe = "ClipBridge.UiVerify.Auth.$runId"
    $authData = Join-Path ([IO.Path]::GetTempPath()) "ClipBridge-UiVerify-Auth-$runId"
    $authSession = $null
    try {
        Write-Host "==> Starting isolated AuthGate instance (mode=$modeLabel)..." -ForegroundColor Cyan
        $authSession = Start-IsolatedSession -TestId "auth-$runId" -DataRoot $authData -PipeName $authPipe -Theme 'Dark' -Lang 'zh-CN' -Width 1100 -Height 720 -AuthGate
        $null = Wait-ControlReady -PipeName $authPipe -Session $authSession -RequireUnlocked $false -TimeoutSeconds 25
        Start-Sleep -Milliseconds 600
        $authLayout = Send-Control -PipeName $authPipe -Payload @{ cmd = 'inspectLayout' }
        Audit-Step -Name 'authgate-dark-zh' -Layout $authLayout -Session $authSession -Expect $null
    } finally {
        Stop-IsolatedSession -Session $authSession
    }
}

$summary = [ordered]@{
    schemaVersion  = 1
    label          = $Label
    suite          = $Suite
    stepsFile      = $StepsFile
    hiddenDesktop  = $useHiddenDesktop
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
Write-Host ("UI Verify summary: mode={0} status={1} steps={2} failures={3}" -f $modeLabel, $summary.status, $summary.stepCount, $summary.failureCount) -ForegroundColor $(if ($failures.Count -eq 0) { 'Green' } else { 'Red' })
Write-Host "Summary JSON: $summaryPath"
Write-Host "Screenshots : $shotsDir"

if ($failures.Count -gt 0) {
    exit 1
}
exit 0
