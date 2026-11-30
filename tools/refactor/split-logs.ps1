#!/usr/bin/env pwsh
<#
.SYNOPSIS
    把 cb_core/src/logs.rs 机械拆成 logs/{mod,sink,prune}.rs（纯移动，零行为变更）。

.DESCRIPTION
    契约：t26 / G3a（§4.3.1）。只做物理拆分，不建日志执行体（`planes/log/` 由 G3b 落地）。

    归属：
      - `logs/sink.rs`  `LogSink` / `LogSinkInner` / `LogRecord` / `cb-log-writer` 线程
                        （`writer_loop` / `write_batch` / `prune_now` / `log_prune_locked` /
                        `report_dropped`）、队列与丢弃计数、`PruneSchedule`；
      - `logs/prune.rs` 保留策略：`PruneStats`、保留常量、`impl LogStore { prune,
                        prune_with_limits }`；
      - `logs/mod.rs`   `LogStore`（`logs.db` 连接、schema、同步写入与查询）、`LogEntry`、
                        `LogStats` / `SourceStats`、共享常量（SQL/DDL/schema 版本）与
                        `insert_multilang_row`；并 re-export `LogSink` / `PruneStats` /
                        `LOG_SINK_CAPACITY` / `LOG_SINK_JOIN_TIMEOUT`，保持
                        `crate::logs::*` 路径与可见性不变。

    零行为变更（脚本逐条断言）：
      - 保留策略 7 天 / 20 万行 / 单次删除量 ≥ 1 万行才 VACUUM；
      - 队列容量 4096、单批 256、空闲轮询 500 ms、丢弃率汇报 5 s、join 上限 10 s、
        保留策略触发 5 min 或 1 万条 —— 全部逐字搬移，值不变；
      - 所有 `#[test]` 函数（12 个）连同断言逐字搬移，测试名集合不变；
      - 唯一可见性调整：`LOG_RETENTION_DAYS` / `MS_PER_DAY` 加 `pub(super)`（供 `sink`
        的 writer 测试用同一组策略值构造过期时间戳），`write_at` 测试辅助加 `pub(crate)`
        并收敛到 `mod.rs` 的 `#[cfg(test)] mod test_util`（`pub(super)`）。
      - 测试按被测主语分布到各文件的 `#[cfg(test)] mod tests`（`#[test]` 集合/顺序不变）。

    -Outline    : 只解析并打印归属/行数/清单，不写任何文件。
    -Apply      : 生成 logs/ 下 3 个文件，先自检（逐块字节一致 + 行多重集合守恒），
                  自检通过后才写文件并删除 cb_core/src/logs.rs。
    -VerifyOnly : 用 -BaselinePath 指向的拆分前快照复核磁盘上的 3 个文件（只读）。

.NOTES
    本脚本不跑任何构建/测试。拆分结果可用 git 复查；`-Apply` 前建议先把 logs.rs
    复制到仓库外作为基线（`-VerifyOnly` 需要它）。
#>
param(
	[switch]$Outline,
	[switch]$Apply,
	[switch]$VerifyOnly,
	[string]$BaselinePath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$srcPath = Join-Path $repoRoot 'cb_core/src/logs.rs'
$outDir = Join-Path $repoRoot 'cb_core/src/logs'
$utf8 = [System.Text.UTF8Encoding]::new($false)

$modeCount = 0
foreach ($sw in @($Outline, $Apply, $VerifyOnly)) { if ($sw) { $modeCount++ } }
if ($modeCount -ne 1) { throw '必须且只能指定 -Outline / -Apply / -VerifyOnly 之一' }
if ($VerifyOnly -and $BaselinePath -eq '') { throw '-VerifyOnly 需要 -BaselinePath <拆分前 logs.rs 快照>' }

# ---------------------------------------------------------------------------
# 0. 工具函数
# ---------------------------------------------------------------------------
function Read-RustLines([string]$Path) {
	$text = ([System.IO.File]::ReadAllText($Path)) -replace "`r`n", "`n"
	$list = [System.Collections.Generic.List[string]]::new()
	foreach ($l in ($text -split "`n")) { $list.Add($l) }
	if ($list.Count -gt 0 -and $list[$list.Count - 1] -eq '') { $list.RemoveAt($list.Count - 1) }
	return , ($list.ToArray())
}

# 行首花括号深度（字符串/注释/raw string 里的花括号不计；词法状态跨行保持）。
function Get-LexDepth {
	param([string[]]$LineArr)
	$count = $LineArr.Count
	$depthAtStart = New-Object 'int[]' $count
	$depth = 0
	$state = 'code' # code | line_comment | block_comment | string | raw | char
	$blockNest = 0
	$rawHashes = 0
	for ($li = 0; $li -lt $count; $li++) {
		$depthAtStart[$li] = $depth
		$line = $LineArr[$li]
		$i = 0
		while ($i -lt $line.Length) {
			$c = $line[$i]
			switch ($state) {
				'line_comment' { $i = $line.Length }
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
						# 区分生命周期（'a）与字符字面量（'x'）。
						if (($i + 1) -lt $line.Length -and ([char]::IsLetterOrDigit($line[$i + 1]) -or $line[$i + 1] -eq '_')) {
							$j = $i + 1
							while ($j -lt $line.Length -and ([char]::IsLetterOrDigit($line[$j]) -or $line[$j] -eq '_')) { $j++ }
							if ($j -lt $line.Length -and $line[$j] -eq "'") { $state = 'char' }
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
	return , $depthAtStart
}

function Get-Count([hashtable]$Dict, [string]$Key) {
	if ($Dict.ContainsKey($Key)) { return $Dict[$Key] }
	return 0
}

function Add-Count([hashtable]$Dict, [string]$Key) {
	if ($Dict.ContainsKey($Key)) { $Dict[$Key]++ } else { $Dict[$Key] = 1 }
}

function Get-Occurrences([string]$Haystack, [string]$Needle) {
	$idx = 0
	$count = 0
	while ($true) {
		$idx = $Haystack.IndexOf($Needle, $idx, [System.StringComparison]::Ordinal)
		if ($idx -lt 0) { return $count }
		$count++
		$idx += $Needle.Length
	}
}

# ---------------------------------------------------------------------------
# 1. 解析：顶层项边界 + `impl LogStore` 方法 + `mod tests` 内的函数
# ---------------------------------------------------------------------------
function Get-TopKey {
	param([int]$Start, [int]$EndEx)
	for ($i = $Start; $i -lt $EndEx; $i++) {
		$t = $script:__lines[$i].Trim()
		if ($t -eq '') { continue }
		if ($t.StartsWith('//')) { continue }
		if ($t.StartsWith('#[')) { continue }
		if ($t.StartsWith('use ')) { return 'use-header' }
		if ($t -match '^(?:pub(?:\([a-z]+\))? )?const ([A-Z0-9_]+):') { return "const:$($Matches[1])" }
		if ($t -match '^(?:pub(?:\([a-z]+\))? )?struct ([A-Za-z0-9_]+)') { return "struct:$($Matches[1])" }
		if ($t -match '^impl Default for ([A-Za-z0-9_]+)') { return "impl-default:$($Matches[1])" }
		if ($t -match '^impl ([A-Za-z0-9_]+) \{') { return "impl:$($Matches[1])" }
		if ($t -match '^(?:pub(?:\([a-z]+\))? )?fn ([A-Za-z0-9_]+)') { return "fn:$($Matches[1])" }
		if ($t -eq 'mod tests {') { return 'mod:tests' }
		throw "无法识别的顶层项起始（行 $($i + 1)）: $t"
	}
	throw "空顶层块（行 $($Start + 1)）"
}

function Get-FnChunks {
	param([int]$BodyStart, [int]$BodyEndEx, [string]$Label)
	# BodyStart/BodyEndEx 之间是 `{ ... }` 的**内部行**；收集 depth==1 的 fn（含文档/属性）。
	$list = [System.Collections.Generic.List[object]]::new()
	$i = $BodyStart
	while ($i -lt $BodyEndEx) {
		if ($script:__depth[$i] -eq 1 -and $script:__lines[$i] -match '^\t(?:pub(?:\([a-z]+\))? )?(?:async )?fn ') {
			$name = ($script:__lines[$i] -replace '^\t(?:pub(?:\([a-z]+\))? )?(?:async )?fn ', '') -replace '[(<].*$', ''
			$s = $i
			$p = $i - 1
			while ($p -ge $BodyStart) {
				$t = $script:__lines[$p].TrimStart()
				if ($script:__depth[$p] -ne 1) { break }
				if ($t -eq '' -or $t -eq '}') { break }
				if ($t.StartsWith('///') -or $t.StartsWith('//') -or $t.StartsWith('#[')) { $s = $p; $p--; continue }
				break
			}
			$e = -1
			for ($q = $i + 1; $q -lt $BodyEndEx; $q++) {
				if ($script:__depth[$q] -eq 2 -and $script:__lines[$q] -ceq "`t}") { $e = $q; break }
			}
			if ($e -lt 0) { throw "$Label 的函数 $name 找不到结束行（行 $($i + 1)）" }
			$isTest = $false
			for ($z = $s; $z -le $e; $z++) { if ($script:__lines[$z].Trim() -eq '#[test]') { $isTest = $true; break } }
			$list.Add([pscustomobject]@{ Name = $name; Start = $s; EndEx = $e + 1; IsTest = $isTest })
			$i = $e + 1
			continue
		}
		$i++
	}
	return , $list
}

$ItemOwner = @{
	'use-header'                  = 'mod'
	'const:LOG_RETENTION_DAYS'    = 'prune'
	'const:LOG_MAX_ROWS'          = 'prune'
	'const:LOG_VACUUM_MIN_DELETED' = 'prune'
	'const:MS_PER_DAY'            = 'prune'
	'const:LOG_SINK_CAPACITY'     = 'sink'
	'const:LOG_SINK_BATCH_MAX'    = 'sink'
	'const:LOG_SINK_IDLE_POLL'    = 'sink'
	'const:LOG_SINK_DROP_REPORT_INTERVAL' = 'sink'
	'const:LOG_PRUNE_INTERVAL'    = 'sink'
	'const:LOG_PRUNE_WRITTEN_THRESHOLD' = 'sink'
	'const:LOG_SINK_JOIN_TIMEOUT' = 'sink'
	'const:INSERT_LOG_ROW_SQL'    = 'mod'
	'const:LOG_SCHEMA_VERSION'    = 'mod'
	'const:DROP_LOG_TABLES_DDL'   = 'mod'
	'const:LOG_SCHEMA_DDL'        = 'mod'
	'struct:PruneSchedule'        = 'sink'
	'impl-default:PruneSchedule'  = 'sink'
	'impl:PruneSchedule'          = 'sink'
	'impl:PruneStats'             = 'prune'
	'struct:PruneStats'           = 'prune'
	'struct:MultilingualMessage'  = 'mod'
	'struct:LogEntry'             = 'mod'
	'impl:LogEntry'               = 'mod'
	'fn:normalize_lang_code'      = 'mod'
	'struct:LogStore'             = 'mod'
	'impl:LogStore'               = 'impl-split'
	'fn:insert_multilang_row'     = 'mod'
	'struct:LogRecord'            = 'sink'
	'impl:LogRecord'              = 'sink'
	'struct:LogSinkInner'         = 'sink'
	'struct:LogSink'              = 'sink'
	'impl:LogSink'                = 'sink'
	'fn:writer_loop'              = 'sink'
	'fn:prune_now'                = 'sink'
	'fn:log_prune_locked'         = 'sink'
	'fn:write_batch'              = 'sink'
	'fn:report_dropped'           = 'sink'
	'struct:LogStats'             = 'mod'
	'struct:SourceStats'          = 'mod'
	'mod:tests'                   = 'tests-split'
}

$MethodOwner = @{
	'open'              = 'mod'
	'init_pragmas'      = 'mod'
	'ensure_schema'     = 'mod'
	'write'             = 'mod'
	'write_multilang'   = 'mod'
	'log_info'          = 'mod'
	'log_warn'          = 'mod'
	'log_error'         = 'mod'
	'log_debug'         = 'mod'
	'query_after_id'    = 'mod'
	'query_range'       = 'mod'
	'stats'             = 'mod'
	'prune'             = 'prune'
	'prune_with_limits' = 'prune'
	'delete_before'     = 'mod'
	'delete_by_ids'     = 'mod'
	'query_before_id'   = 'mod'
	'get_source_stats'  = 'mod'
	'query_latest'      = 'mod'
	'clear_logs_db'     = 'mod'
}

$TestOwner = @{
	'write_at'                                         = 'test-util'
	'write_shuffled_paging_rows'                       = 'mod'
	'entry_ids'                                        = 'mod'
	'after_id_pages_do_not_skip_rows_with_out_of_order_timestamps' = 'mod'
	'latest_selects_the_highest_id_block_with_out_of_order_timestamps' = 'mod'
	'before_id_selects_a_contiguous_id_block_then_returns_it_ascending' = 'mod'
	'init_pragmas_are_applied'                         = 'mod'
	'schema_is_stamped_and_only_rebuilt_on_version_change' = 'mod'
	'prune_enforces_age_and_row_limits'                = 'prune'
	'prune_vacuums_only_above_threshold'               = 'prune'
	'open_prunes_expired_rows'                         = 'prune'
	'sink_never_blocks_when_writer_is_stalled'         = 'sink'
	'sink_writer_commits_batches_and_flushes'          = 'sink'
	'writer_prunes_after_written_threshold_without_blocking_callers' = 'sink'
	'writer_prunes_on_timer_while_idle'                = 'sink'
}

$Banner = @{
	mod   = @(
		'// cb_core/src/logs/mod.rs',
		'//',
		'// t26（G3a）机械拆分：原 1764 行 `logs.rs` 按 §4.3.1 拆成 3 个文件（纯移动，零行为变更）。',
		'//   - `sink.rs`  `cb-log-writer` 线程、有界队列、丢弃/写入计数（`LogSink`）',
		'//   - `prune.rs` 保留策略（7 天 / 20 万行）与 VACUUM 门槛（1 万行）',
		'// 本文件保留 `LogStore`（`logs.db` 连接、schema、同步写入与查询）、日志 DTO 与共享常量。',
		'// `LogSink` / `PruneStats` / `LOG_SINK_CAPACITY` / `LOG_SINK_JOIN_TIMEOUT` 由下面的',
		'// re-export 保持 `crate::logs::*` 路径与可见性不变。`planes/log/` 日志执行体由 G3b 落地：',
		'// 本任务只拆文件，不搬 writer/连接的所有权。'
	)
	sink  = @(
		'// cb_core/src/logs/sink.rs',
		'//',
		'// t26（G3a）机械拆分：`LogSink` 与 `cb-log-writer` 线程从 `logs.rs` 原样搬来',
		'// （纯移动，零行为变更）。队列 4096 / 单批 256 / 空闲轮询 500 ms / 丢弃率汇报 5 s /',
		'// join 上限 10 s / 保留策略触发（5 min 或 1 万条）全部逐字保留。',
		'// 日志执行体（`planes/log/`，G3b）接管后 writer 线程所有权改由命令面持有，',
		'// 本文件的 `LogSink` 行为与调用方签名保持不变。'
	)
	prune = @(
		'// cb_core/src/logs/prune.rs',
		'//',
		'// t26（G3a）机械拆分：保留策略从 `logs.rs` 原样搬来（纯移动，零行为变更）。',
		'// 策略值逐字保留：7 天 / 20 万行 / 单次删除量 >= 1 万行才 VACUUM。',
		'// `PruneStats` 由 `logs::mod` re-export（`crate::logs::PruneStats` 路径不变）。',
		'// 只有 `LOG_RETENTION_DAYS` / `MS_PER_DAY` 加了 `pub(super)`：`sink` 的 writer 测试要用',
		'// 同一组策略值构造过期时间戳，避免在测试里复制魔法数字。'
	)
}

# ---------------------------------------------------------------------------
# 2. 生成三个目标文件（内存中）；每行都记录来源，供自检使用
# ---------------------------------------------------------------------------
function Build-Targets {
	param([string[]]$LineArr)

	$count = $LineArr.Count
	$depth = Get-LexDepth $LineArr
	$script:__lines = $LineArr
	$script:__depth = $depth

	# --- 2.1 顶层项切分（depth==0 的项头 + 向上吸收文档/属性；空行只作分隔） ---
	# 注意：`#[derive]` 前不一定有空行（`LogStats` / `SourceStats` 就是紧邻的），
	# 所以边界必须由“项头行”而不是空行决定。
	$codeStarts = [System.Collections.Generic.List[int]]::new()
	for ($i = 0; $i -lt $count; $i++) {
		if ($depth[$i] -ne 0) { continue }
		$t = $LineArr[$i].Trim()
		if ($t -eq '') { continue }
		if ($t.StartsWith('//')) { continue }
		if ($t.StartsWith('#[')) { continue }
		if ($t.StartsWith('use ')) { $codeStarts.Add($i); continue }
		if ($t -match '^(?:pub(?:\([a-z]+\))? )?(?:fn|struct|enum|impl|const|static|mod|trait|type)\b') { $codeStarts.Add($i) }
	}
	if ($codeStarts.Count -eq 0) { throw '找不到任何顶层项' }
	$itemStarts = [System.Collections.Generic.List[int]]::new()
	foreach ($i in $codeStarts) {
		$s = $i
		$p = $i - 1
		while ($p -ge 0) {
			if ($depth[$p] -ne 0) { break }
			$t = $LineArr[$p].Trim()
			if ($t -eq '') { break }
			if ($t.StartsWith('//') -or $t.StartsWith('#[')) { $s = $p; $p--; continue }
			break
		}
		$itemStarts.Add($s)
	}
	$chunks = [System.Collections.Generic.List[object]]::new()
	for ($k = 0; $k -lt $itemStarts.Count; $k++) {
		$s = $itemStarts[$k]
		$e = if ($k + 1 -lt $itemStarts.Count) { $itemStarts[$k + 1] } else { $count }
		while ($e - 1 -gt $s -and $LineArr[$e - 1] -eq '') { $e-- }
		$key = Get-TopKey -Start $s -EndEx $e
		if (-not $ItemOwner.ContainsKey($key)) { throw "未登记的顶层项: $key（改脚本归属表再跑）" }
		if ($key -eq 'use-header' -and $chunks.Count -gt 0 -and $chunks[$chunks.Count - 1].Key -eq 'use-header' -and $chunks[$chunks.Count - 1].EndEx -eq $s) {
			$chunks[$chunks.Count - 1].EndEx = $e
			continue
		}
		$chunks.Add([pscustomobject]@{ Key = $key; Start = $s; EndEx = $e })
	}
	# 每个块只能有一个项头（`use-header` 是多行合并块，单独放行）。
	$startSet = @{}
	foreach ($i in $codeStarts) { $startSet[$i] = $true }
	foreach ($c in $chunks) {
		if ($c.Key -eq 'use-header') { continue }
		$n = 0
		for ($i = $c.Start; $i -lt $c.EndEx; $i++) { if ($startSet.ContainsKey($i)) { $n++ } }
		if ($n -ne 1) { throw "顶层项切分异常：行 $($c.Start + 1) 起的块含 $n 个项头（期望 1）" }
	}
	$nonBlank = 0
	foreach ($l in $LineArr) { if ($l -ne '') { $nonBlank++ } }
	$covered = 0
	foreach ($c in $chunks) {
		for ($i = $c.Start; $i -lt $c.EndEx; $i++) { if ($LineArr[$i] -ne '') { $covered++ } }
	}
	if ($covered -ne $nonBlank) { throw "顶层项切分覆盖不全: $covered / $nonBlank 非空行" }
	$seenKeys = @{}
	foreach ($c in $chunks) { $seenKeys[$c.Key] = $true }
	foreach ($k in $ItemOwner.Keys) {
		if (-not $seenKeys.ContainsKey($k)) { throw "归属表里的顶层项在源文件中不存在: $k（可能已改名/删除，先修脚本）" }
	}

	# --- 2.2 `impl LogStore` 的方法块 ---
	$implChunk = $chunks | Where-Object { $_.Key -eq 'impl:LogStore' }
	if ($null -eq $implChunk) { throw '找不到 impl:LogStore' }
	$methods = Get-FnChunks -BodyStart ($implChunk.Start + 1) -BodyEndEx ($implChunk.EndEx - 1) -Label 'impl LogStore'
	$seenMethod = @{}
	foreach ($m in $methods) {
		if (-not $MethodOwner.ContainsKey($m.Name)) { throw "未登记的方法: $($m.Name)（改脚本归属表再跑）" }
		if ($seenMethod.ContainsKey($m.Name)) { throw "方法重复: $($m.Name)" }
		$seenMethod[$m.Name] = $true
	}
	foreach ($k in $MethodOwner.Keys) {
		if (-not $seenMethod.ContainsKey($k)) { throw "归属表里的方法在 impl LogStore 中不存在: $k" }
	}

	# --- 2.3 `mod tests` 内的函数块 ---
	$testsChunk = $chunks | Where-Object { $_.Key -eq 'mod:tests' }
	if ($null -eq $testsChunk) { throw '找不到 mod:tests' }
	$testFns = Get-FnChunks -BodyStart ($testsChunk.Start + 1) -BodyEndEx ($testsChunk.EndEx - 1) -Label 'mod tests'
	$seenTest = @{}
	foreach ($t in $testFns) {
		if (-not $TestOwner.ContainsKey($t.Name)) { throw "未登记的测试/辅助函数: $($t.Name)（改脚本归属表再跑）" }
		if ($seenTest.ContainsKey($t.Name)) { throw "测试函数重复: $($t.Name)" }
		$seenTest[$t.Name] = $true
	}
	foreach ($k in $TestOwner.Keys) {
		if (-not $seenTest.ContainsKey($k)) { throw "归属表里的测试/辅助函数在 mod tests 中不存在: $k" }
	}

	# --- 2.4 目标缓冲 ---
	$fileLines = @{
		mod   = [System.Collections.Generic.List[string]]::new()
		sink  = [System.Collections.Generic.List[string]]::new()
		prune = [System.Collections.Generic.List[string]]::new()
	}
	$script:__fileLines = $fileLines
	$script:__newLines = [System.Collections.Generic.List[string]]::new()
	# 跨模块文档链接修补：`LOG_MAX_ROWS` 已搬到 prune.rs，sink.rs 里 [`LOG_MAX_ROWS`]
	# 的 intra-doc link 解析不到（rustdoc 警告），改成普通代码字面量（只改文档，零行为变更）。
	$script:__rewrites = @(
		[pscustomobject]@{
			Old = '/// 会一直涨到 [`LOG_MAX_ROWS`] 之上。现在由 `cb-log-writer` 线程按时间/计数'
			New = '/// 会一直涨到 `LOG_MAX_ROWS` 之上。现在由 `cb-log-writer` 线程按时间/计数'
		}
	)
	$rewrittenOld = [System.Collections.Generic.List[string]]::new()
	$placements = [System.Collections.Generic.List[object]]::new() # 逐块字节一致断言
	$linePlacements = [System.Collections.Generic.List[object]]::new() # 单行/转换后文本断言
	$absentTexts = [System.Collections.Generic.List[object]]::new() # 转换前的旧行必须消失
	$transformed = [System.Collections.Generic.List[string]]::new()

	function Emit {
		param([string]$File, [string]$Text, [switch]$New)
		$script:__fileLines[$File].Add($Text)
		if ($New) { $script:__newLines.Add($Text) }
	}
	function Emit-Chunk {
		param([string]$File, [int]$Start, [int]$EndEx, [string]$Label)
		$emitted = [System.Collections.Generic.List[string]]::new()
		for ($i = $Start; $i -lt $EndEx; $i++) {
			$line = $script:__lines[$i]
			foreach ($rw in $script:__rewrites) {
				if ($line -ceq $rw.Old) {
					$line = $rw.New
					$script:__newLines.Add($rw.New)
					$rewrittenOld.Add($rw.Old)
					$absentTexts.Add([pscustomobject]@{ Label = "$Label (doc link)"; Text = $rw.Old })
					break
				}
			}
			$script:__fileLines[$File].Add($line)
			$emitted.Add($line)
		}
		$placements.Add([pscustomobject]@{ File = $File; Label = $Label; Text = ($emitted -join "`n") })
	}
	function Emit-Transformed([string]$File, [int]$Start, [int]$EndEx, [string]$Old, [string]$New, [string]$Label) {
		$hit = 0
		for ($i = $Start; $i -lt $EndEx; $i++) {
			if ($script:__lines[$i] -ceq $Old) {
				$script:__fileLines[$File].Add($New)
				$script:__newLines.Add($New)
				$hit++
			}
			else {
				$script:__fileLines[$File].Add($script:__lines[$i])
			}
		}
		if ($hit -ne 1) { throw "$Label 的可见性改写命中 $hit 次（期望 1）：$Old" }
		$linePlacements.Add([pscustomobject]@{ File = $File; Label = $Label; Text = $New })
		$absentTexts.Add([pscustomobject]@{ Label = $Label; Text = $Old })
		$transformed.Add($Label)
	}

	# --- 2.5 文件头 ---
	foreach ($l in $Banner.mod) { Emit 'mod' $l -New }
	Emit 'mod' '' -New
	Emit 'mod' 'mod prune;' -New
	Emit 'mod' 'mod sink;' -New
	Emit 'mod' '' -New
	Emit 'mod' 'pub use prune::PruneStats;' -New
	Emit 'mod' 'pub use sink::{LogSink, LOG_SINK_CAPACITY, LOG_SINK_JOIN_TIMEOUT};' -New
	Emit 'mod' '' -New

	foreach ($l in $Banner.sink) { Emit 'sink' $l -New }
	Emit 'sink' '' -New

	foreach ($l in $Banner.prune) { Emit 'prune' $l -New }
	Emit 'prune' '' -New
	Emit 'prune' 'use rusqlite::params;' -New
	Emit 'prune' '' -New
	Emit 'prune' 'use super::LogStore;' -New

	# --- 2.6 逐项搬移（保持各文件内的原始相对顺序） ---
	foreach ($c in $chunks) {
		$owner = $ItemOwner[$c.Key]
		if ($c.Key -eq 'use-header') {
			# 前 3 行留给 mod.rs，后 4 行（std::sync/std::time）留给 sink.rs；逐行原样搬。
			for ($i = $c.Start; $i -lt $c.EndEx; $i++) {
				$line = $LineArr[$i]
				if ($line -eq '') { continue }
				$target = if ($i -lt $c.Start + 3) { 'mod' } else { 'sink' }
				Emit $target $line
				$linePlacements.Add([pscustomobject]@{ File = $target; Label = "use-header:$($i + 1)"; Text = $line })
			}
			Emit 'sink' '' -New
			Emit 'sink' 'use super::{insert_multilang_row, LogStore};' -New
			continue
		}
		if ($c.Key -eq 'impl:LogStore') {
			Emit 'mod' '' -New
			Emit 'mod' $LineArr[$c.Start]
			$first = $true
			foreach ($m in $methods) {
				if ($MethodOwner[$m.Name] -ne 'mod') { continue }
				if (-not $first) { Emit 'mod' '' -New }
				Emit-Chunk 'mod' $m.Start $m.EndEx "impl LogStore::$($m.Name)"
				$first = $false
			}
			Emit 'mod' '}' -New
			Emit 'prune' '' -New
			Emit 'prune' 'impl LogStore {' -New
			$first = $true
			foreach ($m in $methods) {
				if ($MethodOwner[$m.Name] -ne 'prune') { continue }
				if (-not $first) { Emit 'prune' '' -New }
				Emit-Chunk 'prune' $m.Start $m.EndEx "impl LogStore::$($m.Name)"
				$first = $false
			}
			Emit 'prune' '}' -New
			continue
		}
		if ($c.Key -eq 'mod:tests') { continue }
		Emit $owner '' -New
		$label = $c.Key
		if ($owner -eq 'prune') {
			if ($c.Key -eq 'const:LOG_RETENTION_DAYS') {
				Emit-Transformed $owner $c.Start $c.EndEx 'const LOG_RETENTION_DAYS: i64 = 7;' 'pub(super) const LOG_RETENTION_DAYS: i64 = 7;' $label
				continue
			}
			if ($c.Key -eq 'const:MS_PER_DAY') {
				Emit-Transformed $owner $c.Start $c.EndEx 'const MS_PER_DAY: i64 = 24 * 60 * 60 * 1000;' 'pub(super) const MS_PER_DAY: i64 = 24 * 60 * 60 * 1000;' $label
				continue
			}
		}
		Emit-Chunk $owner $c.Start $c.EndEx $label
	}

	# --- 2.7 测试：共享辅助 → mod.rs 的 test_util；其余按被测主语分布 ---
	$testUtil = $testFns | Where-Object { $TestOwner[$_.Name] -eq 'test-util' }
	if ($testUtil.Count -ne 1) { throw 'test_util 辅助函数数量异常' }
	Emit 'mod' '' -New
	Emit 'mod' '#[cfg(test)]' -New
	Emit 'mod' 'mod test_util {' -New
	Emit 'mod' "`tuse super::LogStore;" -New
	Emit 'mod' '' -New
	Emit-Transformed 'mod' $testUtil[0].Start $testUtil[0].EndEx '	fn write_at(store: &mut LogStore, ts_utc: i64) {' '	pub(super) fn write_at(store: &mut LogStore, ts_utc: i64) {' 'test-util:write_at'
	Emit 'mod' '}' -New

	$testsPerFile = @{ mod = [System.Collections.Generic.List[object]]::new(); prune = [System.Collections.Generic.List[object]]::new(); sink = [System.Collections.Generic.List[object]]::new() }
	foreach ($t in $testFns) {
		$o = $TestOwner[$t.Name]
		if ($o -eq 'test-util') { continue }
		$testsPerFile[$o].Add($t)
	}
	$extraUses = @{
		mod   = @('use super::*;')
		prune = @('use super::super::test_util::write_at;', 'use super::*;')
		sink  = @('use super::super::test_util::write_at;', 'use super::*;', 'use crate::logs::prune::{LOG_RETENTION_DAYS, MS_PER_DAY};')
	}
	foreach ($f in @('mod', 'prune', 'sink')) {
		Emit $f '' -New
		Emit $f '#[cfg(test)]' -New
		Emit $f 'mod tests {' -New
		foreach ($u in $extraUses[$f]) { Emit $f "`t$u" -New }
		foreach ($t in $testsPerFile[$f]) {
			Emit $f '' -New
			Emit-Chunk $f $t.Start $t.EndEx "tests::$($t.Name)"
		}
		Emit $f '}' -New
	}

	# --- 2.8 生成文本（LF 结尾） ---
	$contents = @{}
	foreach ($f in @('mod', 'prune', 'sink')) {
		$contents[$f] = (($fileLines[$f] -join "`n") + "`n")
	}

	return [pscustomobject]@{
		Lines         = $LineArr
		Chunks        = $chunks
		Methods       = $methods
		TestFns       = $testFns
		Contents      = $contents
		NewLines      = $script:__newLines
		Placements    = $placements
		LinePlacements = $linePlacements
		AbsentTexts   = $absentTexts
		Transformed   = $transformed
		Rewrites      = $rewrittenOld
	}
}

# ---------------------------------------------------------------------------
# 3. 自检：逐块字节一致 + 唯一归属 + 行多重集合守恒 + 策略值/测试清单
# ---------------------------------------------------------------------------
function Invoke-Verify {
	param($Built, [hashtable]$Actual)

	$fail = 0
	$lines = $Built.Lines
	$chunkTextOf = {
		param($s, $e)
		if ($e - $s -eq 1) { return $lines[$s] }
		return ($lines[$s..($e - 1)]) -join "`n"
	}

	# (1) 逐块字节一致 + 唯一归属
	foreach ($p in $Built.Placements) {
		$hits = 0
		$hitFile = ''
		foreach ($f in @('mod', 'prune', 'sink')) {
			$n = Get-Occurrences $Actual[$f] $p.Text
			if ($n -gt 0) { $hits += $n; $hitFile = $f }
		}
		if ($hits -ne 1 -or $hitFile -ne $p.File) {
			Write-Host ("  [FAIL] 块 $($p.Label)：命中 $hits 次（文件 $hitFile），期望 1 次于 $($p.File)")
			$fail++
		}
	}
	Write-Host ("逐块字节一致/唯一归属：$($Built.Placements.Count) 块，失败 $fail")

	# (2) 单行搬运断言
	foreach ($p in $Built.LinePlacements) {
		$n = Get-Occurrences $Actual[$p.File] $p.Text
		if ($n -lt 1) {
			Write-Host ("  [FAIL] 行 $($p.Label) 未出现在 $($p.File)")
			$fail++
		}
	}
	foreach ($a in $Built.AbsentTexts) {
		$found = ''
		foreach ($f in @('mod', 'prune', 'sink')) {
			foreach ($l in ($Actual[$f] -split "`n")) {
				if ($l -ceq $a.Text) { $found = $f; break }
			}
			if ($found -ne '') { break }
		}
		if ($found -ne '') {
			Write-Host ("  [FAIL] 转换前旧行仍存在（$($a.Label)，文件 $found）")
			$fail++
		}
	}
	Write-Host ("单行/转换断言：$($Built.LinePlacements.Count) 行，失败 $fail")

	# (3) 行多重集合守恒
	$baseCounts = @{}
	foreach ($l in $lines) { if ($l -ne '') { Add-Count $baseCounts $l } }
	$actCounts = @{}
	foreach ($f in @('mod', 'prune', 'sink')) {
		foreach ($l in ($Actual[$f] -split "`n")) { if ($l -ne '') { Add-Count $actCounts $l } }
	}
	$expectedMissing = @{}
	$expectedMissing['const LOG_RETENTION_DAYS: i64 = 7;'] = 1
	$expectedMissing['const MS_PER_DAY: i64 = 24 * 60 * 60 * 1000;'] = 1
	$expectedMissing["`tfn write_at(store: &mut LogStore, ts_utc: i64) {"] = 1
	foreach ($rw in $Built.Rewrites) { Add-Count $expectedMissing $rw }
	$newCounts = @{}
	foreach ($l in $Built.NewLines) { if ($l -ne '') { Add-Count $newCounts $l } }

	$missing = @{}
	$extra = @{}
	foreach ($k in $baseCounts.Keys) {
		$d = $baseCounts[$k] - (Get-Count $actCounts $k)
		if ($d -gt 0) { $missing[$k] = $d }
	}	foreach ($k in $actCounts.Keys) {
		$d = $actCounts[$k] - (Get-Count $baseCounts $k)
		if ($d -gt 0) { $extra[$k] = $d }
	}
	$missingOk = $true
	foreach ($k in $expectedMissing.Keys) {
		if ((Get-Count $missing $k) -ne $expectedMissing[$k]) {
			Write-Host ("  [FAIL] 期望丢失行缺失: $k（实际 {0}，期望 {1}）" -f (Get-Count $missing $k), $expectedMissing[$k])
			$missingOk = $false
		}
	}
	foreach ($k in $missing.Keys) {
		if (-not $expectedMissing.ContainsKey($k)) {
			Write-Host ("  [FAIL] 非预期丢失行（{0}x）: {1}" -f $missing[$k], $k)
			$missingOk = $false
		}
	}
	$extraOk = $true
	foreach ($k in $extra.Keys) {
		if ((Get-Count $newCounts $k) -lt $extra[$k]) {
			Write-Host ("  [FAIL] 非预期新增行（{0}x，新增清单只有 {1}x）: {2}" -f $extra[$k], (Get-Count $newCounts $k), $k)
			$extraOk = $false
		}
	}
	Write-Host ("非空行：基线 {0} 种 / 拆分后 {1} 种；丢失行 {2} 种；多出行 {3} 种（全部有归属检查）" -f $baseCounts.Count, $actCounts.Count, $missing.Keys.Count, $extra.Keys.Count)
	Write-Host ('  期望丢失（可见性改写）：' + (($expectedMissing.Keys | Sort-Object) -join ' | '))
	if ($Built.Rewrites.Count -gt 0) { Write-Host ('  文档链接改写（{0} 行，零行为变更）：' -f $Built.Rewrites.Count) }
	Write-Host ('  允许新增：' + (($newCounts.Keys | Sort-Object) -join ' | '))
	if (-not $missingOk) { $fail++ }
	if (-not $extraOk) { $fail++ }

	# (4) 测试清单：12 个 #[test] + 测试名集合不变
	$all = ($Actual['mod'] + "`n" + $Actual['prune'] + "`n" + $Actual['sink'])
	$testAttr = Get-Occurrences $all '#[test]'
	if ($testAttr -ne 12) {
		Write-Host ("  [FAIL] #[test] 数量 = $testAttr（期望 12）")
		$fail++
	}
	$baseTestNames = @($Built.TestFns | Where-Object { $_.IsTest } | ForEach-Object { $_.Name })
	$badNames = 0
	foreach ($n in $baseTestNames) {
		$occ = Get-Occurrences $all "fn $n("
		if ($occ -ne 1) {
			Write-Host ("  [FAIL] 测试函数 $n 出现 $occ 次（期望 1）")
			$badNames++
		}
	}
	if ($baseTestNames.Count -ne 12) { Write-Host ("  [FAIL] 基线测试函数数 = $($baseTestNames.Count)（期望 12）"); $badNames++ }
	Write-Host ("测试清单：#test = {0}，测试函数 {1} 个，异常 {2}" -f $testAttr, $baseTestNames.Count, $badNames)
	$fail += $badNames

	# (5) 保留策略 / 队列 / 批量 / VACUUM 逐字保留
	$checks = @(
		@{ File = 'prune'; Text = 'pub(super) const LOG_RETENTION_DAYS: i64 = 7;' },
		@{ File = 'prune'; Text = 'const LOG_MAX_ROWS: i64 = 200_000;' },
		@{ File = 'prune'; Text = 'const LOG_VACUUM_MIN_DELETED: i64 = 10_000;' },
		@{ File = 'prune'; Text = 'pub(super) const MS_PER_DAY: i64 = 24 * 60 * 60 * 1000;' },
		@{ File = 'prune'; Text = 'DELETE FROM logs WHERE ts_utc < ?1' },
		@{ File = 'prune'; Text = 'ORDER BY ts_utc ASC, id ASC LIMIT ?1' },
		@{ File = 'prune'; Text = 'VACUUM' },
		@{ File = 'sink'; Text = 'pub const LOG_SINK_CAPACITY: usize = 4096;' },
		@{ File = 'sink'; Text = 'const LOG_SINK_BATCH_MAX: usize = 256;' },
		@{ File = 'sink'; Text = 'const LOG_SINK_IDLE_POLL: Duration = Duration::from_millis(500);' },
		@{ File = 'sink'; Text = 'const LOG_SINK_DROP_REPORT_INTERVAL: Duration = Duration::from_secs(5);' },
		@{ File = 'sink'; Text = 'const LOG_PRUNE_INTERVAL: Duration = Duration::from_mins(5);' },
		@{ File = 'sink'; Text = 'const LOG_PRUNE_WRITTEN_THRESHOLD: u64 = 10_000;' },
		@{ File = 'sink'; Text = 'pub const LOG_SINK_JOIN_TIMEOUT: Duration = Duration::from_secs(10);' },
		@{ File = 'sink'; Text = '.name("cb-log-writer".to_string())' },
		@{ File = 'mod'; Text = 'pub const LOG_SCHEMA_VERSION: i64 = 2;' },
		@{ File = 'mod'; Text = 'CREATE TABLE IF NOT EXISTS logs (' },
		@{ File = 'mod'; Text = 'INSERT INTO logs (ts_utc, level, component, category, message, exception, props_json)' },
		@{ File = 'mod'; Text = 'pub use prune::PruneStats;' },
		@{ File = 'mod'; Text = 'pub use sink::{LogSink, LOG_SINK_CAPACITY, LOG_SINK_JOIN_TIMEOUT};' }
	)
	$badConst = 0
	foreach ($chk in $checks) {
		if ((Get-Occurrences $Actual[$chk.File] $chk.Text) -lt 1) {
			Write-Host ("  [FAIL] 缺失策略/契约文本（$($chk.File)）: $($chk.Text)")
			$badConst++
		}
	}
	Write-Host ("策略/契约文本：{0} 条，异常 {1}" -f $checks.Count, $badConst)
	$fail += $badConst

	# (6) 每个文件 LF 结尾、无 CR
	foreach ($f in @('mod', 'prune', 'sink')) {
		if (-not $Actual[$f].EndsWith("`n") -or $Actual[$f].EndsWith("`n`n")) {
			Write-Host ("  [FAIL] $f 结尾换行不规范")
			$fail++
		}
		if ($Actual[$f].Contains("`r")) {
			Write-Host ("  [FAIL] $f 含 CR（rustfmt newline_style=Unix）")
			$fail++
		}
	}

	$ok = ($fail -eq 0)
	Write-Host ('RESULT: ' + $(if ($ok) { 'PASS' } else { 'FAIL' }))
	return $ok
}

# ---------------------------------------------------------------------------
# 4. 模式分发
# ---------------------------------------------------------------------------
if ($VerifyOnly) {
	if (-not (Test-Path -LiteralPath $BaselinePath)) { throw "找不到基线快照: $BaselinePath" }
	$baselineLines = Read-RustLines $BaselinePath
	$built = Build-Targets -LineArr $baselineLines
	$actual = @{}
	foreach ($f in @('mod', 'prune', 'sink')) {
		$p = Join-Path $outDir "$f.rs"
		if (-not (Test-Path -LiteralPath $p)) { throw "缺文件: $p" }
		$actual[$f] = [System.IO.File]::ReadAllText($p)
	}
	$ok = Invoke-Verify -Built $built -Actual $actual
	if (-not $ok) { exit 1 }
	return
}

$sourceLines = Read-RustLines $srcPath
$built = Build-Targets -LineArr $sourceLines

if ($Outline) {
	Write-Output "源文件: $srcPath ($($sourceLines.Count) 行)"
	Write-Output '--- 顶层项归属 ---'
	foreach ($c in $built.Chunks) {
		$owner = $ItemOwner[$c.Key]
		Write-Output ("{0,5}-{1,-5} {2,-40} -> {3}" -f ($c.Start + 1), $c.EndEx, $c.Key, $owner)
	}
	Write-Output '--- impl LogStore 方法归属 ---'
	foreach ($m in $built.Methods) {
		Write-Output ("{0,5}-{1,-5} {2,-24} -> {3}" -f ($m.Start + 1), $m.EndEx, $m.Name, $MethodOwner[$m.Name])
	}
	Write-Output '--- mod tests 函数归属 ---'
	foreach ($t in $built.TestFns) {
		Write-Output ("{0,5}-{1,-5} {2,-58} -> {3}" -f ($t.Start + 1), $t.EndEx, $t.Name, $TestOwner[$t.Name])
	}
	Write-Output '--- 目标文件行数 ---'
	foreach ($f in @('mod', 'prune', 'sink')) {
		$n = (($built.Contents[$f] -split "`n").Count - 1)
		Write-Output ("  logs/{0,-5}.rs {1,5} 行" -f $f, $n)
	}
	Write-Output '--- 可见性改写 ---'
	foreach ($t in $built.Transformed) { Write-Output "  $t" }
	return
}

# -Apply：先在内存里自检，PASS 才落盘
$ok = Invoke-Verify -Built $built -Actual $built.Contents
if (-not $ok) { throw '自检失败：未写任何文件（logs.rs 保持不变）' }

if (-not (Test-Path -LiteralPath $outDir)) { New-Item -ItemType Directory -Path $outDir | Out-Null }
else {
	$existing = @(Get-ChildItem -LiteralPath $outDir -Filter '*.rs' -ErrorAction SilentlyContinue)
	if ($existing.Count -gt 0) { throw "目标目录已有 .rs 文件，拒绝覆盖: $outDir" }
}
foreach ($f in @('mod', 'prune', 'sink')) {
	[System.IO.File]::WriteAllText((Join-Path $outDir "$f.rs"), $built.Contents[$f], $utf8)
}
Remove-Item -LiteralPath $srcPath

Write-Output 'split-logs.ps1 完成（cb_core/src/logs.rs 已删除）：'
foreach ($f in @('mod', 'prune', 'sink')) {
	$n = (($built.Contents[$f] -split "`n").Count - 1)
	Write-Output ("  cb_core/src/logs/{0,-5}.rs {1,5} 行" -f $f, $n)
}
