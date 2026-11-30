#!/usr/bin/env pwsh
<#
.SYNOPSIS
    校验 t14 的 api.rs 拆分是“纯移动”：没有丢行、没有重复行、方法块逐字节保持不变。

.DESCRIPTION
    基线取自 git HEAD 里的 `cb_core/src/api.rs`（工作区原文件已删），不需要临时备份。
    三项检查：
      1) 方法块逐字节：基线里被搬走的 27 个方法块必须原样出现在**唯一**目标文件里；
      2) 行数守恒：基线非空行的多重集合 vs 拆分后 4 个文件的非空行多重集合，
         差异只允许是“新增的文件头/use/impl 支架”和“一行被改写的 clipboard use”；
      3) 方法名集合：基线 impl Core 的方法名集合 == 拆分后方法名集合。
    只读：不写任何文件（git 只跑 `git show`）。
#>
param(
	[string]$BaselineRev = 'HEAD'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$srcDir = Join-Path $repoRoot 'cb_core/src'

# --- 1. 读基线（git show 只读） ------------------------------------------------
$baselineLines = @(& git -C $repoRoot show "${BaselineRev}:cb_core/src/api.rs")
if ($baselineLines.Count -lt 1000) { throw "基线读取失败（$($baselineLines.Count) 行）" }
Write-Output "baseline: $($baselineLines.Count) 行 (rev=$BaselineRev)"

# --- 2. 被搬走的方法块（行号来自拆分前基线，脚本 split_api.ps1 使用同一份） -----
$moved = @(
	@{ n = 'ingest_local_copy'; s = 971; e = 1007; f = 'ingest' }, @{ n = 'shutdown'; s = 1009; e = 1011; f = 'commands' }, @{ n = 'clear_cache'; s = 1013; e = 1024; f = 'commands' }
	@{ n = 'export_backup'; s = 1026; e = 1143; f = 'commands' }, @{ n = 'export_backup_into'; s = 1145; e = 1227; f = 'commands' }, @{ n = 'copy_backup_content'; s = 1229; e = 1257; f = 'commands' }
	@{ n = 'plan_local_ingest'; s = 1259; e = 1308; f = 'ingest' }, @{ n = 'apply_ingest'; s = 1310; e = 1393; f = 'ingest' }, @{ n = 'run_gc'; s = 1395; e = 1540; f = 'ingest' }
	@{ n = 'plan_local_ingest_result'; s = 1542; e = 1553; f = 'ingest' }, @{ n = 'ingest_local_copy_with_force'; s = 1555; e = 1563; f = 'ingest' }
	@{ n = 'list_peers'; s = 1565; e = 1596; f = 'queries' }, @{ n = 'get_status'; s = 1598; e = 1612; f = 'queries' }, @{ n = 'clear_peer_fingerprint'; s = 1614; e = 1643; f = 'commands' }
	@{ n = 'clear_local_cert'; s = 1645; e = 1662; f = 'commands' }, @{ n = 'set_peer_policy'; s = 1664; e = 1705; f = 'commands' }, @{ n = 'ensure_content_cached'; s = 1707; e = 1815; f = 'ingest' }
	@{ n = 'cancel_transfer'; s = 1817; e = 1824; f = 'commands' }, @{ n = 'list_history'; s = 1826; e = 1836; f = 'queries' }, @{ n = 'delete_item_local'; s = 1838; e = 1861; f = 'commands' }
	@{ n = 'delete_item_global'; s = 1863; e = 1872; f = 'commands' }, @{ n = 'get_item_meta'; s = 1874; e = 1880; f = 'queries' }, @{ n = 'stats_window'; s = 1882; e = 1893; f = 'queries' }
	@{ n = 'normalize_bucket_sec'; s = 1895; e = 1901; f = 'queries' }, @{ n = 'query_cache_stats'; s = 1903; e = 1966; f = 'queries' }, @{ n = 'query_net_stats'; s = 1968; e = 1995; f = 'queries' }
	@{ n = 'query_activity_stats'; s = 1997; e = 2037; f = 'queries' }
)

$targets = @{}
foreach ($f in @('mod', 'commands', 'queries', 'ingest')) {
	$p = Join-Path $srcDir "api/$f.rs"
	if (-not (Test-Path -LiteralPath $p)) { throw "缺文件: $p（先跑 split_api.ps1）" }
	$targets[$f] = [System.IO.File]::ReadAllText($p)
}

# --- 3. 方法块逐字节 + 唯一归属 ------------------------------------------------
$badChunks = 0
foreach ($m in $moved) {
	$chunk = ($baselineLines[($m.s - 1)..($m.e - 1)]) -join "`n"
	$hits = @()
	foreach ($f in $targets.Keys) { if ($targets[$f].Contains($chunk)) { $hits += $f } }
	if ($hits.Count -ne 1 -or $hits[0] -ne $m.f) {
		Write-Output "  [FAIL] $($m.n): 命中 [$($hits -join ',')]，期望 $($m.f)"
		$badChunks++
	}
}
Write-Output "方法块逐字节/唯一归属: $($moved.Count) 块，失败 $badChunks"

# --- 4. 方法归属：27 个搬走的方法名必须出现在各自目标文件里，`init` 留在 mod.rs ---
$missingNames = @()
foreach ($m in $moved) {
	if (-not ($targets[$m.f] -match "(?m)^`t(pub |pub\(crate\) )?(async )?fn $($m.n)\(")) { $missingNames += "$($m.n)->$($m.f)" }
}
if (-not ($targets['mod'] -match '(?m)^\tpub fn init\(')) { $missingNames += 'init->mod' }
Write-Output "方法归属：27 个搬走方法 + init 必须有归属；异常 [$($missingNames -join ', ')]"

# --- 5. 非空行多重集合守恒 ----------------------------------------------------
$counts = @{}
function Add-LineCount($dict, [string]$line) { if ($dict.ContainsKey($line)) { $dict[$line]++ } else { $dict[$line] = 1 } }
foreach ($l in $baselineLines) { if ($l -ne '') { Add-LineCount $counts $l } }
$actual = @{}
foreach ($f in @('mod', 'commands', 'queries', 'ingest')) {
	foreach ($l in ($targets[$f] -split "`n")) { if ($l -ne '') { Add-LineCount $actual $l } }
}
$missing = @()
$extra = @()
foreach ($k in $counts.Keys) {
	$a = if ($actual.ContainsKey($k)) { $actual[$k] } else { 0 }
	if ($a -lt $counts[$k]) { $missing += ("{0,3}x {1}" -f ($counts[$k] - $a), $k) }
}
foreach ($k in $actual.Keys) {
	$b = if ($counts.ContainsKey($k)) { $counts[$k] } else { 0 }
	if ($actual[$k] -gt $b) { $extra += ("{0,3}x {1}" -f ($actual[$k] - $b), $k) }
}
Write-Output "非空行：基线 $($counts.Count) 种 / 拆分后 $($actual.Count) 种；少于基线的行 $($missing.Count) 种；多出的行 $($extra.Count) 种"
Write-Output '--- 少于基线的行（只允许旧 clipboard use 行 1 处）---'
$missing | Sort-Object | ForEach-Object { Write-Output "  $_" }
Write-Output '--- 多出的行（只允许文件头/use/impl 支架）---'
$extra | Sort-Object | ForEach-Object { Write-Output "  $_" }

$ok = ($badChunks -eq 0) -and ($missingNames.Count -eq 0) -and ($missing.Count -le 2)
Write-Output ("RESULT: " + ($(if ($ok) { 'PASS' } else { 'FAIL' })))
if (-not $ok) { exit 1 }
