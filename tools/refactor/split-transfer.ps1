# tools/refactor/split-transfer.ps1
#
# t20 阶段 A：把 `cb_core/src/session/transfer/mod.rs`（t18 整块搬来的 5557 行 C1 传输执行体）
# 机械拆成 `plan.rs` / `recv.rs` / `send.rs` + 留在 `mod.rs` 的共享项与测试。
#
# 与 t18 的 `split-actor.ps1` 同一模式：词法扫描 → 顶层项/impl 方法边界 → 归属表 → 逐行归属 →
# 可见性放宽（private → pub(crate)）→ 写出 + 自检（每个原始行恰好被搬走一次）。
#
# 相对 split-actor.ps1 的两处修正 / 适配：
#   1. `mod x;` 这类“声明式”项按 `;` 收尾（t18 脚本把它当块型项，会吞掉后面的全部 const）；
#   2. 子文件统一 `use super::*;` + `use crate::session::imports::*;`，父模块用
#      `pub(crate) use plan::*; ...` 把兄弟项再导出，因此不再需要逐名字生成跨文件 import。
#
# 用法：
#   pwsh tools/refactor/split-transfer.ps1 -Outline   # 只看解析结果
#   pwsh tools/refactor/split-transfer.ps1            # 落盘（写 cb_core/src/session/transfer/）
param(
	[switch]$Outline
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$transferPath = Join-Path $repoRoot 'cb_core/src/session/transfer/mod.rs'
$utf8 = [System.Text.UTF8Encoding]::new($false)

$text = [System.IO.File]::ReadAllText($transferPath)
if ($text -match "`r`n") { $text = $text -replace "`r`n", "`n" }
$lines = $text -split "`n"
if ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq '') { $lines = $lines[0..($lines.Count - 2)] }

# --- 0. 机械改名（阶段 A 允许的唯一“非搬移”改动：仅标识符改名，零语义变更） ---------
# §4.3.5：流级自适应统一叫 StreamAdapt*，避免与连接级 ConnBackoff 共用 “backoff” 一词。
$renames = [ordered]@{
	'STREAM_PROBE_GAIN_THRESHOLD' = 'STREAM_ADAPT_GAIN_THRESHOLD'
	'STREAM_LOSS_BACKOFF_RATE'    = 'STREAM_ADAPT_LOSS_REDUCE_RATE'
	'STREAM_SRTT_BACKOFF_RATIO'   = 'STREAM_ADAPT_SRTT_REDUCE_RATIO'
	'STREAM_PROBE_MIN_INTERVAL'   = 'STREAM_ADAPT_MIN_INTERVAL'
	'STREAM_PROBE_MAX_INTERVAL'   = 'STREAM_ADAPT_MAX_INTERVAL'
	'StreamControllerInput'       = 'StreamAdaptInput'
	'StreamControllerDecision'    = 'StreamAdaptDecision'
	'StreamDecisionReason'        = 'StreamAdaptReason'
	'decide_stream_count'         = 'StreamAdapt::decide'
}
for ($i = 0; $i -lt $lines.Count; $i++) {
	$line = $lines[$i]
	foreach ($from in $renames.Keys) { $line = $line -replace "\b$from\b", $renames[$from] }
	$lines[$i] = $line
}
# `StreamAdapt::decide` 的定义行要还原成 `impl StreamAdapt` 里的 `fn decide`（见 §5.5）。
$decideDefIdx = -1
for ($i = 0; $i -lt $lines.Count; $i++) {
	if ($lines[$i] -match '^pub\(crate\) fn StreamAdapt::decide\(') { $decideDefIdx = $i; break }
}
if ($decideDefIdx -lt 0) { throw '找不到 `decide_stream_count` 的定义行（改名后应为 `fn StreamAdapt::decide`）' }

# --- 1. 词法扫描：每行行首/行末的括号深度（字符串与注释里的括号不算） ----------------
$depthAtStart = New-Object 'int[]' $lines.Count
$depthAtEnd = New-Object 'int[]' $lines.Count
$depth = 0
$state = 'code'
$blockNest = 0
$rawHashes = 0
for ($li = 0; $li -lt $lines.Count; $li++) {
	$depthAtStart[$li] = $depth
	$line = $lines[$li]
	$i = 0
	while ($i -lt $line.Length) {
		$c = $line[$i]
		switch ($state) {
			'line_comment' { $i = $line.Length }
			'block_comment' {
				if ($c -eq '/' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '*') { $blockNest++; $i += 2; continue }
				if ($c -eq '*' -and ($i + 1) -lt $line.Length -and $line[$i + 1] -eq '/') {
					$blockNest--; $i += 2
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
	$depthAtEnd[$li] = $depth
}
for ($k = 1; $k -lt $depthAtStart.Count; $k++) { if ($depthAtStart[$k] -ne $depthAtEnd[$k - 1]) { throw "深度追踪不一致: 第 $($k + 1) 行" } }
if ($depthAtEnd[$depthAtEnd.Count - 1] -ne 0) { throw '文件末尾括号未闭合' }

# --- 2. 顶层项（depth 0），doc/属性前缀归入同一项 ------------------------------------
function Get-PrefixStart([int]$idx) {
	$start = $idx
	$probe = $idx - 1
	while ($probe -ge 0) {
		if ($depthAtStart[$probe] -ne 0) { break }
		$t = $lines[$probe].TrimStart()
		if ($t -eq '' -or $t -eq '}') { break }
		if ($t.StartsWith('///') -or $t.StartsWith('//!') -or $t.StartsWith('//') -or
			$t.StartsWith('#[') -or $t.StartsWith('/**') -or $t.StartsWith('*') -or $t.StartsWith('*/')) {
			$start = $probe; $probe--; continue
		}
		break
	}
	return $start
}
$itemStartRegex = '^(pub |pub\(crate\) |pub\(super\) )?(async )?(unsafe )?(const )?(fn |struct |enum |union |impl |mod |trait |type |const |static |use |macro_rules! )'
$items = [System.Collections.Generic.List[object]]::new()
$declMods = [System.Collections.Generic.List[object]]::new()
for ($li = 0; $li -lt $lines.Count; $li++) {
	if ($depthAtStart[$li] -ne 0) { continue }
	$sig = $lines[$li].Trim()
	if ($sig -notmatch $itemStartRegex) { continue }
	$start = Get-PrefixStart $li
	$kind = 'other'
	$visPrefix = '(pub(\(\w+\))? +)?(default +)?(async +)?(unsafe +)?(const +)?(extern +"[\w-]+" +)?'
	foreach ($k in @('impl', 'mod', 'struct', 'enum', 'trait', 'fn', 'const', 'static', 'type', 'use', 'macro_rules!')) {
		if ($sig -match "^$visPrefix$([regex]::Escape($k))[ !{<(]") { $kind = $k; break }
	}
	$name = $sig
	if ($kind -eq 'impl') { $name = (($sig -replace '^impl ', '') -replace ' \{$', '' -replace '<.*>$', '').Trim() }
	elseif ($kind -eq 'mod') { $name = (($sig -replace '^(pub(\(\w+\))? )?mod ', '') -replace ' \{$', '' -replace ';$', '').Trim() }
	elseif ($kind -eq 'fn') { $name = (($sig -replace "^$visPrefix", '') -replace '^fn ', '') -replace '[(<].*$', ''; $name = $name.Trim() }
	elseif ($kind -eq 'use') { $name = 'use' }
	else { $name = (($sig -replace '^(pub(\(\w+\))? )?(union |struct|enum|trait|type|const|static) ', '') -replace '[\s{<(=;:].*$', '').Trim() }
	# 结尾判定：声明式项（以 `;` 收尾，含 `mod x;`）到分号行为止；块型项到深度回 0 的 `}` 行为止。
	$end = -1
	if ($sig.EndsWith(';') -or $kind -eq 'use') {
		# 声明式项 / 多行 `use ...::{...};`：到「深度回 0 且以 `;` 收尾」的行为止。
		$end = $li
		if ($depthAtEnd[$li] -ne 0 -or -not $lines[$li].TrimEnd().EndsWith(';')) {
			$probe = $li + 1
			while ($probe -lt $lines.Count) {
				if ($depthAtEnd[$probe] -eq 0 -and $lines[$probe].TrimEnd().EndsWith(';')) { $end = $probe; break }
				$probe++
			}
			if ($end -eq $li) { throw "声明式项未闭合: 第 $($li + 1) 行" }
		}
	} else {
		$probe = $li
		while ($probe -lt $lines.Count) {
			if ($depthAtEnd[$probe] -eq 0 -and $lines[$probe].TrimEnd().EndsWith('}')) { $end = $probe; break }
			$probe++
		}
		if ($end -lt 0) { throw "块型项未闭合: 第 $($li + 1) 行" }
		while ($end -gt $li -and $lines[$end].Trim() -eq '') { $end-- }
	}
	$item = [pscustomobject]@{ Kind = $kind; Name = $name; Sig = $sig; Start = $start; End = $end; Line = $li }
	if ($kind -eq 'mod' -and $sig.EndsWith(';')) { $declMods.Add($item) } else { $items.Add($item) }
	$li = $end
}

# `impl SessionActor` 的方法（depth 1）。
$actorImpl = $null
foreach ($it in $items) { if ($it.Kind -eq 'impl' -and $it.Name -eq 'SessionActor') { $actorImpl = $it; break } }
if ($null -eq $actorImpl) { throw '找不到顶层 `impl SessionActor {`' }
$methods = [System.Collections.Generic.List[object]]::new()
$li = $actorImpl.Line + 1
while ($li -lt $actorImpl.End) {
	if ($depthAtStart[$li] -eq 1 -and $lines[$li] -match '^\t(pub |pub\(crate\) |pub\(super\) )?(const |async )?fn ') {
		$start = $li
		$probe = $li - 1
		while ($probe -gt $actorImpl.Line) {
			$tt = $lines[$probe].TrimStart()
			if ($depthAtStart[$probe] -ne 1) { break }
			if ($tt -eq '' -or $tt -eq '}') { break }
			if ($tt.StartsWith('///') -or $tt.StartsWith('//') -or $tt.StartsWith('#[') -or $tt.StartsWith('/**') -or $tt.StartsWith('*') -or $tt.StartsWith('*/')) { $start = $probe; $probe--; continue }
			break
		}
		$end = -1
		$probe = $li
		while ($probe -lt $actorImpl.End) {
			$probe++
			if ($probe -ge $actorImpl.End) { break }
			if ($depthAtStart[$probe] -eq 2 -and $lines[$probe].TrimEnd() -eq "`t}") { $end = $probe; break }
		}
		if ($end -lt 0) { throw "方法结束未定位: 第 $($li + 1) 行" }
		$sig = $lines[$li].Trim()
		$name = ($sig -replace '^(pub(\([a-z]+\))? )?(async )?(const )?fn ', '') -replace '[(<].*$', ''
		$methods.Add([pscustomobject]@{ Name = $name; Start = $start; End = $end; Line = $li })
		$li = $end + 1
		continue
	}
	$li++
}

if ($Outline) {
	Write-Output ("transfer/mod.rs 共 {0} 行；顶层项 {1}（其中 mod 声明 {2}）；impl SessionActor 行 {3}..{4}；方法 {5}" -f `
			$lines.Count, $items.Count, $declMods.Count, ($actorImpl.Start + 1), ($actorImpl.End + 1), $methods.Count)
	Write-Output '--- 顶层项 ---'
	foreach ($it in $items) { Write-Output ("{0,5}-{1,-5} {2,-10} {3}" -f ($it.Start + 1), ($it.End + 1), $it.Kind, $it.Name) }
	Write-Output '--- mod 声明（留在 mod.rs banner）---'
	foreach ($it in $declMods) { Write-Output ("{0,5} {1}" -f ($it.Line + 1), $it.Sig) }
	Write-Output '--- impl SessionActor 方法 ---'
	foreach ($m in $methods) { Write-Output ("{0,5}-{1,-5} {2}" -f ($m.Start + 1), ($m.End + 1), $m.Name) }
	return
}

# --- 4. 归属表（§4.3.1 / §4.4.10：plan=区间规划+流级自适应，recv=入站，send=出站） ----
# `decide_stream_count` 改名后变成 `StreamAdapt::decide` 的**定义行**，单独挪进 `impl StreamAdapt`
# （见 §6 的 `$decideItem`），不参与普通归属。
$decideItem = $null
$keptItems = [System.Collections.Generic.List[object]]::new()
foreach ($it in $items) {
	if ($it.Kind -eq 'fn' -and $it.Line -eq $decideDefIdx) { $decideItem = $it } else { $keptItems.Add($it) }
}
$items = $keptItems
if ($null -eq $decideItem) { throw '`decide_stream_count` 缺失' }

$Assign = @{}
function Set-Assign([string]$target, [string[]]$keys) {
	foreach ($k in $keys) {
		if ($Assign.ContainsKey($k)) { throw "归属重复: $k" }
		$Assign[$k] = $target
	}
}
Set-Assign 'plan' @(
	'fn|plan_ranges', 'fn|initial_range_plan', 'fn|validate_range_plan', 'fn|stream_probe_interval',
	'fn|route_range_header', 'fn|content_end_route', 'fn|route_payload_stream', 'fn|chunk_send_timeout',
	'struct|StreamAdaptInput', 'enum|StreamAdaptReason', 'struct|StreamAdaptDecision',
	'enum|RangeSlotState', 'struct|RangeSlot', 'impl|RangeSlot',
	'struct|ReceiverRanges', 'impl|ReceiverRanges', 'enum|RangeRoute', 'enum|ContentEndRoute',
	'enum|PayloadRoute',
	'const|LAN_RTT_THRESHOLD', 'const|LAN_PROBE_SLICE_MAX_BYTES', 'const|LAN_PROBE_SLICE_MIN_BYTES',
	'const|PROBE_MIN_REMAINING_BYTES', 'const|STREAM_ADAPT_GAIN_THRESHOLD',
	'const|STREAM_ADAPT_LOSS_REDUCE_RATE', 'const|STREAM_ADAPT_SRTT_REDUCE_RATIO',
	'const|STREAM_ADAPT_MIN_INTERVAL', 'const|STREAM_ADAPT_MAX_INTERVAL',
	'const|MAX_RANGE_STREAM_RETRIES', 'const|CHUNK_SEND_TIMEOUT_STEP_MS',
	'const|CHUNK_SEND_TIMEOUT_STEP_BYTES', 'const|CHUNK_SEND_TIMEOUT_CAP'
)
Set-Assign 'recv' @(
	'fn|receiver_slot_available', 'fn|receiver_idle_expired', 'fn|content_begin_admission',
	'fn|load_content_begin_facts', 'fn|commit_integrity_gate', 'fn|mark_item_content_cached',
	'fn|chunk_overrun', 'fn|finalize_receiver', 'fn|read_payload_header', 'fn|write_payload_header',
	'fn|spawn_payload_accept_loop', 'fn|receive_payload_stream', 'fn|sha256_file_hex',
	'struct|PayloadStats', 'impl|PayloadStats', 'struct|PendingPayload', 'struct|PayloadOpened',
	'enum|PayloadEvent', 'struct|ContentBeginFacts', 'struct|ContentBeginFileFacts',
	'enum|ReceiverState', 'enum|ReceiverTaskMsg', 'struct|FinalizeOutcome',
	'struct|ReceiverInbox', 'impl|ReceiverInbox', 'enum|PushOutcome', 'struct|ReceiverDone',
	'const|MAX_CONCURRENT_RECEIVERS', 'const|MAX_INFLIGHT_BYTES_PER_RECEIVER',
	'const|MAX_PENDING_BYTES_PER_RECEIVER', 'const|RECEIVER_IDLE_TIMEOUT_MS',
	'const|PAYLOAD_HEADER_TIMEOUT', 'const|PAYLOAD_REGISTRATION_GRACE_MS',
	'const|CONTENT_END_WITHOUT_PAYLOAD_GRACE_MS', 'const|MAX_PENDING_PAYLOAD_STREAMS',
	'const|MAX_PAYLOAD_HEADER_READERS', 'const|CANCELLED_PAYLOAD_TTL_MS',
	'const|MAX_CANCELLED_PAYLOADS', 'const|CONTENT_END_TIMEOUT', 'const|FINALIZE_PLACEHOLDER_GRACE_MS',
	'method|handle_content_begin', 'method|drop_pending_payload', 'method|validate_payload_header',
	'method|attach_payload', 'method|handle_payload_opened', 'method|handle_payload_event',
	'method|take_receiving', 'method|abort_receiver', 'method|record_cancelled_payload',
	'method|sweep_idle_receivers', 'method|handle_content_end', 'method|begin_finalize',
	'method|handle_receiver_done', 'method|handle_content_cancel', 'method|emit_transfer_failed'
)
Set-Assign 'send' @(
	'fn|resolve_outbound_content_path', 'fn|sender_slot_available', 'fn|sender_admission',
	'fn|send_payload_range', 'fn|rollback_sent_bytes', 'fn|drive_payload_plan',
	'enum|UploadMsg', 'struct|SenderState', 'enum|RangeSendError', 'impl|RangeSendError',
	'struct|PayloadPlanJob',
	'const|MAX_CONCURRENT_SENDERS', 'const|MAX_PAYLOAD_STREAMS_PER_TRANSFER',
	'const|MAX_PAYLOAD_STREAMS_PER_SESSION',
	'method|handle_content_get', 'method|start_pull_request', 'method|handle_local_cancel'
)
Set-Assign 'mod' @(
	'impl|SessionActor', 'const|UPLOAD_CHUNK_BYTES',
	'struct|TempFileGuard', 'impl|Drop for TempFileGuard',
	'struct|TaskAbortGuard', 'impl|TaskAbortGuard', 'impl|Drop for TaskAbortGuard',
	'mod|transfer_guard_tests', 'mod|sender_auth_hardening_tests'
)
# use 项统一留在 mod.rs（其余文件靠 `use super::*;` 继承）。mod 声明由 banner 重生成。
$known = @{}
foreach ($it in $items) { if ($it.Kind -ne 'use') { $known["$($it.Kind)|$($it.Name)"] = $true } }
foreach ($m in $methods) { $known["method|$($m.Name)"] = $true }
foreach ($k in $Assign.Keys) { if (-not $known.ContainsKey($k)) { throw "归属表里的 key 不存在: $k" } }
$unassigned = @()
foreach ($k in $known.Keys) { if (-not $Assign.ContainsKey($k)) { $unassigned += $k } }
if ($unassigned.Count -gt 0) { throw "以下项/方法没有归属：`n  $(@($unassigned | Sort-Object) -join "`n  ")" }

function Get-Target([string]$key) {
	if ($Assign.ContainsKey($key)) { return $Assign[$key] }
	if ($key -eq 'use|use') { return 'mod' }
	throw "未定义归属: $key"
}
# --- 5. 逐行归属 -----------------------------------------------------------------
$Files = @('mod', 'plan', 'recv', 'send')
$owner = New-Object 'string[]' $lines.Count
function Set-Owner([int]$from, [int]$to, [string]$target) {
	for ($k = $from; $k -le $to; $k++) {
		if ($owner[$k]) { throw "行归属重叠: 第 $($k + 1) 行" }
		$owner[$k] = $target
	}
}
foreach ($it in $items) {
	if ($it.Kind -eq 'impl' -and $it.Name -eq 'SessionActor') { continue }
	Set-Owner $it.Start $it.End (Get-Target "$($it.Kind)|$($it.Name)")
}
foreach ($m in $methods) { Set-Owner $m.Start $m.End (Get-Target "method|$($m.Name)") }
Set-Owner $actorImpl.Line $actorImpl.Line 'mod'
Set-Owner $actorImpl.End $actorImpl.End 'mod'
Set-Owner $decideItem.Start $decideItem.End 'decide'
# 文件头 + `mod registry/state;` 声明由 banner 重生成（允许缺失）。
$headerEnd = 0
while ($headerEnd -lt $lines.Count -and ($lines[$headerEnd].TrimStart().StartsWith('//') -or $lines[$headerEnd].Trim() -eq '')) { $headerEnd++ }
for ($k = 0; $k -lt $headerEnd; $k++) { $owner[$k] = 'header' }
foreach ($it in $declMods) { for ($k = $it.Start; $k -le $it.End; $k++) { $owner[$k] = 'header' } }
# 剩余孤立注释块随“下一个有归属的行”；末尾随前一行。
for ($k = 0; $k -lt $lines.Count; $k++) {
	if ($owner[$k]) { continue }
	if ($lines[$k].Trim() -ne '' -and -not $lines[$k].TrimStart().StartsWith('//')) { throw "无法归属的非空行: 第 $($k + 1) 行 [$($lines[$k])]" }
	$next = ''
	for ($j = $k + 1; $j -lt $lines.Count; $j++) { if ($owner[$j] -and $owner[$j] -ne 'header') { $next = $owner[$j]; break } }
	if (-not $next) { for ($j = $k - 1; $j -ge 0; $j--) { if ($owner[$j] -and $owner[$j] -ne 'header') { $next = $owner[$j]; break } } }
	if (-not $next) { $next = 'mod' }
	$owner[$k] = $next
}
# `impl SessionActor` 的方法归属按方法名单独记账后，其所在 impl 的空行不应留在 mod；把 impl 内
# 未归属行（方法之间的空行/注释）跟随相邻方法。
for ($k = $actorImpl.Line + 1; $k -lt $actorImpl.End; $k++) {
	if ($owner[$k]) { continue }
	$next = ''
	for ($j = $k + 1; $j -lt $actorImpl.End; $j++) { if ($owner[$j]) { $next = $owner[$j]; break } }
	if (-not $next) { $next = 'mod' }
	$owner[$k] = $next
}
for ($k = 0; $k -lt $lines.Count; $k++) { if (-not $owner[$k]) { throw "行未归属: 第 $($k + 1) 行" } }

# --- 6. 可见性放宽：搬到子文件的项/字段/方法 → pub(crate) ---------------------------
$relax = @{}
function Add-Relax([int]$idx, [string]$text) {
	if ($relax.ContainsKey($idx)) { throw "重复放宽: 第 $($idx + 1) 行" }
	$relax[$idx] = $text
}
function Get-RelaxedHeader([string]$text) {
	if ($text -match '^pub(\(|\s)') { return $null }
	return "pub(crate) $text"
}
foreach ($it in $items) {
	$target = Get-Target "$($it.Kind)|$($it.Name)"
	if ($target -eq 'mod' -or $target -eq 'decide') { continue }
	if ($it.Kind -in @('fn', 'const', 'static', 'struct', 'enum', 'trait', 'type', 'union')) {
		$new = Get-RelaxedHeader $lines[$it.Line]
		if ($null -ne $new) { Add-Relax $it.Line $new }
	}
}
foreach ($m in $methods) {
	if ((Get-Target "method|$($m.Name)") -eq 'mod') { continue }
	if ($lines[$m.Line] -match '^\tpub(\(|\s)') { continue }
	Add-Relax $m.Line ($lines[$m.Line] -replace '^\t', "`tpub(crate) ")
}
# 搬走的类型自己的 inherent impl 方法 / 具名字段也要放宽（兄弟模块会跨文件使用）。
foreach ($it in $items) {
	if ($it.Kind -ne 'impl') { continue }
	$target = Get-Target "impl|$($it.Name)"
	if ($target -eq 'mod' -or $it.Name -match ' for ') { continue }
	for ($k = $it.Line + 1; $k -le $it.End; $k++) {
		if ($depthAtStart[$k] -ne 1) { continue }
		if ($lines[$k] -notmatch '^\t(async |const )?fn ') { continue }
		if ($lines[$k] -match '^\tpub(\(|\s)') { continue }
		Add-Relax $k ($lines[$k] -replace '^\t', "`tpub(crate) ")
	}
}
foreach ($it in $items) {
	if ($it.Kind -ne 'struct') { continue }
	if ((Get-Target "struct|$($it.Name)") -eq 'mod') { continue }
	$sig = $lines[$it.Line].Trim()
	$relaxed = if ($relax.ContainsKey($it.Line)) { $relax[$it.Line].Trim() } else { $sig }
	if ($relaxed -match '^pub(\(crate\) )?struct \w+\((.+)\);$') {
		if ($relaxed -notmatch '^pub(\(crate\) )?struct \w+\(pub\(') {
			$varName = ($relaxed -replace '^pub(\(crate\) )?struct (\w+)\(.*$', '$2')
			$body = ($relaxed -replace '^pub(\(crate\) )?struct \w+\(', '') -replace '\);$', ''
			$relax[$it.Line] = "pub(crate) struct ${varName}(pub(crate) ${body});"
		}
		continue
	}
	if (-not $sig.EndsWith('{')) { continue }
	for ($k = $it.Line + 1; $k -lt $it.End; $k++) {
		if ($depthAtStart[$k] -ne 1) { continue }
		$t = $lines[$k].TrimStart()
		if ($t.StartsWith('//') -or $t.StartsWith('#[') -or $t -eq '') { continue }
		if ($t -match '^pub(\(|\s)') { continue }
		if ($t -notmatch '^[A-Za-z_]\w*\s*:') { continue }
		Add-Relax $k ($lines[$k] -replace '^(\t+)', '$1pub(crate) ')
	}
}

# --- 7. 组装 ---------------------------------------------------------------------
$outDir = Join-Path $repoRoot 'cb_core/src/session/transfer'
$targetPath = @{
	mod  = $transferPath
	plan = Join-Path $outDir 'plan.rs'
	recv = Join-Path $outDir 'recv.rs'
	send = Join-Path $outDir 'send.rs'
}
$banner = @{
	mod  = @(
		'// cb_core/src/session/transfer/mod.rs',
		'//',
		'// t20 阶段 A（纯移动 + 标识符改名，零语义变更）：t18 整块搬来的 C1 传输执行体按',
		'// §4.3.1 / §4.4.10 细分为：',
		'//   - `plan.rs`  区间规划、流级自适应（`StreamAdapt`，与连接级 `ConnBackoff` 严格区分）、路由判定；',
		'//   - `recv.rs`  入站：ContentBegin 准入、payload 接收/校验、finalize；',
		'//   - `send.rs`  出站：ContentGet 准入、区间发送、取消；',
		'//   - `state.rs` / `registry.rs` 传输状态机与 `finish_transfer` 唯一出口（t20 前已交付）；',
		'//   - 本文件只留共享常量/守卫与两个测试模块，并 re-export 三个子模块的项。',
		'//',
		'// 子模块统一 `use super::*;` + `use crate::session::imports::*;`；跨文件项由本文件的',
		'// `pub(crate) use <child>::*;` 再导出，因此不再逐名字生成 import。'
	)
	plan = @(
		'// cb_core/src/session/transfer/plan.rs',
		'//',
		'// t20 阶段 A（纯移动 + 标识符改名，零语义变更）：区间规划、流级自适应与路由判定。',
		'// 流级自适应统一以 `StreamAdapt*` 命名（§4.3.5），与连接级 `ConnBackoff` / `DialPolicy` 的',
		'// “backoff” 彻底分开：本文件不出现连接退避语义。'
	)
	recv = @(
		'// cb_core/src/session/transfer/recv.rs',
		'//',
		'// t20 阶段 A（纯移动，零语义变更）：入站传输执行体 —— `ContentBegin` 准入、payload 流接收、',
		'// 区间校验、完整性闸门与 finalize。所有结束路径的收尾仍由 `registry::TransferRegistry::finish_transfer`',
		'// 统一处理（阶段 B 接线）。'
	)
	send = @(
		'// cb_core/src/session/transfer/send.rs',
		'//',
		'// t20 阶段 A（纯移动，零语义变更）：出站传输执行体 —— `ContentGet` 准入、区间发送、',
		'// 发送侧取消。结束路径同样汇入 `registry::TransferRegistry::finish_transfer`（阶段 B 接线）。'
	)
}
$body = @{}
$origin = @{}
foreach ($f in $Files) { $body[$f] = [System.Collections.Generic.List[string]]::new(); $origin[$f] = [System.Collections.Generic.List[int]]::new() }
function Add-BodyLine([string]$f, [string]$text, [int]$src) { $body[$f].Add($text); $origin[$f].Add($src) }
function Add-Gap([string]$f) { $last = $body[$f].Count - 1; if ($last -ge 0 -and $body[$f][$last] -ne '') { Add-BodyLine $f '' -1 } }
# 项/方法/impl 边界的“已记账 span”：孤立注释块往回收时不能跨过它。
$inSpan = New-Object 'bool[]' $lines.Count
foreach ($it in $items) { for ($k = $it.Start; $k -le $it.End; $k++) { $inSpan[$k] = $true } }
foreach ($m in $methods) { for ($k = $m.Start; $k -le $m.End; $k++) { $inSpan[$k] = $true } }
for ($k = $decideItem.Start; $k -le $decideItem.End; $k++) { $inSpan[$k] = $true }
$inSpan[$actorImpl.Line] = $true
$inSpan[$actorImpl.End] = $true
function Get-ChunkStart([string]$f, [int]$start) {
	$s = $start
	while ($s -gt 0) {
		$prev = $s - 1
		if ($owner[$prev] -ne $f) { break }
		if ($inSpan[$prev]) { break }
		$s = $prev
	}
	while ($s -lt $start -and $lines[$s].Trim() -eq '') { $s++ }
	return $s
}

# 7.1 mod.rs：banner 之后依次是 原 use 项（逐字）→ 新 mod 声明 → 子模块 re-export → 共享项 → 测试。
$useItems = @($items | Where-Object { $_.Kind -eq 'use' })
foreach ($it in $useItems) {
	for ($k = $it.Start; $k -le $it.End; $k++) { Add-BodyLine 'mod' $lines[$k] $k }
	Add-Gap 'mod'
}
Add-BodyLine 'mod' 'pub(crate) mod plan;' -1
Add-BodyLine 'mod' 'pub(crate) mod recv;' -1
Add-BodyLine 'mod' 'pub(crate) mod registry;' -1
Add-BodyLine 'mod' 'pub(crate) mod send;' -1
Add-BodyLine 'mod' 'pub(crate) mod state;' -1
Add-Gap 'mod'
Add-BodyLine 'mod' 'pub(crate) use plan::*;' -1
Add-BodyLine 'mod' 'pub(crate) use recv::*;' -1
Add-BodyLine 'mod' 'pub(crate) use send::*;' -1
Add-Gap 'mod'

# 7.2 mod.rs 的共享项（按原顺序，含测试模块）。
foreach ($it in @($items | Where-Object { (Get-Target "$($_.Kind)|$($_.Name)") -eq 'mod' -and $_.Kind -ne 'use' -and -not ($_.Kind -eq 'impl' -and $_.Name -eq 'SessionActor') })) {
	$chunkStart = Get-ChunkStart 'mod' $it.Start
	for ($k = $chunkStart; $k -le $it.End; $k++) { Add-BodyLine 'mod' ($(if ($relax.ContainsKey($k)) { $relax[$k] } else { $lines[$k] })) $k }
	Add-Gap 'mod'
}
# `impl SessionActor` 里若没有留在 mod.rs 的方法（阶段 A 全部搬走），则 impl 收尾 `}` 也不生成。

# 7.3 三个子文件：banner + use + 普通项（原顺序）+ impl SessionActor 方法。
foreach ($f in @('plan', 'recv', 'send')) {
	if ($f -eq 'plan') {
		Add-BodyLine $f '/// 流级自适应（`StreamAdapt`）：控制器输入/结论的唯一决策入口。' -1
		Add-BodyLine $f '///' -1
		Add-BodyLine $f '/// 与连接级 `ConnBackoff`（`session/dial_policy.rs`）语义不同：本类型只决定' -1
		Add-BodyLine $f '/// “一条传输开几条子流、何时上探/回退”，不参与拨号退避。' -1
		Add-BodyLine $f 'pub(crate) struct StreamAdapt;' -1
		Add-Gap $f
		Add-BodyLine $f 'impl StreamAdapt {' -1
		for ($k = $decideItem.Start; $k -le $decideItem.End; $k++) {
			$text = $lines[$k]
			if ($k -eq $decideItem.Line) { $text = $text -replace 'StreamAdapt::decide', 'decide' }
			Add-BodyLine $f $text $k
		}
		Add-BodyLine $f '}' -1
		Add-Gap $f
	}
	foreach ($it in @($items | Where-Object { (Get-Target "$($_.Kind)|$($_.Name)") -eq $f })) {
		$chunkStart = Get-ChunkStart $f $it.Start
		for ($k = $chunkStart; $k -le $it.End; $k++) { Add-BodyLine $f ($(if ($relax.ContainsKey($k)) { $relax[$k] } else { $lines[$k] })) $k }
		Add-Gap $f
	}
	$fMethods = @($methods | Where-Object { (Get-Target "method|$($_.Name)") -eq $f })
	if ($fMethods.Count -gt 0) {
		Add-BodyLine $f 'impl SessionActor {' -1
		foreach ($m in $fMethods) {
			$chunkStart = Get-ChunkStart $f $m.Start
			for ($k = $chunkStart; $k -le $m.End; $k++) { Add-BodyLine $f ($(if ($relax.ContainsKey($k)) { $relax[$k] } else { $lines[$k] })) $k }
			Add-Gap $f
		}
		if ($body[$f][$body[$f].Count - 1] -eq '') { $body[$f].RemoveAt($body[$f].Count - 1); $origin[$f].RemoveAt($origin[$f].Count - 1) }
		Add-BodyLine $f '}' -1
		Add-Gap $f
	}
	if ($body[$f].Count -gt 0 -and $body[$f][$body[$f].Count - 1] -eq '') { $body[$f].RemoveAt($body[$f].Count - 1); $origin[$f].RemoveAt($origin[$f].Count - 1) }
}

foreach ($f in $Files) {
	$sb = [System.Text.StringBuilder]::new()
	foreach ($l in $banner[$f]) { [void]$sb.Append($l).Append("`n") }
	[void]$sb.Append("`n")
	if ($f -ne 'mod') {
		[void]$sb.Append("use super::*;`n")
		[void]$sb.Append("use crate::session::imports::*;`n`n")
	}
	foreach ($l in $body[$f]) { [void]$sb.Append($l).Append("`n") }
	[System.IO.File]::WriteAllText($targetPath[$f], $sb.ToString(), $utf8)
}

# --- 8. 自检：每个原始行恰好被搬走一次 ------------------------------------------
$seen = New-Object 'int[]' $lines.Count
foreach ($f in $Files) { foreach ($src in $origin[$f]) { if ($src -ge 0) { $seen[$src]++ } } }

$allowedMissing = @()
for ($k = 0; $k -lt $headerEnd; $k++) { $allowedMissing += $k }
foreach ($it in $declMods) { $allowedMissing += @($it.Start..$it.End) }
$allowedMissing += $actorImpl.Line
$allowedMissing += $actorImpl.End
$missing = @(); $dup = @()
for ($k = 0; $k -lt $lines.Count; $k++) {
	if ($seen[$k] -gt 1) { $dup += ($k + 1) }
	if ($seen[$k] -eq 0 -and $allowedMissing -contains $k) { continue }
	if ($seen[$k] -eq 0 -and $lines[$k].Trim() -eq '') { continue }
	if ($seen[$k] -eq 0) { $missing += ($k + 1) }
}
if ($missing.Count -gt 0) { throw "有 $($missing.Count) 行没被搬走: $($missing -join ',')" }
if ($dup.Count -gt 0) { throw "有 $($dup.Count) 行被搬了两次: $($dup -join ',')" }

Write-Output '[split-transfer] 完成：'
foreach ($f in $Files) {
	$p = $targetPath[$f]
	$n = (([System.IO.File]::ReadAllText($p)) -split "`n").Count
	Write-Output ("  {0,-46} {1,5} 行" -f $p.Replace("$repoRoot/", '').Replace('\', '/'), $n)
}
