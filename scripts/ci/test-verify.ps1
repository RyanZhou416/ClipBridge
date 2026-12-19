#Requires -Version 7.0
<#
.SYNOPSIS
    Unit tests for scripts/verify.ps1 changed-file routing rules.
#>
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$verifyScript = Join-Path $repo 'scripts/verify.ps1'

$passed = 0
$failed = 0

function Assert-Plan {
    param(
        [string]$Name,
        [string[]]$Files,
        [string[]]$MustInclude,
        [string[]]$MustExclude = @()
    )
    $raw = & pwsh -NoProfile -File $verifyScript -DryRun -AsJson -Files $Files
    if ($LASTEXITCODE -ne 0) {
        Write-Host "FAIL [$Name]: verify.ps1 exited $LASTEXITCODE" -ForegroundColor Red
        $script:failed++
        return
    }
    $doc = ($raw -join "`n") | ConvertFrom-Json -Depth 8
    $ids = @($doc.steps | ForEach-Object { [string]$_.id })
    $errs = [System.Collections.Generic.List[string]]::new()
    foreach ($inc in $MustInclude) {
        if ($ids -notcontains $inc) { $errs.Add("missing '$inc' (got: $($ids -join ', '))") }
    }
    foreach ($exc in $MustExclude) {
        if ($ids -contains $exc) { $errs.Add("unexpected '$exc' (got: $($ids -join ', '))") }
    }
    if ($errs.Count -gt 0) {
        Write-Host "FAIL [$Name]: $($errs -join '; ')" -ForegroundColor Red
        $script:failed++
    } else {
        Write-Host "PASS [$Name] -> $($ids -join ', ')" -ForegroundColor Green
        $script:passed++
    }
}

Assert-Plan -Name 'docs-only' `
    -Files @('AGENTS.md') `
    -MustInclude @('ci-config') `
    -MustExclude @('cargo-test', 'windows-ci', 'ui-verify-smoke', 'ui-verify-full')

Assert-Plan -Name 'rust-core' `
    -Files @('crates/cb_core/src/lib.rs') `
    -MustInclude @('arch-gates', 'cargo-fmt', 'cargo-clippy', 'cargo-test', 'verify-ffi-surface') `
    -MustExclude @('windows-ci', 'ui-verify-full')

Assert-Plan -Name 'rust-ffi' `
    -Files @('crates/cb_core_ffi/src/lib.rs') `
    -MustInclude @('cargo-test', 'verify-ffi-surface', 'windows-ci')

Assert-Plan -Name 'cargo-lock-triggers-notices' `
    -Files @('Cargo.lock') `
    -MustInclude @('cargo-test', 'check-notices')

Assert-Plan -Name 'core-csharp-triggers-aot' `
    -Files @('platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS.Core/ViewLogic/DisplayFormatters.cs') `
    -MustInclude @('windows-ci', 'core-aot-trim') `
    -MustExclude @('ui-verify-full')

Assert-Plan -Name 'xaml-page-triggers-full-ui' `
    -Files @('platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/Views/DevicesPage.xaml') `
    -MustInclude @('windows-ci', 'ui-verify-full')

Assert-Plan -Name 'window-probe-triggers-full-ui' `
    -Files @('tools/window-probe/HiddenDesktopHost.cs') `
    -MustInclude @('ui-verify-full')

Assert-Plan -Name 'nightly-workflow-triggers-release-tests' `
    -Files @('.github/workflows/nightly-windows.yml') `
    -MustInclude @('ci-config-full', 'test-plan', 'test-release-workflow')

Write-Host "`ntest-verify summary: passed=$passed failed=$failed" -ForegroundColor $(if ($failed -eq 0) { 'Green' } else { 'Red' })
if ($failed -gt 0) { exit 1 }
exit 0
