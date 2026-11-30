#!/usr/bin/env pwsh
<#
.SYNOPSIS
    把 cb_core/src/api.rs 机械拆成 api/{mod,commands,queries,ingest}.rs（纯移动，零行为变更）。

.DESCRIPTION
    只搬 `impl Core { ... }` 里的**方法块**（含其文档注释/属性前缀）：
      - mod.rs     保留全部顶层项（类型、常量、自由函数、Inner、tests）与 facade 方法；
      - commands.rs / queries.rs / ingest.rs 只含 `use super::*;` + 一个 `impl Core { ... }`。
    这样不会产生任何跨文件路径/可见性变化：方法仍然挂在 `Core` 上，类型仍定义在 api 模块。
    方法的私有可见性也不变（私有方法一律留在 mod.rs，子模块天然可见父模块私有项）。

    方法归属写在 `$FileOf`；未列出的方法留在 mod.rs。

    -Outline : 只打印解析结果（方法行号/可见性/名称/归属），不写文件。
    默认    : 写文件并删除 cb_core/src/api.rs。

.NOTES
    只为 t14（M1 并行前置）服务；可用 git 复查生成结果。
#>
param(
	[switch]$Outline,
	[switch]$DepthDump
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$apiRs = Join-Path $repoRoot 'cb_core/src/api.rs'
if (-not (Test-Path -LiteralPath $apiRs)) {
	throw "找不到源文件: $apiRs"
}

# ---------------------------------------------------------------------------
# 1. 词法扫描：只需要「每行行首的花括号深度」（字符串/注释里的花括号不计）。
# ---------------------------------------------------------------------------
$text = [System.IO.File]::ReadAllText($apiRs)
$rawLines = $text -split "`n"
$lines = [System.Collections.Generic.List[string]]::new()
foreach ($l in $rawLines) { $lines.Add($l) }
if ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq '') { $lines.RemoveAt($lines.Count - 1) }

$depthAtStart = New-Object 'int[]' $lines.Count
$depth = 0
$state = 'code' # code | line_comment | block_comment | string | raw | char
$blockNest = 0
$rawHashes = 0

for ($li = 0; $li -lt $lines.Count; $li++) {
	$depthAtStart[$li] = $depth
	$line = $lines[$li]
	$i = 0
	while ($i -lt $line.Length) {
		$c = $line[$i]
		switch ($state) {
			'line_comment' {
				$i = $line.Length
			}
			'block_comment' {
				if ($c -eq '/' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '*') { $blockNest++; $i += 2; continue }
				if ($c -eq '*' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '/') {
					$blockNest--
					$i += 2
					if ($blockNest -le 0) { $state = 'code'; $blockNest = 0 }
					continue
				}
				$i++
			}
			'string' {
				if ($c -eq '\') { $i += 2; continue }
				if ($c -eq '"') { $state = 'code'; $i++; continue }
				$i++
			}
			'char' {
				if ($c -eq '\') { $i += 2; continue }
				if ($c -eq "'") { $state = 'code'; $i++; continue }
				$i++
			}
			'raw' {
				if ($c -eq '"') {
					$ok = $true
					for ($k = 1; $k -le $rawHashes; $k++) {
						if (($i + $k) -ge $line.Length -or $line[$i + $k] -ne '#') { $ok = $false; break }
					}
					if ($ok) { $state = 'code'; $i += 1 + $rawHashes; continue }
				}
				$i++
			}
			default {
				# code
				if ($c -eq '/' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '/') { $state = 'line_comment'; $i = $line.Length; break }
				if ($c -eq '/' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '*') { $state = 'block_comment'; $blockNest = 1; $i += 2; continue }
				if ($c -eq '"') { $state = 'string'; $i++; continue }
				if ($c -eq 'r') {
					$j = $i + 1
					$hashes = 0
					while ($j -lt $line.Length -and $line[$j] -eq '#') { $hashes++; $j++ }
					if ($j -lt $line.Length -and $line[$j] -eq '"') {
						$state = 'raw'
						$rawHashes = $hashes
						$i = $j + 1
						continue
					}
				}
				if ($c -eq "'") {
					# 区分生命周期（'a）与字符字面量（'x'）；本文件字符字面量不含花括号。
					if (($i + 1) -lt $line.Length -and ([char]::IsLetterOrDigit($line[$i + 1]) -or $line[$i + 1] -eq '_')) {
						$j = $i + 1
						while ($j -lt $line.Length -and ([char]::IsLetterOrDigit($line[$j]) -or $line[$j] -eq '_')) { $j++ }
						if ($j -lt $line.Length -and $line[$j] -eq "'") { $state = 'char' } # 'x' 单字符
						$i = $j
						continue
					}
					$state = 'char'
					$i++
					continue
				}
				if ($c -eq '{') { $depth++; $i++; continue }
				if ($c -eq '}') { $depth--; $i++; continue }
				$i++
			}
		}
	}
	if ($state -eq 'line_comment') { $state = 'code' }
}

if ($DepthDump) {
	$neg = -1
	for ($i = 0; $i -lt $depthAtStart.Count; $i++) { if ($depthAtStart[$i] -lt 0) { $neg = $i; break } }
	Write-Output "first_negative_line=$($neg + 1)"
	foreach ($i in 600..640) { Write-Output ("{0,5} d={1,3} | {2}" -f ($i + 1), $depthAtStart[$i], $lines[$i]) }
	foreach ($i in 2034..2044) { Write-Output ("{0,5} d={1,3} | {2}" -f ($i + 1), $depthAtStart[$i], $lines[$i]) }
	foreach ($i in 3396..($lines.Count - 1)) { Write-Output ("{0,5} d={1,3} | {2}" -f ($i + 1), $depthAtStart[$i], $lines[$i]) }
	return
}

# ---------------------------------------------------------------------------
# 2. 定位 `impl Core {` 的顶层块与方法边界。
# ---------------------------------------------------------------------------
$implLine = -1
for ($li = 0; $li -lt $lines.Count; $li++) {
	if ($depthAtStart[$li] -eq 0 -and $lines[$li] -match '^impl Core \{$') { $implLine = $li; break }
}
if ($implLine -lt 0) { throw '找不到顶层 `impl Core {`' }

$implEnd = -1
for ($li = $implLine + 1; $li -lt $lines.Count; $li++) {
	# impl 块的收尾 `}` 行首深度仍是 1；下一行回到深度 0 说明块已结束。
	if ($depthAtStart[$li] -eq 0) { $implEnd = $li - 1; break }
}
if ($implEnd -lt 0 -or $lines[$implEnd].TrimEnd() -ne '}') { throw "找不到 impl Core 的收尾 `}`（推定为第 $($implEnd + 1) 行）" }

$methodStartRegex = '^(\t)(#\[.*)?$|^\t(pub |pub\(crate\) |pub\(super\) )?(const |async )?fn '
$methods = [System.Collections.Generic.List[object]]::new()
$li = $implLine + 1
while ($li -lt $implEnd) {
	# 方法开始：行首深度 == 1（impl 内），且以 fn / 属性 / 文档注释开头。
	if ($depthAtStart[$li] -eq 1 -and $lines[$li] -match '^\t(pub |pub\(crate\) |pub\(super\) )?(async )?fn ') {
		$start = $li
		# 向上收集紧邻的文档注释/属性（深度仍为 1，且不是上一条方法的收尾 `\t}`）。
		$probe = $li - 1
		while ($probe -gt $implLine) {
			$prev = $lines[$probe]
			$trim = $prev.TrimStart()
			if ($depthAtStart[$probe] -ne 1) { break }
			if ($trim -eq '' -or $trim -eq '}') { break }
			if ($trim.StartsWith('///') -or $trim.StartsWith('//!') -or $trim.StartsWith('//') -or
				$trim.StartsWith('#[') -or $trim.StartsWith('/**') -or $trim.StartsWith('*') -or $trim.StartsWith('*/')) {
				$start = $probe
				$probe--
				continue
			}
			break
		}
		# 方法结束：函数体闭合，深度回到 1（即行首 `\t}` 且该行结束后深度为 1）。
		$end = -1
		$probe = $li
		while ($probe -lt $implEnd) {
			$probe++
			if ($probe -ge $implEnd) { break }
			if ($depthAtStart[$probe] -eq 2 -and $lines[$probe].TrimEnd() -eq "`t}") { $end = $probe; break }
		}
		if ($end -lt 0) { throw "解析方法结束失败: 第 $($li + 1) 行 $($lines[$li].Trim())" }
		$sig = $lines[$li].Trim()
		$vis = 'private'
		if ($sig.StartsWith('pub fn ') -or $sig.StartsWith('pub async fn ')) { $vis = 'pub' }
		elseif ($sig.StartsWith('pub(crate)')) { $vis = 'pub(crate)' }
		elseif ($sig.StartsWith('pub(super)')) { $vis = 'pub(super)' }
		$name = ($sig -replace '^(pub(\([a-z]+\))? )?(async )?(const )?fn ', '') -replace '[(<].*$', ''
		$methods.Add([pscustomobject]@{
				Name  = $name
				Start = $start # 0-based（含文档/属性）
				End   = $end   # 0-based（含收尾 `}`）
				Line  = $li    # 0-based fn 行
				Vis   = $vis
			})
		$li = $end + 1
		continue
	}
	$li++
}

# ---------------------------------------------------------------------------
# 3. 方法归属表（按 owner 分工）。未列出 → 留在 mod.rs。
# ---------------------------------------------------------------------------
$FileOf = @(
	# --- ingest.rs：本地摄入规划/应用、lazy fetch 命中、GC 触发 ---
	@{ File = 'ingest'; Methods = @(
			'ingest_local_copy',
			'plan_local_ingest',
			'plan_local_ingest_result',
			'ingest_local_copy_with_force',
			'apply_ingest',
			'ensure_content_cached',
			'run_gc'
		) }
	# --- commands.rs：生命周期/状态变更类命令（有副作用、由壳主动触发） ---
	@{ File = 'commands'; Methods = @(
			'shutdown',
			'clear_cache',
			'export_backup',
			'export_backup_into',
			'copy_backup_content',
			'set_peer_policy',
			'clear_peer_fingerprint',
			'clear_local_cert',
			'cancel_transfer',
			'delete_item_local',
			'delete_item_global'
		) }
	# --- queries.rs：只读查询/统计快照 ---
	@{ File = 'queries'; Methods = @(
			'list_peers',
			'get_status',
			'list_history',
			'get_item_meta',
			'stats_window',
			'normalize_bucket_sec',
			'query_cache_stats',
			'query_net_stats',
			'query_activity_stats'
		) }
)

$target = @{}
foreach ($group in $FileOf) {
	foreach ($m in $group.Methods) {
		if ($target.ContainsKey($m)) { throw "方法重复归属: $m" }
		$target[$m] = $group.File
	}
}

$known = @{}
foreach ($m in $methods) { $known[$m.Name] = $true }
foreach ($m in $target.Keys) {
	if (-not $known.ContainsKey($m)) { throw "归属表里的方法在 impl Core 中不存在: $m（可能被改名/删除，先修脚本）" }
}

if ($Outline) {
	Write-Output "impl Core: 行 $($implLine + 1) .. $($implEnd + 1)；方法数 $($methods.Count)"
	foreach ($m in $methods) {
		$to = if ($target.ContainsKey($m.Name)) { $target[$m.Name] } else { 'mod' }
		Write-Output ("{0,5}-{1,-5} {2,-10} {3,-36} -> {4}" -f ($m.Start + 1), ($m.End + 1), $m.Vis, $m.Name, $to)
	}
	return
}

# ---------------------------------------------------------------------------
# 4. 生成三个新文件；从 api.rs 里删掉被搬走的方法块，改名为 api/mod.rs。
# ---------------------------------------------------------------------------
$drop = [System.Collections.Generic.HashSet[int]]::new()
$chunks = @{}
foreach ($file in @('commands', 'queries', 'ingest')) { $chunks[$file] = [System.Collections.Generic.List[string]]::new() }
foreach ($m in $methods) {
	if (-not $target.ContainsKey($m.Name)) { continue }
	$file = $target[$m.Name]
	for ($k = $m.Start; $k -le $m.End; $k++) { [void]$drop.Add($k) }
	$chunks[$file].Add(($lines[$m.Start..$m.End] -join "`n"))
}

$srcDir = Join-Path $repoRoot 'cb_core/src'
$apiDir = Join-Path $srcDir 'api'
$utf8 = [System.Text.UTF8Encoding]::new($false)

$banner = @{
	commands = @(
		'// cb_core/src/api/commands.rs',
		'//',
		'// t14 机械拆分：本文件的 `impl Core` 方法块从 `api.rs` **原样搬来**（纯移动，零行为变更）。',
		'// 归属：生命周期/状态变更类命令（有副作用、由壳主动触发）。只读查询在 `queries.rs`，',
		'// 本地摄入/lazy-fetch/GC 在 `ingest.rs`，facade 与共享类型在 `mod.rs`。'
	)
	queries  = @(
		'// cb_core/src/api/queries.rs',
		'//',
		'// t14 机械拆分：本文件的 `impl Core` 方法块从 `api.rs` **原样搬来**（纯移动，零行为变更）。',
		'// 归属：只读查询/统计快照。命令在 `commands.rs`，摄入在 `ingest.rs`，facade 在 `mod.rs`。'
	)
	ingest   = @(
		'// cb_core/src/api/ingest.rs',
		'//',
		'// t14 机械拆分：本文件的 `impl Core` 方法块从 `api.rs` **原样搬来**（纯移动，零行为变更）。',
		'// 归属：本地摄入规划/应用、lazy fetch 命中、GC 触发。命令在 `commands.rs`，查询在 `queries.rs`。',
		'//',
		'// 这三个符号拆分前只被摄入方法使用（`api.rs` 顶部的 use 头里已为它们留好位置），',
		'// 拆开后由本文件直接引入，避免 `mod.rs` 出现 unused import。'
	)
}

# 拆分后各文件额外需要的 `use`（`use super::*;` 已经覆盖 mod.rs 里的类型/导入）。
$extraImports = @{
	commands = @()
	queries  = @()
	ingest   = @('use crate::clipboard::{make_ingest_plan, IngestPlan, LocalIngestDeps};')
}

if (-not (Test-Path -LiteralPath $apiDir)) { New-Item -ItemType Directory -Path $apiDir | Out-Null }

# 统一用 LF 写出（rustfmt.toml: newline_style = "Unix"；AppendLine 会用 CRLF）。
function Add-Line($sb, [string]$Text) { [void]$sb.Append($Text).Append("`n") }

foreach ($file in @('commands', 'queries', 'ingest')) {
	$sb = [System.Text.StringBuilder]::new()
	foreach ($l in $banner[$file]) { Add-Line $sb $l }
	Add-Line $sb ''
	Add-Line $sb 'use super::*;'
	foreach ($l in $extraImports[$file]) { Add-Line $sb $l }
	Add-Line $sb ''
	Add-Line $sb 'impl Core {'
	$first = $true
	foreach ($chunk in $chunks[$file]) {
		if (-not $first) { Add-Line $sb '' }
		Add-Line $sb $chunk
		$first = $false
	}
	Add-Line $sb '}'
	[System.IO.File]::WriteAllText((Join-Path $apiDir "$file.rs"), $sb.ToString(), $utf8)
}

# mod.rs：原文件去掉被搬走的方法块，替换文件头并插入模块声明。
$kept = [System.Collections.Generic.List[string]]::new()
for ($i = 0; $i -lt $lines.Count; $i++) {
	if ($drop.Contains($i)) { continue }
	$l = $lines[$i]
	# 方法块被整段搬走后会在交界处留下连续空行；rustfmt 只允许最多 1 个空行。
	# 原文件本来没有连续空行（下面有断言），所以这里去重是安全的。
	if ($l -eq '' -and $kept.Count -gt 0 -and $kept[$kept.Count - 1] -eq '') { continue }
	$kept.Add($l)
}
if ($kept[0] -notmatch '^// cb_core/src/api\.rs$') { throw "api.rs 首行不是预期注释: $($kept[0])" }
$kept[0] = '// cb_core/src/api/mod.rs'

$header = [System.Collections.Generic.List[string]]::new()
$header.Add('//')
$header.Add('// t14 收口：原 3421 行的 `api.rs` 已按 owner 拆成 4 个文件（纯移动，零行为变更）：')
$header.Add('//   - `commands.rs` 生命周期/状态变更类命令（有副作用、由壳主动触发）')
$header.Add('//   - `queries.rs`  只读查询/统计快照')
$header.Add('//   - `ingest.rs`   本地摄入规划/应用、lazy fetch 命中、GC 触发')
$header.Add('// 本文件只保留 facade（`Core`/`Inner`/`CoreConfig`/事件 sink 类型）、启动/维护')
$header.Add('// 基础设施与共享自由函数；方法块通过各文件里的 `impl Core` 追加，路径与可见性不变。')
$header.Add('//')
$header.Add('// N2/N3 追加 `error` / `events` / `sink` 时，只需在下面三行之后再各加一行 `pub mod`。')
$header.Add('pub mod commands;')
$header.Add('pub mod ingest;')
$header.Add('pub mod queries;')
for ($k = $header.Count - 1; $k -ge 0; $k--) { $kept.Insert(1, $header[$k]) }

$modText = ($kept -join "`n") + "`n"
# rustfmt 会删掉块尾 `}` 前的空行；这里先删，避免 fmt --check 失败。
$modText = $modText.Replace("`n`n}`n", "`n}`n")
# 拆分前这三个符号只被摄入方法使用；它们改由 ingest.rs 直接引入，避免 unused import。
$clipboardOld = 'use crate::clipboard::{make_ingest_plan, ClipboardSnapshot, IngestPlan, LocalIngestDeps};'
$clipboardNew = 'use crate::clipboard::ClipboardSnapshot;'
if (-not $modText.Contains($clipboardOld)) { throw '未找到预期的 clipboard use 行，先修脚本' }
$modText = $modText.Replace($clipboardOld, $clipboardNew)
[System.IO.File]::WriteAllText((Join-Path $apiDir 'mod.rs'), $modText, $utf8)

Remove-Item -LiteralPath $apiRs

Write-Output 'split_api.ps1 完成：'
Write-Output ("  api/mod.rs          {0} 行" -f (($modText -split "`n").Count))
foreach ($file in @('commands', 'queries', 'ingest')) {
	$p = Join-Path $apiDir "$file.rs"
	Write-Output ("  api/{0,-11}.rs {1} 行" -f $file, ((([System.IO.File]::ReadAllText($p)) -split "`n").Count))
}
