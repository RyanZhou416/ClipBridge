#!/usr/bin/env pwsh
<#
.SYNOPSIS
    把 cb_core/src/cas.rs 按 §4.3.1 拆成 content/{mod,blob,fsync,sweep,safety}.rs（纯移动 + 安全校验集中）。

.DESCRIPTION
    目标结构（§4.3.1 / §4.11.2 #6）：
      - mod.rs    Cas 结构 + 构造/访问器 + re-export（crate::content::* 门面）
      - blob.rs   路径解析、原子写（put_if_absent / commit_tmp_file* / materialize* / put_blob）、视图与删除
      - fsync.rs  FsyncPolicy/Decision、DurabilityQueue、FileSyncer、后台补同步
      - sweep.rs  孤儿清扫、磁盘余量、硬链接去重的空间核算
      - safety.rs **唯一路径安全入口**（hash 校验 / canonicalize 越界 / file_name 白名单）

    零行为变更纪律：
      - 方法/条目按行区间**原样搬运**，只做 7 处「调用点改成 safety::*」的等价重写 + 可见性调整；
      - 重写表是白名单，每条都断言命中次数；搬完断言 content 内除 safety.rs 外不再出现
        Sha256Hex::try_from / ensure_within_root / validate_component / safe_join；
      - `cas.rs` 改为显式 `pub use crate::content::{...}` 兼容壳（crate::cas::* 路径不变）。

    -Outline : 只解析并打印归属/行数/函数清单，不写任何文件。
    -Apply   : 生成 content/*.rs，改写 cas.rs 为兼容壳，写证据文件。

.NOTES
    t25 专用。脚本本身不跑任何构建/测试。
#>
param(
	[switch]$Outline,
	[switch]$Apply,
	[string]$OutDirectory = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not $Outline -and -not $Apply) { throw '请显式指定 -Outline（只预览）或 -Apply（写文件）' }
if ($Outline -and $Apply) { throw '-Outline 与 -Apply 不能同时使用' }

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$srcPath = Join-Path $repoRoot 'cb_core/src/cas.rs'
$outDir = Join-Path $repoRoot 'cb_core/src/content'
$reviewMode = ($OutDirectory -ne '')
if ($reviewMode) { $outDir = $OutDirectory }
if (-not (Test-Path -LiteralPath $srcPath)) { throw "找不到源文件: $srcPath" }
if ($Apply -and -not $reviewMode -and (Test-Path -LiteralPath $outDir)) {
	$existing = @(Get-ChildItem -LiteralPath $outDir -Filter '*.rs' -ErrorAction SilentlyContinue)
	$onlySkeleton = ($existing.Count -eq 1 -and $existing[0].Name -eq 'mod.rs' -and ((Get-Content -LiteralPath $existing[0].FullName -Raw) -match 't14 骨架占位'))
	if ($existing.Count -gt 0 -and -not $onlySkeleton) { throw "目标目录已有 .rs 文件，拒绝覆盖: $outDir" }
}

# ---------------------------------------------------------------------------
# 1. 读入 + 词法扫描（字符串/注释/生命周期内部的花括号不计数）
# ---------------------------------------------------------------------------
$text = ([System.IO.File]::ReadAllText($srcPath)) -replace "`r`n", "`n"
$lines = [System.Collections.Generic.List[string]]::new()
foreach ($l in ($text -split "`n")) { $lines.Add($l) }
if ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq '') { $lines.RemoveAt($lines.Count - 1) }
$lineCount = $lines.Count

$depthAtStart = New-Object 'int[]' $lineCount
$stateAtStart = New-Object 'string[]' $lineCount
$stateAtEnd = New-Object 'string[]' $lineCount
$depth = 0
$state = 'code'
$blockNest = 0
$rawHashes = 0
for ($li = 0; $li -lt $lineCount; $li++) {
	$depthAtStart[$li] = $depth
	$stateAtStart[$li] = $state
	$line = $lines[$li]
	$i = 0
	while ($i -lt $line.Length) {
		$c = $line[$i]
		switch ($state) {
			'line_comment' { $i = $line.Length }
			'block_comment' {
				if ($c -eq '/' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '*') { $blockNest++; $i += 2; continue }
				if ($c -eq '*' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '/') { $blockNest--; $i += 2; if ($blockNest -le 0) { $state = 'code'; $blockNest = 0 }; continue }
				$i++
			}
			'string' { if ($c -eq '\') { $i += 2; continue }; if ($c -eq '"') { $state = 'code'; $i++; continue }; $i++ }
			'char' { if ($c -eq '\') { $i += 2; continue }; if ($c -eq "'") { $state = 'code'; $i++; continue }; $i++ }
			'raw' {
				if ($c -eq '"') {
					$ok = $true
					for ($k = 1; $k -le $rawHashes; $k++) { if (($i + $k) -ge $line.Length -or $line[$i + $k] -ne '#') { $ok = $false; break } }
					if ($ok) { $state = 'code'; $i += 1 + $rawHashes; continue }
				}
				$i++
			}
			default {
				if ($c -eq '/' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '/') { $state = 'line_comment'; $i = $line.Length; break }
				if ($c -eq '/' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '*') { $state = 'block_comment'; $blockNest = 1; $i += 2; continue }
				if ($c -eq '"') { $state = 'string'; $i++; continue }
				if ($c -eq 'r') {
					$j = $i + 1; $hashes = 0
					while ($j -lt $line.Length -and $line[$j] -eq '#') { $hashes++; $j++ }
					if ($j -lt $line.Length -and $line[$j] -eq '"') { $state = 'raw'; $rawHashes = $hashes; $i = $j + 1; continue }
				}
				if ($c -eq "'") {
					if (($i + 1) -lt $line.Length -and ([char]::IsLetterOrDigit($line[$i + 1]) -or $line[$i + 1] -eq '_')) {
						$j = $i + 1
						while ($j -lt $line.Length -and ([char]::IsLetterOrDigit($line[$j]) -or $line[$j] -eq '_')) { $j++ }
						if ($j -lt $line.Length -and $line[$j] -eq "'") { $state = 'char' }
						$i = $j
						continue
					}
					$state = 'char'; $i++; continue
				}
				if ($c -eq '{') { $depth++; $i++; continue }
				if ($c -eq '}') { $depth--; $i++; continue }
				$i++
			}
		}
	}
	if ($state -eq 'line_comment') { $state = 'code' }
	$stateAtEnd[$li] = $state
}
if ($depth -ne 0) { throw "花括号不平衡：文件结束时 depth=$depth（词法扫描失败，停止）" }

# ---------------------------------------------------------------------------
# 2. 顶层构造（depth 0）
# ---------------------------------------------------------------------------
$constructs = [System.Collections.Generic.List[object]]::new()
$headerUseIndices = [System.Collections.Generic.List[int]]::new()
$pendingStart = -1
for ($i = 0; $i -lt $lineCount; $i++) {
	if ($stateAtStart[$i] -ne 'code') { continue }
	if ($depthAtStart[$i] -ne 0) { continue }
	$t = $lines[$i].Trim()
	if ($t -eq '') { continue }
	if ($t.StartsWith('#[') -or $t.StartsWith('//')) {
		if ($pendingStart -lt 0) { $pendingStart = $i }
		continue
	}
	if ($t -match '^(pub(\([a-z]+\))?\s+)?use\s') {
		if ($pendingStart -ge 0) { throw "第 $($pendingStart + 1) 行的属性/文档注释后没有跟构造（解析失败）" }
		$headerUseIndices.Add($i)
		continue
	}
	if ($t -match '^(pub(\([a-z]+\))?\s+)?(const|static|type|fn|struct|enum|union|trait|mod|macro_rules!)\b' -or $t -match '^impl\b') {
		$start = if ($pendingStart -ge 0) { $pendingStart } else { $i }
		$constructs.Add([pscustomobject]@{ Start = $start; Header = $i; HeaderText = $t })
		$pendingStart = -1
		continue
	}
}
if ($pendingStart -ge 0) { throw "第 $($pendingStart + 1) 行的属性/文档注释悬空（解析失败）" }
for ($k = 0; $k -lt $constructs.Count; $k++) {
	if ($k + 1 -lt $constructs.Count) { $end = $constructs[$k + 1].Start - 1 } else { $end = $lineCount - 1 }
	while ($end -gt $constructs[$k].Header -and $lines[$end].Trim() -eq '') { $end-- }
	$constructs[$k] | Add-Member -NotePropertyName End -NotePropertyValue $end
}
function Get-ItemName([string]$t) {
	if ($t -match '^impl\b') { return (($t -replace '\s*\{\s*$', '').Trim()) }
	if ($t -match '^(?:pub(?:\([a-z]+\))?\s+)?(?:const|static|type|fn|struct|enum|union|trait|mod)\s+([A-Za-z_][A-Za-z0-9_]*)') { return $Matches[1] }
	throw "无法从条目头解析名字: $t"
}
foreach ($c in $constructs) { $c | Add-Member -NotePropertyName Name -NotePropertyValue (Get-ItemName $c.HeaderText) }

# ---------------------------------------------------------------------------
# 3. impl Cas 的方法、mod tests 的条目（含测试内的 impl 块）
# ---------------------------------------------------------------------------
function Get-BraceItemRange {
	param($Lines, $DepthAtStart, $StateAtEnd, [int]$HeaderIndex, [int]$EndIndex, [int]$ItemDepth)
	$items = [System.Collections.Generic.List[object]]::new()
	$li = $HeaderIndex + 1
	$itemStartPattern = '^' + ("`t" * $ItemDepth) + '(?:pub(?:\([a-z]+\))? )?(?:async )?(?:fn |const |static |type |struct |enum |union |mod |impl )'
	while ($li -lt $EndIndex) {
		if ($DepthAtStart[$li] -eq $ItemDepth -and $Lines[$li] -match $itemStartPattern) {
			$start = $li
			$probe = $li - 1
			while ($probe -gt $HeaderIndex) {
				$trim = $Lines[$probe].Trim()
				if ($DepthAtStart[$probe] -ne $ItemDepth) { break }
				if ($trim -eq '}') { break }
				if ($trim -eq '') { $probe--; continue }
				if ($trim.StartsWith('///') -or $trim.StartsWith('//!') -or $trim.StartsWith('//') -or $trim.StartsWith('#[') -or $trim.StartsWith('/**') -or $trim.StartsWith('*')) { $start = $probe; $probe--; continue }
				break
			}
			$sigLine = $Lines[$li].Trim()
			$end = -1
			$probe = $li
			if ($sigLine -match '^(?:pub(?:\([a-z]+\))?\s+)?(?:const|static|type)\s') {
				for ($probe = $li; $probe -lt $EndIndex; $probe++) {
					if ($StateAtEnd[$probe] -eq 'code' -and $Lines[$probe].TrimEnd().EndsWith(';')) { $end = $probe; break }
				}
			}
			else {
				while ($probe -lt $EndIndex) {
					$probe++
					if ($probe -ge $EndIndex) { break }
					if ($DepthAtStart[$probe] -eq $ItemDepth + 1 -and $Lines[$probe].TrimEnd() -eq ("`t" * $ItemDepth + '}')) { $end = $probe; break }
				}
			}
			if ($end -lt 0) { throw "解析条目结束失败（第 $($li + 1) 行）: $sigLine" }
			$isTest = $false
			for ($a = $start; $a -lt $li; $a++) { if ($Lines[$a].Trim() -match '^#\[(tokio::)?test') { $isTest = $true } }
			$kind = 'fn'
			if ($sigLine -match '^(?:pub(?:\([a-z]+\))?\s+)?const\s') { $kind = 'const' }
			elseif ($sigLine -match '^(?:pub(?:\([a-z]+\))?\s+)?(?:struct|enum|union|trait|type)\s') { $kind = 'type' }
			elseif ($sigLine -match '^impl\b') { $kind = 'impl' }
			$items.Add([pscustomobject]@{ Name = (Get-ItemName $sigLine); Start = $start; End = $end; FnLine = $li; IsTest = $isTest; Kind = $kind })
			$li = $end + 1
			continue
		}
		$li++
	}
	return , $items
}

$implCas = $constructs | Where-Object { $_.HeaderText -eq 'impl Cas {' }
if ($null -eq $implCas) { throw '找不到顶层 `impl Cas {`' }
$casMethods = Get-BraceItemRange -Lines $lines -DepthAtStart $depthAtStart -StateAtEnd $stateAtEnd -HeaderIndex $implCas.Header -EndIndex $implCas.End -ItemDepth 1
if ($casMethods.Count -eq 0) { throw 'impl Cas 内没有解析到方法' }
foreach ($m in $casMethods) { $m | Add-Member -NotePropertyName File -NotePropertyValue $null }

$testMod = $constructs | Where-Object { $_.Name -eq 'tests' }
if ($null -eq $testMod) { throw '找不到 `mod tests`' }
$testItems = Get-BraceItemRange -Lines $lines -DepthAtStart $depthAtStart -StateAtEnd $stateAtEnd -HeaderIndex $testMod.Header -EndIndex $testMod.End -ItemDepth 1
foreach ($t in $testItems) { $t | Add-Member -NotePropertyName File -NotePropertyValue $null }

function Assert-InnerCoverage($construct, $items, $Lines, [string]$label) {
	$covered = New-Object 'bool[]' ($construct.End - $construct.Start + 1)
	foreach ($it in $items) { for ($k = $it.Start; $k -le $it.End; $k++) { $covered[$k - $construct.Start] = $true } }
	$firstStart = ($items | Measure-Object -Property Start -Minimum).Minimum
	for ($k = $construct.Start; $k -le $construct.End; $k++) {
		if ($covered[$k - $construct.Start]) { continue }
		if ($k -lt $firstStart) { continue }
		$trim = $Lines[$k].Trim()
		if ($trim -eq '') { continue }
		if ($k -eq $construct.End -and $trim -eq '}') { continue }
		throw "$label 第 $($k + 1) 行不属于任何条目（疑似丢行）: $trim"
	}
}
Assert-InnerCoverage $implCas $casMethods $lines 'impl Cas'
Assert-InnerCoverage $testMod $testItems $lines 'mod tests'

# ---------------------------------------------------------------------------
# 4. 归属表（未登记一律报错，保证零丢失）
# ---------------------------------------------------------------------------
$ImplCasFile = @{}
function Assign-Method([string]$file, [string[]]$names) {
	foreach ($n in $names) { if ($ImplCasFile.ContainsKey($n)) { throw "方法重复归属: $n" }; $ImplCasFile[$n] = $file }
}
Assign-Method 'mod' @('new', 'new_with_policy', 'new_with_syncer', 'fsync_policy', 'cache_dir')
Assign-Method 'fsync' @('sync_all_file', 'sync_data_file', 'enqueue_background_sync', 'claim_durability_worker', 'stop_durability_worker')
Assign-Method 'blob' @(
	'blob_path', 'blob_exists', 'put_if_absent', 'get_tmp_path',
	'commit_tmp_file', 'commit_tmp_file_inner', 'commit_tmp_file_with_policy',
	'materialize_blob', 'materialize_file', 'put_blob',
	'remove_blob', 'remove_files_views', 'remove_download_views_with_id', 'clear_all',
	'files_dir', 'downloads_dir'
)
Assign-Method 'sweep' @('dir_size', 'total_size_bytes', 'free_space_bytes', 'sweep_orphan_blobs')
# Cas::ensure_within_cache 由 content/safety.rs::ensure_within_cache 取代（不再作为方法输出）
Assign-Method 'drop' @('ensure_within_cache')

$TopFile = @{
	'Cas'                                      = 'mod'
	'FSYNC_POLICY_ENV'                         = 'fsync'
	'LARGE_FILE_FSYNC_THRESHOLD_BYTES'         = 'fsync'
	'DURABILITY_QUEUE_CAPACITY'                = 'fsync'
	'FsyncPolicy'                              = 'fsync'
	'impl FsyncPolicy'                         = 'fsync'
	'FsyncDecision'                            = 'fsync'
	'DurabilityOutcome'                        = 'fsync'
	'CommitOutcome'                            = 'fsync'
	'FileSyncer'                               = 'fsync'
	'OsFileSyncer'                             = 'fsync'
	'impl FileSyncer for OsFileSyncer'         = 'fsync'
	'PendingSync'                              = 'fsync'
	'DurabilityQueue'                          = 'fsync'
	'impl std::fmt::Debug for DurabilityQueue' = 'fsync'
	'ORPHAN_BLOB_MIN_AGE_MS'                   = 'sweep'
	'ORPHAN_SWEEP_DELETE_BATCH'                = 'sweep'
	'DISK_FREE_RESERVE_BYTES'                  = 'sweep'
	'OrphanSweepStats'                         = 'sweep'
	'disk_space_allows'                        = 'sweep'
	'available_disk_bytes'                     = 'sweep'
	'FileId'                                   = 'sweep'
	'file_id'                                  = 'sweep'
}

$TestFile = @{
	'materialize_file_and_tmp_reject_windows_unsafe_names' = 'safety'
	'blob_path_is_validated'                              = 'safety'
	'materialize_file_rejects_unsafe_names'               = 'safety'
	'valid_hash'                                          = 'safety'
	'fsync_policy_parsing_defaults_and_modes'             = 'fsync'
	'fsync_decision_respects_8mib_boundary'               = 'fsync'
	'CountingSyncer'                                      = 'fsync'
	'impl FileSyncer for CountingSyncer'                  = 'fsync'
	'counting_cas'                                        = 'fsync'
	'small_file_commit_calls_sync_all_before_rename'      = 'fsync'
	'large_file_commit_skips_sync_and_marks_pending'      = 'fsync'
	'always_and_never_policies_drive_commit_behavior'     = 'fsync'
	'sync_failure_aborts_commit'                          = 'fsync'
	'durability_queue_is_bounded_and_reports_full'        = 'fsync'
	'remove_blob_removes_view_links_and_frees_bytes'      = 'blob'
	'total_size_counts_hard_linked_views_once'            = 'sweep'
	'set_blob_mtime'                                      = 'sweep'
	'orphan_sweep_deletes_old_unreferenced_and_keeps_referenced_and_fresh' = 'sweep'
	'orphan_sweep_respects_delete_batch'                  = 'sweep'
	'disk_guard_requires_free_space_beyond_reserve'       = 'sweep'
}

foreach ($c in $constructs) {
	if ($c.Name -eq 'impl Cas' -or $c.Name -eq 'tests') { continue }
	if (-not $TopFile.ContainsKey($c.Name)) { throw "顶层构造未登记归属：$($c.Name)（第 $($c.Start + 1) 行）" }
	$c | Add-Member -NotePropertyName File -NotePropertyValue $TopFile[$c.Name]
}
foreach ($m in $casMethods) {
	if (-not $ImplCasFile.ContainsKey($m.Name)) { throw "impl Cas 方法未登记归属：$($m.Name)（第 $($m.FnLine + 1) 行）" }
	$m.File = $ImplCasFile[$m.Name]
}
foreach ($t in $testItems) {
	if (-not $TestFile.ContainsKey($t.Name)) { throw "mod tests 条目未登记归属：$($t.Name)（第 $($t.FnLine + 1) 行）" }
	$t.File = $TestFile[$t.Name]
}
foreach ($n in $ImplCasFile.Keys) { if (-not ($casMethods | Where-Object { $_.Name -eq $n })) { throw "归属表里的方法在 impl Cas 中不存在：$n" } }
foreach ($n in $TestFile.Keys) { if (-not ($testItems | Where-Object { $_.Name -eq $n })) { throw "归属表里的条目在 mod tests 中不存在：$n" } }

# ---------------------------------------------------------------------------
# 5. 行覆盖自检
# ---------------------------------------------------------------------------
$claimed = New-Object 'bool[]' $lineCount
foreach ($i in $headerUseIndices) {
	$j = $i
	while ($j -lt $lineCount) {
		$claimed[$j] = $true
		if ($stateAtEnd[$j] -eq 'code' -and $lines[$j].TrimEnd().EndsWith(';')) { break }
		$j++
	}
}
foreach ($c in $constructs) { for ($i = $c.Start; $i -le $c.End; $i++) { $claimed[$i] = $true } }
$unclaimed = @()
for ($i = 0; $i -lt $lineCount; $i++) { if ($claimed[$i]) { continue }; if ($lines[$i].Trim() -eq '') { continue }; $unclaimed += ($i + 1) }
if ($unclaimed.Count -gt 0) { throw "以下行没有归属（疑似丢代码）：$($unclaimed -join ', ')" }

# ---------------------------------------------------------------------------
# 6. 生成
# ---------------------------------------------------------------------------
$FileOrder = @('mod', 'blob', 'fsync', 'sweep', 'safety')
$FileTitle = @{
	mod    = 'cb_core/src/content/mod.rs'
	blob   = 'cb_core/src/content/blob.rs'
	fsync  = 'cb_core/src/content/fsync.rs'
	sweep  = 'cb_core/src/content/sweep.rs'
	safety = 'cb_core/src/content/safety.rs'
}
$FilePurpose = @{
	blob   = 'blob 路径解析、原子写（临时文件 → rename）、视图物化与删除。'
	fsync  = 'fsync 策略/决策、可注入同步实现、后台 durability 队列。'
	sweep  = '孤儿 blob 清扫、磁盘余量判定、硬链接去重的空间核算。'
	safety = 'content 唯一路径安全入口：hash 校验 / canonicalize 越界 / file_name 白名单。'
}
function Get-Block([int]$start, [int]$end, $Lines) { return ($Lines[$start..$end] -join "`n") }

$blocks = @{}
$implBlocks = @{}
foreach ($f in $FileOrder) { $blocks[$f] = [System.Collections.Generic.List[object]]::new() }
$implHeader = $lines[$implCas.Header]

# 6.1 impl Cas 方法块（含安全调用点重写与可见性调整）
# 注意：用 ordered hashtable 表达（单元素元组数组会被 PowerShell 扁平化，t25 调试踩过）。
$Rewrites = @{
	blob  = [ordered]@{
		'Sha256Hex::try_from(sha256_hex)?'            = 'safety::parse_sha256(sha256_hex)?'
		'Sha256Hex::try_from(sha256)?'                = 'safety::parse_sha256(sha256)?'
		'validate_component(transfer_id)?'            = 'safety::validate_file_name(transfer_id)?'
		'validate_component(filename)?'               = 'safety::validate_file_name(filename)?'
		'self.ensure_within_cache(&target_path)?'     = 'safety::ensure_within_cache(&self.cache_dir, &target_path)?'
		'safe_join(&self.tmp_dir, transfer_id)'       = 'safety::tmp_path(&self.tmp_dir, transfer_id)'
	}
	sweep = [ordered]@{
		'if Sha256Hex::try_from(name).is_err() {'      = 'if !safety::is_blob_file_name(name) {'
	}
}
$rewriteHits = @{}
foreach ($f in $Rewrites.Keys) { foreach ($pat in $Rewrites[$f].Keys) { $rewriteHits[$pat] = 0 } }

foreach ($f in $FileOrder) {
	$ms = @($casMethods | Where-Object { $_.File -eq $f } | Sort-Object Start)
	if ($ms.Count -eq 0) { continue }
	$parts = [System.Collections.Generic.List[string]]::new()
	foreach ($m in $ms) {
		$chunk = Get-Block $m.Start $m.End $lines
		if ($Rewrites.ContainsKey($f)) {
			foreach ($pat in $Rewrites[$f].Keys) {
				$rep = $Rewrites[$f][$pat]
				$n = ([regex]::Matches($chunk, [regex]::Escape($pat))).Count
				if ($n -gt 0) { $rewriteHits[$pat] += $n; $chunk = $chunk.Replace($pat, $rep) }
			}
		}
		if ($f -eq 'blob' -and $m.Name -in @('files_dir', 'downloads_dir')) { $chunk = $chunk -replace "(?m)^`tfn ", "`tpub(super) fn " }
		$parts.Add($chunk)
	}
	$implBlocks[$f] = ($implHeader + "`n" + ($parts -join "`n`n") + "`n}")
}

# 6.2 顶层构造
foreach ($c in $constructs | Sort-Object Start) {
	if ($c.Name -eq 'impl Cas' -or $c.Name -eq 'tests') { continue }
	$chunk = Get-Block $c.Start $c.End $lines
	if ($c.File -eq 'sweep' -and $c.Name -in @('FileId', 'file_id')) {
		$chunk = $chunk -replace '(?m)^type ', 'pub(super) type ' -replace '(?m)^fn ', 'pub(super) fn '
	}
	$blocks[$c.File].Add($chunk)
}

# 6.2b impl 块放在本文件顶层项之后（类型/常量在前，impl 在后）
foreach ($f in $FileOrder) { if ($implBlocks.ContainsKey($f)) { $blocks[$f].Add($implBlocks[$f]) } }

# 6.3 测试块
$TestExtras = @{
	blob   = @('use crate::content::*;')
	fsync  = @('use crate::content::*;')
	sweep  = @('use crate::content::*;', 'use crate::util::time::{now_ms, unix_now};')
	safety = @('use crate::content::*;')
}
foreach ($f in @('blob', 'fsync', 'sweep', 'safety')) {
	$ts = @($testItems | Where-Object { $_.File -eq $f } | Sort-Object Start)
	if ($ts.Count -eq 0) { continue }
	$parts = [System.Collections.Generic.List[string]]::new()
	foreach ($t in $ts) { $parts.Add((Get-Block $t.Start $t.End $lines)) }
	$hdr = "#[cfg(test)]`nmod tests {`n`tuse super::*;`n"
	foreach ($x in $TestExtras[$f]) { $hdr += "`n`t$x`n" }
	$blocks[$f].Add($hdr + "`n" + ($parts -join "`n`n") + "`n}")
}

# 6.4 safety.rs：唯一安全入口（新胶水，逐行等价于原调用）
$safetyBody = @'
//! content 内**唯一**路径安全入口（§4.11.2 #6）。
//!
//! 三类校验不再分散在 blob/sweep 里：
//! 1. hash 校验 —— 一律走 [`parse_sha256`]（构造 `Sha256Hex` 即校验）；
//! 2. 越界检查 —— 一律走 [`ensure_within_cache`]（父目录 canonicalize + 前缀判定）；
//! 3. `file_name` 白名单 —— 一律走 [`validate_file_name`] / [`tmp_path`]。
//!
//! 本文件只做委托，不含策略：策略仍在 `util::path`（L0 唯一实现）与 `model::Sha256Hex`。

use std::path::{Path, PathBuf};

use crate::model::Sha256Hex;
use crate::util::path::{ensure_within_root, safe_join, validate_component};

/// 解析并校验小写 64 hex（`Sha256Hex` 构造即校验）：content 内唯一 hash 校验入口。
pub(super) fn parse_sha256(raw: &str) -> anyhow::Result<Sha256Hex> {
	Ok(Sha256Hex::try_from(raw)?)
}

/// 文件名/传输 ID 白名单（单一安全分量）：content 内唯一 `file_name` 白名单入口。
pub(super) fn validate_file_name(name: &str) -> anyhow::Result<()> {
	validate_component(name)
}

/// `<tmp_dir>/<transfer_id>`：白名单 + 安全 join，content 内唯一临时路径入口。
pub(super) fn tmp_path(tmp_dir: &Path, transfer_id: &str) -> anyhow::Result<PathBuf> {
	safe_join(tmp_dir, transfer_id)
}

/// `target` 的父目录 canonicalize 后必须位于缓存根内：content 内唯一越界检查入口。
pub(super) fn ensure_within_cache(cache_dir: &Path, target: &Path) -> anyhow::Result<()> {
	ensure_within_root(cache_dir, target)
}

/// sweep 判定：文件名是否为 CAS 自己生成的 64 hex。
pub(super) fn is_blob_file_name(name: &str) -> bool {
	Sha256Hex::try_from(name).is_ok()
}
'@

# 6.5 mod.rs 头 + 声明 + re-export；cas.rs 兼容壳清单
$modHeader = @(
	'// cb_core/src/content/mod.rs',
	'//',
	'// t25（G2）：CAS 能力层从 `cas.rs` 搬入本目录（§4.3.1）。**能力，不是执行体**：',
	'// 不建专属线程；并发仍靠调用方的 `Semaphore` + 按 sha 键序列化（`commit_tmp_file*`）。',
	'// 子模块：blob（路径/原子写）、fsync（策略/后台队列）、sweep（清扫/空间）、safety（唯一安全入口）。'
) -join "`n"
$modImports = @(
	'use std::fs;',
	'use std::path::{Path, PathBuf};',
	'use std::sync::atomic::{AtomicBool, Ordering};',
	'use std::sync::{Arc, Mutex};',
	'use tokio::sync::{mpsc, watch};',
	'',
	'use fsync::DurabilityQueue;'
) -join "`n"
$modDecls = @('mod blob;', 'mod fsync;', 'mod safety;', 'mod sweep;') -join "`n"

$reexports = [System.Collections.Generic.List[string]]::new()
foreach ($c in $constructs | Sort-Object Start) {
	if ($c.Name -eq 'impl Cas' -or $c.Name -eq 'tests') { continue }
	if ($c.Name.StartsWith('impl ')) { continue }
	if ($c.File -eq 'mod') { continue }
	if ($c.HeaderText -notmatch '^pub\s') { continue }
	$reexports.Add("pub use $($c.File)::$($c.Name);")
}
$reexports = @($reexports | Sort-Object)
$casShellNames = @('Cas') + @($reexports | ForEach-Object { $_ -replace '^pub use [a-z]+::', '' -replace ';$', '' })

# 6.6 组装
$outputs = @{}
foreach ($f in $FileOrder) {
	$all = [System.Collections.Generic.List[string]]::new()
	if ($f -eq 'mod') {
		$all.Add($modHeader)
		$all.Add($modImports)
		$all.Add($modDecls)
		if ($reexports.Count -gt 0) { $all.Add(($reexports -join "`n`n")) }
		foreach ($b in $blocks['mod']) { $all.Add($b) }
	}
	elseif ($f -eq 'safety') {
		$all.Add($safetyBody.TrimEnd())
		foreach ($b in $blocks['safety']) { $all.Add($b) }
	}
	else {
		$banner = @(
			"// $($FileTitle[$f])",
			'//',
			'// t25（G2）：内容从 `cas.rs` **原样搬来**（纯移动，零行为变更）。',
			"// 归属：$($FilePurpose[$f])"
		) -join "`n"
		$all.Add($banner)
		$all.Add('use super::*;')
		if ($f -eq 'blob') {
			$all.Add('use std::io::Write;')
			$all.Add('use anyhow::Context as _;')
			$all.Add('use super::sweep::{file_id, FileId};')
			$all.Add('use crate::util::hash::sha256_hex;')
			$all.Add('use crate::util::id::new_uuid_v4;')
		}
		if ($f -eq 'sweep') { $all.Add('use std::collections::HashSet;'); $all.Add('use crate::util::time::unix_ms_at;') }
		foreach ($b in $blocks[$f]) { $all.Add($b) }
	}
	$outputs[$f] = ($all -join "`n`n")
}
# fsync：DurabilityQueue 字段对父模块（构造点）可见
$tab = [char]9
$fieldRepl = $tab + 'pub(super) $1: '
$outputs['fsync'] = $outputs['fsync'] -replace '(?m)^\t(tx|rx|started|stop_tx): ', $fieldRepl

# cas.rs 兼容壳：显式清单（避免 pub(crate) 项被 pub use 的可见性错误）
$shellLines = [System.Collections.Generic.List[string]]::new()
$shellLines.Add('// cb_core/src/cas.rs')
$shellLines.Add('//')
$shellLines.Add('// t25（G2）：CAS 实现已按 §4.3.1 搬进 `content/`；本文件是**兼容壳**，')
$shellLines.Add('// `crate::cas::*` 路径继续可用（lib.rs 无需改动，见其过渡说明）。')
$shellUse = ($casShellNames | ForEach-Object { "pub use crate::content::$_;" }) -join "`n`n"
$casShell = (($shellLines -join "`n") + "`n`n" + $shellUse)

# ---------------------------------------------------------------------------
# 7. 自检 + 报告
# ---------------------------------------------------------------------------
function Get-FinalDepth([string]$t) {
	$chars = $t.ToCharArray(); $n = $chars.Count; $d = 0; $st = 'code'; $bn = 0; $rh = 0
	for ($i = 0; $i -lt $n; $i++) {
		$c = $chars[$i]
		switch ($st) {
			'line' { if ($c -eq "`n") { $st = 'code' } }
			'block' {
				if ($c -eq '/' -and ($i + 1) -lt $n -and $chars[$i + 1] -eq '*') { $bn++; $i++; continue }
				if ($c -eq '*' -and ($i + 1) -lt $n -and $chars[$i + 1] -eq '/') { $bn--; $i++; if ($bn -le 0) { $st = 'code'; $bn = 0 }; continue }
			}
			'str' { if ($c -eq '\') { $i++; continue }; if ($c -eq '"') { $st = 'code' } }
			'char' { if ($c -eq '\') { $i++; continue }; if ($c -eq "'") { $st = 'code' } }
			'raw' {
				if ($c -eq '"') {
					$ok = $true
					for ($k = 1; $k -le $rh; $k++) { if (($i + $k) -ge $n -or $chars[$i + $k] -ne '#') { $ok = $false; break } }
					if ($ok) { $st = 'code'; $i += $rh; continue }
				}
			}
			default {
				if ($c -eq '/' -and ($i + 1) -lt $n -and $chars[$i + 1] -eq '/') { $st = 'line'; $i++; continue }
				if ($c -eq '/' -and ($i + 1) -lt $n -and $chars[$i + 1] -eq '*') { $st = 'block'; $bn = 1; $i++; continue }
				if ($c -eq '"') { $st = 'str'; continue }
				if ($c -eq "'") {
					if (($i + 1) -lt $n -and ([char]::IsLetterOrDigit($chars[$i + 1]) -or $chars[$i + 1] -eq '_')) {
						$j = $i + 1
						while ($j -lt $n -and ([char]::IsLetterOrDigit($chars[$j]) -or $chars[$j] -eq '_')) { $j++ }
						if ($j -lt $n -and $chars[$j] -eq "'") { $st = 'char' }
						$i = $j - 1
						continue
					}
					$st = 'char'; continue
				}
				if ($c -eq '{') { $d++ }
				if ($c -eq '}') { $d-- }
			}
		}
	}
	return $d
}
foreach ($f in $FileOrder) {
	$d = Get-FinalDepth $outputs[$f]
	if ($d -ne 0) { throw "$($FileTitle[$f]) 花括号不平衡（最终 depth=$d，切割点错位）" }
}
# 重写命中数必须与源文件实际出现次数一致（用 hashtable 表达期望，避免数组扁平化）
$expectHits = [ordered]@{
	'Sha256Hex::try_from(sha256_hex)?'        = 1
	'Sha256Hex::try_from(sha256)?'            = 1
	'validate_component(transfer_id)?'        = 1
	'validate_component(filename)?'           = 1
	'self.ensure_within_cache(&target_path)?' = 2
	'safe_join(&self.tmp_dir, transfer_id)'   = 1
	'if Sha256Hex::try_from(name).is_err() {' = 1
}
foreach ($key in $expectHits.Keys) {
	if ($rewriteHits[$key] -ne $expectHits[$key]) { throw "重写命中数不符：$key 期望 $($expectHits[$key]) 实际 $($rewriteHits[$key])" }
}
# content 内除 safety.rs 外不得再出现安全原语
$allText = ($FileOrder | ForEach-Object { $outputs[$_] }) -join "`n"
foreach ($f in @('mod', 'blob', 'fsync', 'sweep')) {
	foreach ($prim in @('Sha256Hex::try_from', 'ensure_within_root', 'validate_component', 'safe_join')) {
		if (($outputs[$f] -split "`n" | Where-Object { $_.TrimStart() -notmatch '^//' -and $_ -match [regex]::Escape($prim) })) { throw "$f.rs 仍直接使用安全原语 $prim（应改走 safety::*）" }
	}
}
# 零丢失自检：fn/const 名称在输出中至少出现一次；struct/impl/trait/type 用整名文本比对
$afterNames = @{}
foreach ($f in $FileOrder) {
	foreach ($line in ($outputs[$f] -split "`n")) {
		if ($line -match "^(?:`t)?(?:pub(?:\([a-z]+\))? )?(?:async )?(?:fn|const) ([A-Za-z_][A-Za-z0-9_]*)") {
			$n = $Matches[1]
			if (-not $afterNames.ContainsKey($n)) { $afterNames[$n] = 0 }
			$afterNames[$n]++
		}
	}
}
$expectedFn = [System.Collections.Generic.List[string]]::new()
$expectedText = [System.Collections.Generic.List[string]]::new()
foreach ($m in $casMethods) { if ($m.File -ne 'drop') { $expectedFn.Add($m.Name) } }
foreach ($c in $constructs) {
	if ($c.Name -eq 'impl Cas' -or $c.Name -eq 'tests') { continue }
	if ($c.HeaderText -match '^(?:pub(?:\([a-z]+\))?\s+)?(?:fn|const|static)\s') { $expectedFn.Add($c.Name) }
	else { $expectedText.Add($c.Name) }
}
foreach ($t in $testItems) {
	if ($t.Kind -eq 'fn' -or $t.Kind -eq 'const') { $expectedFn.Add($t.Name) } else { $expectedText.Add($t.Name) }
}
$missing = @($expectedFn | Where-Object { -not $afterNames.ContainsKey($_) })
$missingText = @($expectedText | Where-Object { -not $allText.Contains($_) })
if ($missing.Count -gt 0 -or $missingText.Count -gt 0) { throw "生成结果缺少以下单元（零丢失自检失败）：$(($missing + $missingText) -join ', ')" }

$report = [System.Collections.Generic.List[string]]::new()
$report.Add("== 拆分计划（源码 $lineCount 行 / impl Cas 方法 $($casMethods.Count) / mod tests 条目 $($testItems.Count)）==")
foreach ($f in $FileOrder) { $report.Add(("  {0,-8} {1,5} 行  {2}" -f $f, (($outputs[$f] -split "`n").Count), $FileTitle[$f])) }
$report.Add('')
$report.Add('== 测试去向 ==')
foreach ($f in @('blob', 'fsync', 'sweep', 'safety')) {
	$names = @($testItems | Where-Object { $_.File -eq $f } | Sort-Object Start | ForEach-Object { $_.Name })
	$report.Add(("  {0,-8} {1,2} 项: {2}" -f $f, $names.Count, ($names -join ', ')))
}
$report.Add('')
$report.Add('== 安全调用点重写（逐条命中数）==')
foreach ($k in $rewriteHits.Keys) { $report.Add(("  {0,2}x  {1}" -f $rewriteHits[$k], $k)) }
$report.Add('')
$report.Add('== 归属 ==')
foreach ($c in $constructs | Sort-Object Start) {
	if ($c.Name -eq 'tests') { continue }
	if ($c.Name -eq 'impl Cas') { $report.Add(("  {0,-40} -> 分派（{1} 个方法）" -f 'impl Cas', $casMethods.Count)); continue }
	$report.Add(("  {0,-40} -> {1}" -f $c.Name, $c.File))
}
$report | ForEach-Object { $_ }
if ($Outline) { '（-Outline：未写任何文件）'; return }

# ---------------------------------------------------------------------------
# 8. 写文件
# ---------------------------------------------------------------------------
$utf8 = [System.Text.UTF8Encoding]::new($false)
New-Item -ItemType Directory -Path $outDir -Force | Out-Null
foreach ($f in $FileOrder) { [System.IO.File]::WriteAllText((Join-Path $outDir "$f.rs"), $outputs[$f] + "`n", $utf8) }
if (-not $reviewMode) { [System.IO.File]::WriteAllText($srcPath, $casShell + "`n", $utf8) }

$L = [System.Collections.Generic.List[string]]::new()
$L.Add('// t25 cas.rs -> content/ 拆分证据（由 tools/refactor/split-content.ps1 产出）')
$L.Add('')
$L.Add("源 cb_core/src/cas.rs $lineCount 行 -> content/{mod,blob,fsync,sweep,safety}.rs")
foreach ($f in $FileOrder) { $L.Add(("  {0,-10} {1,4} 行" -f "$f.rs", (($outputs[$f] -split "`n").Count))) }
$L.Add('')
$L.Add('安全调用点重写（同一函数、同一参数，只换入口；命中数）：')
foreach ($k in $rewriteHits.Keys) { $L.Add(("  {0,2}x  {1}" -f $rewriteHits[$k], $k)) }
$L.Add('')
$L.Add('可见性调整（仅加关键字）：files_dir/downloads_dir、FileId/file_id -> pub(super)；DurabilityQueue 字段 -> pub(super)。')
$L.Add('content 内除 safety.rs 外不再出现 Sha256Hex::try_from / ensure_within_root / validate_component / safe_join（脚本断言）。')
$L.Add("cas.rs -> 兼容壳：$(($casShellNames | Measure-Object).Count) 个 pub use（crate::cas::* 路径不变）。")
$L.Add("测试：#\[test\] $((@($testItems | Where-Object IsTest)).Count) 个、辅助 $((@($testItems | Where-Object { -not $_.IsTest })).Count) 个，全部就近分配。")
[System.IO.File]::WriteAllText((Join-Path $repoRoot 'tools/refactor/content-split-functions-diff.txt'), (($L -join "`n") + "`n"), $utf8)

"已写入 content/{mod,blob,fsync,sweep,safety}.rs；cas.rs 改为兼容壳（$($casShellNames.Count) 个 re-export）"
'证据：tools/refactor/content-split-functions-diff.txt'
