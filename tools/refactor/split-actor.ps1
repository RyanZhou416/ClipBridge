#!/usr/bin/env pwsh
<#
.SYNOPSIS
    把 cb_core/src/session/actor.rs 机械拆成 session/{actor,handshake,meta}.rs + 填充 session/transfer/mod.rs
    （纯移动，零语义变更；t18 / §4.4.10 会话骨架）。

.DESCRIPTION
    只按「顶层项 / `impl SessionActor` 方法块 / `mod xxx_tests`」的边界整段搬动：
      - actor.rs       主循环、命令分发、状态迁移、心跳与超时；
      - handshake.rs   Hello / OPAQUE / TOFU / 预认证预算（PreAuthDeadline）；
      - meta.rs        元数据收发、ItemDelete、上游 meta 限额校验；
      - transfer/      C1 传输执行体整体搬入（t20 再细拆 state/plan/recv/send/registry）。

    跨文件名字解析用「导入再导出」：
      actor.rs 顶部的 use 全部改成 `pub(crate) use`，兄弟模块用 `use super::actor::*;`
      复用同一批导入；actor.rs 再用 `use super::{handshake,meta,transfer}::*;` 拉回
      搬走的本地项。这样既不改任何 use 的内容，也不需要逐个文件重算导入表。
      搬走的项一律放宽到 `pub(super)`（`session` 模块内可见），字段同理。

    -Outline : 只打印解析结果（顶层项/方法/归属），不写文件。
    -Check   : 只做自检（行覆盖唯一性、可见性扫描），不写文件。
    默认     : 写文件。

.NOTES
    只为 t18 服务；产物可用 git diff 复查（拆分前后行多重集合一致）。
#>
param(
	[switch]$Outline,
	[switch]$CheckOnly,
	[switch]$DepthDump,
	# 输出目录（默认写回 cb_core/src/session/）。用 `-OutDir $env:TEMP/actor-split`
	# 可以只生成"拆分基线"用于和当前工作树对拍（证明后续语义改动只有有意的那几处）。
	[string]$OutDir = '',
	# 源文件（默认 cb_core/src/session/actor.rs）。可从 `git show HEAD:...` 导出后指过来。
	[string]$SourcePath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$actorPath = if ($SourcePath -ne '') { $SourcePath } else { Join-Path $repoRoot 'cb_core/src/session/actor.rs' }
if (-not (Test-Path -LiteralPath $actorPath)) {
	throw "找不到源文件: $actorPath"
}

# ---------------------------------------------------------------------------
# 1. 词法扫描：只需要「每行行首的花括号深度」（字符串/注释里的花括号不计）。
# ---------------------------------------------------------------------------
$text = [System.IO.File]::ReadAllText($actorPath)
$rawLines = $text -split "`n"
$lines = [System.Collections.Generic.List[string]]::new()
foreach ($l in $rawLines) { $lines.Add($l) }
if ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq '') { $lines.RemoveAt($lines.Count - 1) }

$depthAtStart = New-Object 'int[]' $lines.Count
$depthAtEnd = New-Object 'int[]' $lines.Count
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
	$depthAtEnd[$li] = $depth
}

if ($DepthDump) {
	for ($i = 0; $i -lt $depthAtStart.Count; $i++) {
		if ($depthAtStart[$i] -lt 0) { Write-Output ("first negative at line {0}" -f ($i + 1)); break }
	}
	Write-Output ("last depth={0}" -f $depthAtStart[$depthAtStart.Count - 1])
	return
}

# ---------------------------------------------------------------------------
# 2. 顶层项（depth 0）。doc/属性前缀归入同一项。
# ---------------------------------------------------------------------------
function Get-PrefixStart([int]$idx) {
	$start = $idx
	$probe = $idx - 1
	while ($probe -ge 0) {
		if ($depthAtStart[$probe] -ne 0) { break }
		$t = $lines[$probe].TrimStart()
		if ($t -eq '' -or $t -eq '}') { break }
		if ($t.StartsWith('///') -or $t.StartsWith('//!') -or $t.StartsWith('//') -or
			$t.StartsWith('#[') -or $t.StartsWith('/**') -or $t.StartsWith('*') -or $t.StartsWith('*/')) {
			$start = $probe
			$probe--
			continue
		}
		break
	}
	return $start
}

$itemStartRegex = '^(pub |pub\(crate\) |pub\(super\) )?(async )?(unsafe )?(const )?(fn |struct |enum |union |impl |mod |trait |type |const |static |use |macro_rules! )'
$items = [System.Collections.Generic.List[object]]::new()

for ($li = 0; $li -lt $lines.Count; $li++) {
	if ($depthAtStart[$li] -ne 0) { continue }
	$trim = $lines[$li]
	if ($trim -notmatch $itemStartRegex) { continue }
	$start = Get-PrefixStart $li
	$sig = $trim.Trim()
	$kind = 'other'
	$visPrefix = '(pub(\(\w+\))? +)?(default +)?(async +)?(unsafe +)?(const +)?(extern +"[\w-]+" +)?'
	foreach ($k in @('impl', 'mod', 'struct', 'enum', 'trait', 'fn', 'const', 'static', 'type', 'use', 'macro_rules!')) {
		if ($sig -match "^$visPrefix$([regex]::Escape($k))[ !{<(]") { $kind = $k; break }
	}
	$name = $sig
	if ($kind -eq 'impl') {
		$name = (($sig -replace '^impl ', '') -replace ' \{$', '' -replace '<.*>$', '').Trim()
	} elseif ($kind -eq 'mod') {
		$name = (($sig -replace '^(pub(\(\w+\))? )?mod ', '') -replace ' \{$', '').Trim()
	} elseif ($kind -eq 'fn') {
		$name = ($sig -replace "^$visPrefix", '')
		$name = ($name -replace '^fn ', '') -replace '[(<].*$', ''
		$name = $name.Trim()
	} elseif ($kind -eq 'use') {
		$name = 'use'
	} else {
		$name = ($sig -replace '^(pub(\(\w+\))? )?(union |struct|enum|trait|type|const|static) ', '')
		$name = ($name -replace '[\s{<(=;:].*$', '').Trim()
	}
	# 语句型项（use/type/const/static，不含 `const fn`）以 `;` 结束；块型项在「行末深度回到 0
	# 且以 `}` 收尾」的行结束。
	$end = -1
	if ($kind -in @('use', 'type', 'const', 'static', 'struct', 'enum')) {
		# 语句型项（`use`/`type`/`const`/`static`/元组或单元结构体）以 `;` 收尾；
		# 具名字段结构体/枚举以 `}` 收尾。两者都在「行末深度回到 0」的那一行结束。
		$probe = $li
		while ($probe -lt $lines.Count) {
			$t = $lines[$probe].TrimEnd()
			if ($depthAtEnd[$probe] -eq 0 -and ($t.EndsWith(';') -or $t.EndsWith('}'))) { $end = $probe; break }
			$probe++
		}
		if ($end -lt 0) { throw "语句型项未闭合: 第 $($li + 1) 行" }
	} else {
		$probe = $li
		while ($probe -lt $lines.Count) {
			if ($depthAtEnd[$probe] -eq 0 -and $lines[$probe].TrimEnd().EndsWith('}')) { $end = $probe; break }
			$probe++
		}
		if ($end -lt 0) { throw "块型项未闭合: 第 $($li + 1) 行" }
		# 去掉项尾的空行（空行归属下一个项/文件分隔）。
		while ($end -gt $li -and $lines[$end].Trim() -eq '') { $end-- }
	}
	$items.Add([pscustomobject]@{ Kind = $kind; Name = $name; Sig = $sig; Start = $start; End = $end; Line = $li })
	$li = $end
}

# ---------------------------------------------------------------------------
# 3. `impl SessionActor {` 的成员方法。
# ---------------------------------------------------------------------------
if ($env:SPLIT_ACTOR_DEBUG) {
	foreach ($it in $items) { Write-Output ("DBG {0,5}-{1,-5} {2} | {3}" -f ($it.Start + 1), ($it.End + 1), $it.Kind, $it.Name) }
}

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
			$t = $lines[$probe]
			$tt = $t.TrimStart()
			if ($depthAtStart[$probe] -ne 1) { break }
			if ($tt -eq '' -or $tt -eq '}') { break }
			if ($tt.StartsWith('///') -or $tt.StartsWith('//') -or $tt.StartsWith('#[') -or
				$tt.StartsWith('/**') -or $tt.StartsWith('*') -or $tt.StartsWith('*/')) {
				$start = $probe
				$probe--
				continue
			}
			break
		}
		# 方法结束：行首深度回到 1 且该行是 `\t}`
		$end = -1
		$probe = $li
		while ($probe -lt $actorImpl.End) {
			$probe++
			if ($probe -ge $actorImpl.End) { break }
			if ($depthAtStart[$probe] -eq 2 -and $lines[$probe].TrimEnd() -eq "`t}") { $end = $probe; break }
		}
		if ($end -lt 0) { throw "解析方法结束失败: 第 $($li + 1) 行 $($lines[$li].Trim())" }
		$sig = $lines[$li].Trim()
		$vis = 'private'
		if ($sig.StartsWith('pub fn ') -or $sig.StartsWith('pub async fn ')) { $vis = 'pub' }
		elseif ($sig.StartsWith('pub(crate)')) { $vis = 'pub(crate)' }
		elseif ($sig.StartsWith('pub(super)')) { $vis = 'pub(super)' }
		$name = ($sig -replace '^(pub(\(\w+\))? )?(async )?(const )?fn ', '') -replace '[(<].*$', ''
		$methods.Add([pscustomobject]@{ Name = $name; Sig = $sig; Vis = $vis; Start = $start; End = $end; Line = $li })
		$li = $end + 1
		continue
	}
	$li++
}

if ($Outline) {
	Write-Output ("actor.rs 共 {0} 行；顶层项 {1}；impl SessionActor 行 {2}..{3}；方法 {4}" -f `
			$lines.Count, $items.Count, ($actorImpl.Start + 1), ($actorImpl.End + 1), $methods.Count)
	Write-Output '--- 顶层项 ---'
	foreach ($it in $items) {
		Write-Output ("{0,5}-{1,-5} {2,-12} {3}" -f ($it.Start + 1), ($it.End + 1), $it.Kind, $it.Name)
	}
	Write-Output '--- impl SessionActor 方法 ---'
	foreach ($m in $methods) {
		Write-Output ("{0,5}-{1,-5} {2,-10} {3,-44} ({4} 行)" -f ($m.Start + 1), ($m.End + 1), $m.Vis, $m.Name, ($m.End - $m.Start + 1))
	}
	return
}

# ---------------------------------------------------------------------------
# 4. 归属表（owner 分工）。未列出的项/方法默认留在 actor.rs。
#
# 原则：
#   - actor.rs         主循环、命令分发、状态迁移、心跳/超时、终态守卫；
#   - handshake.rs     Hello / OPAQUE / TOFU / 预认证预算（PreAuthDeadline）；
#   - meta.rs          元数据与条目删除的限额/授权判定、元数据事件；
#   - transfer/        C1 传输执行体（t20 再细拆 state/plan/recv/send/registry）。
# ---------------------------------------------------------------------------
$Assign = @{}

function Set-Assign([string]$target, [string[]]$keys) {
	foreach ($k in $keys) {
		if ($Assign.ContainsKey($k)) { throw "归属重复: $k" }
		$Assign[$k] = $target
	}
}

Set-Assign 'handshake' @(
	'fn|opaque_encode', 'fn|opaque_decode',
	'const|DEFAULT_HANDSHAKE_TIMEOUT', 'const|HANDSHAKE_TIMEOUT_ENV',
	'const|HANDSHAKE_TIMEOUT_MIN_SECS', 'const|HANDSHAKE_TIMEOUT_MAX_SECS',
	'fn|resolve_handshake_timeout', 'fn|handshake_timeout_from_env',
	'enum|PreAuthDeadline', 'fn|pre_auth_deadline_decision',
	'fn|ctrl_is_pre_auth_allowed', 'fn|ctrl_msg_kind',
	'fn|ensure_handshake_step', 'fn|ensure_auth_ok_after_opaque',
	'fn|validate_hello_ack_device',
	'struct|PeerIdentity', 'impl|PeerIdentity',
	'fn|finish_client_auth_ok', 'fn|tofu_check_and_pin',
	'mod|opaque_wire_tests', 'mod|auth_gate_tests',
	'method|peer_fingerprint', 'method|start_handshake',
	'method|start_opaque_login', 'method|handle_opaque_response',
	'method|handle_opaque_start', 'method|handle_opaque_finish',
	'method|perform_tofu_check_async', 'method|transition_to_online'
)

Set-Assign 'meta' @(
	'fn|item_meta_rejected_event', 'fn|kind_from_mime', 'fn|hard_cap_bytes',
	'fn|item_delete_owner_allowed', 'enum|ItemDeleteDecision',
	'mod|inbound_meta_limit_tests',
	'method|load_peer_rule', 'method|outbound_share_allowed',
	'method|inbound_accept_allowed', 'method|inbound_item_kind',
	'method|emit_item_meta_rejected'
)

Set-Assign 'transfer' @(
	'const|MAX_CONCURRENT_RECEIVERS', 'const|MAX_INFLIGHT_BYTES_PER_RECEIVER',
	'const|UPLOAD_CHUNK_BYTES', 'const|MAX_PENDING_BYTES_PER_RECEIVER',
	'const|RECEIVER_IDLE_TIMEOUT_MS', 'const|PAYLOAD_HEADER_TIMEOUT',
	'const|PAYLOAD_REGISTRATION_GRACE_MS', 'const|CONTENT_END_WITHOUT_PAYLOAD_GRACE_MS',
	'const|MAX_PENDING_PAYLOAD_STREAMS', 'const|MAX_PAYLOAD_HEADER_READERS',
	'const|CANCELLED_PAYLOAD_TTL_MS', 'const|MAX_CANCELLED_PAYLOADS',
	'const|CONTENT_END_TIMEOUT', 'const|FINALIZE_PLACEHOLDER_GRACE_MS',
	'const|MAX_CONCURRENT_SENDERS', 'const|MAX_PAYLOAD_STREAMS_PER_TRANSFER',
	'const|MAX_PAYLOAD_STREAMS_PER_SESSION',
	'const|LAN_RTT_THRESHOLD', 'const|LAN_PROBE_SLICE_MAX_BYTES',
	'const|LAN_PROBE_SLICE_MIN_BYTES', 'const|PROBE_MIN_REMAINING_BYTES',
	'const|STREAM_PROBE_GAIN_THRESHOLD', 'const|STREAM_LOSS_BACKOFF_RATE',
	'const|STREAM_SRTT_BACKOFF_RATIO', 'const|STREAM_PROBE_MIN_INTERVAL',
	'const|STREAM_PROBE_MAX_INTERVAL', 'const|MAX_RANGE_STREAM_RETRIES',
	'const|CHUNK_SEND_TIMEOUT_STEP_MS', 'const|CHUNK_SEND_TIMEOUT_STEP_BYTES',
	'const|CHUNK_SEND_TIMEOUT_CAP',
	'fn|chunk_send_timeout', 'fn|resolve_outbound_content_path',
	'fn|receiver_slot_available', 'fn|sender_slot_available',
	'fn|sender_admission', 'fn|receiver_idle_expired',
	'fn|plan_ranges', 'fn|initial_range_plan', 'fn|validate_range_plan',
	'fn|decide_stream_count', 'fn|stream_probe_interval',
	'fn|route_range_header', 'fn|content_end_route', 'fn|route_payload_stream',
	'fn|content_begin_admission', 'fn|load_content_begin_facts',
	'fn|commit_integrity_gate', 'fn|mark_item_content_cached',
	'fn|chunk_overrun', 'fn|finalize_receiver', 'fn|read_payload_header',
	'fn|write_payload_header', 'fn|spawn_payload_accept_loop',
	'fn|send_payload_range', 'fn|rollback_sent_bytes', 'fn|drive_payload_plan',
	'fn|receive_payload_stream', 'fn|sha256_file_hex',
	'struct|StreamControllerInput', 'enum|StreamDecisionReason',
	'struct|StreamControllerDecision',
	'enum|RangeSlotState', 'struct|RangeSlot', 'impl|RangeSlot',
	'struct|ReceiverRanges', 'impl|ReceiverRanges',
	'enum|RangeRoute', 'enum|ContentEndRoute', 'enum|PayloadRoute',
	'struct|PayloadStats', 'impl|PayloadStats',
	'struct|PendingPayload', 'struct|PayloadOpened', 'enum|PayloadEvent',
	'struct|ContentBeginFacts', 'struct|ContentBeginFileFacts',
	'enum|ReceiverState', 'enum|UploadMsg', 'struct|SenderState',
	'enum|ReceiverTaskMsg', 'struct|FinalizeOutcome', 'struct|ReceiverInbox',
	'impl|ReceiverInbox',
	'enum|PushOutcome', 'struct|ReceiverDone',
	'enum|RangeSendError', 'impl|RangeSendError',
	'struct|PayloadPlanJob',
	'struct|TempFileGuard', 'impl|Drop for TempFileGuard',
	'struct|TaskAbortGuard', 'impl|Drop for TaskAbortGuard',
	'mod|transfer_guard_tests', 'mod|sender_auth_hardening_tests',
	'method|handle_content_begin', 'method|drop_pending_payload',
	'method|validate_payload_header', 'method|attach_payload',
	'method|handle_payload_opened', 'method|handle_payload_event',
	'method|take_receiving', 'method|abort_receiver',
	'method|record_cancelled_payload', 'method|sweep_idle_receivers',
	'method|handle_content_end', 'method|begin_finalize',
	'method|handle_receiver_done', 'method|handle_content_cancel',
	'method|emit_transfer_failed', 'method|handle_content_get',
	'method|start_pull_request', 'method|handle_local_cancel'
)

# 留在 actor.rs 的白名单（显式列出，便于复核"主循环与状态迁移"到底剩了什么）。
$StayInActor = @(
	'struct|SessionActor', 'impl|SessionActor',
	'const|HEARTBEAT_INTERVAL', 'const|HEARTBEAT_TIMEOUT',
	'struct|TerminatedGuard', 'impl|TerminatedGuard',
	'impl|Drop for TerminatedGuard',
	'method|spawn', 'method|spawn_with_sink', 'method|run_actor',
	'method|update_state', 'method|publish_remote_id',
	'method|set_peer_data_ports', 'method|send_ctrl', 'method|handle_frame',
	'method|require_online', 'method|handle_control_msg',
	'method|tick_heartbeat'
)
foreach ($k in $StayInActor) { $Assign[$k] = 'actor' }

# 校验：归属表里的每个 key 都必须真的存在（改名/删代码时脚本先炸，不要静默漏搬）。
$known = @{}
foreach ($it in $items) { if ($it.Kind -ne 'use') { $known["$($it.Kind)|$($it.Name)"] = $true } }
foreach ($m in $methods) { $known["method|$($m.Name)"] = $true }
foreach ($k in $Assign.Keys) {
	if (-not $known.ContainsKey($k)) { throw "归属表里的 key 在 actor.rs 中不存在: $k" }
}
# 反向校验：除 `use` 外，每一项/每个方法都必须显式归属（留在 actor.rs 也要写进 $StayInActor），
# 否则"漏搬"会静默留在 actor.rs —— 这类错误靠肉眼 review 很容易放过。
$unassigned = @()
foreach ($k in $known.Keys) { if (-not $Assign.ContainsKey($k)) { $unassigned += $k } }
if ($unassigned.Count -gt 0) {
	$unassigned = @($unassigned | Sort-Object)
	throw "以下项/方法没有归属（请写进归属表或 `$StayInActor`）：`n  $($unassigned -join "`n  ")"
}

function Get-Target([string]$key) {
	if ($Assign.ContainsKey($key)) { return $Assign[$key] }
	return 'actor'
}

# ---------------------------------------------------------------------------
# 5. 逐行归属（每个原始行恰好属于一个目标文件）。
# ---------------------------------------------------------------------------
$Files = @('imports', 'actor', 'handshake', 'meta', 'transfer')
$owner = New-Object 'string[]' $lines.Count
function Set-Owner([int]$from, [int]$to, [string]$target) {
	for ($k = $from; $k -le $to; $k++) {
		if ($owner[$k]) { throw "行归属重叠: 第 $($k + 1) 行已属于 $($owner[$k])，又归 $target" }
		$owner[$k] = $target
	}
}

foreach ($it in $items) { if ($it.Kind -eq 'use') { Set-Owner $it.Start $it.End 'imports' } }
foreach ($m in $methods) { Set-Owner $m.Start $m.End (Get-Target "method|$($m.Name)") }
# `impl SessionActor {` 的 header 与收尾 `}` 是唯一「有意重生成」的两行（归 actor.rs 记账）。
Set-Owner $actorImpl.Line $actorImpl.Line 'actor'
Set-Owner $actorImpl.End $actorImpl.End 'actor'
foreach ($it in $items) {
	if ($it.Kind -eq 'use') { continue }
	if ($it.Kind -eq 'impl' -and $it.Name -eq 'SessionActor') { continue }
	Set-Owner $it.Start $it.End (Get-Target "$($it.Kind)|$($it.Name)")
}
# 剩余空行/分隔行归给「后面第一个有归属的行」；末尾的归前一个。
# 文件头（第一个有归属的行之前）属于原文件的 banner，归 actor.rs（新文件各自写新 banner）。
$firstOwned = 0
while ($firstOwned -lt $lines.Count -and -not $owner[$firstOwned]) { $owner[$firstOwned] = 'actor'; $firstOwned++ }
for ($k = $firstOwned; $k -lt $lines.Count; $k++) {
	if ($owner[$k]) { continue }
	if ($lines[$k].Trim() -ne '' -and -not $lines[$k].TrimStart().StartsWith('//')) {
		throw "无法归属的非空行: 第 $($k + 1) 行 [$($lines[$k])]"
	}
	$next = ''
	for ($j = $k + 1; $j -lt $lines.Count; $j++) { if ($owner[$j]) { $next = $owner[$j]; break } }
	if (-not $next) {
		for ($j = $k - 1; $j -ge 0; $j--) { if ($owner[$j]) { $next = $owner[$j]; break } }
	}
	$owner[$k] = $next
}
for ($k = 0; $k -lt $lines.Count; $k++) { if (-not $owner[$k]) { throw "行未归属: 第 $($k + 1) 行" } }

Write-Output ("[split-actor] 行归属完成：{0} 行" -f $lines.Count)
foreach ($f in $Files) {
	$n = 0
	for ($k = 0; $k -lt $owner.Count; $k++) { if ($owner[$k] -eq $f) { $n++ } }
	Write-Output ("  {0,-9} {1} 行" -f $f, $n)
}

if ($CheckOnly) {
	if ($env:SPLIT_ACTOR_PROBE) {
		foreach ($n in ($env:SPLIT_ACTOR_PROBE -split ',')) {
			$idx = [int]$n - 1
			Write-Output ("probe {0}: owner={1} text=[{2}]" -f $n, $owner[$idx], $lines[$idx])
		}
	}
	return
}

# ---------------------------------------------------------------------------
# 6. 可见性放宽（拆分后跨文件访问所需，全部只放到 pub(crate)）。
#    - 搬走的顶层项：private → pub(crate)（`pub` 保持不变，例如 `pub struct SessionActor`）；
#    - 具名字段结构体：字段 private → pub(crate)（隐含字段私有性不随类型可见性放宽）；
#    - 元组结构体：首字段 private → pub(crate)（`TaskAbortGuard(..)` 在 actor.rs 里被构造）；
#    - impl SessionActor 的方法：private → pub(crate)。
# ---------------------------------------------------------------------------
$relax = @{}   # 行号(0-based) -> 新文本
function Add-Relax([int]$idx, [string]$text) {
	if ($relax.ContainsKey($idx)) { throw "重复放宽同一行: 第 $($idx + 1) 行" }
	$relax[$idx] = $text
}
function Get-RelaxedHeader([string]$text) {
	if ($text -match '^pub(\(|\s)') { return $null }
	return "pub(crate) $text"
}

$itemKindsRelax = @('fn', 'const', 'static', 'struct', 'enum', 'trait', 'type', 'union')
foreach ($it in $items) {
	if ($it.Kind -eq 'use') { continue }
	if ($it.Kind -notin $itemKindsRelax) { continue }
	$new = Get-RelaxedHeader $lines[$it.Line]
	if ($null -ne $new) { Add-Relax $it.Line $new }
}
foreach ($m in $methods) {
	$raw = $lines[$m.Line]
	if ($raw -match '^\tpub(\(|\s)') { continue }
	if ($raw -notmatch '^\t(async |const )?fn ') { throw "方法签名行不符合预期: 第 $($m.Line + 1) 行 [$raw]" }
	Add-Relax $m.Line ($raw -replace '^\t', "`tpub(crate) ")
}

# 其它类型自己的 inherent impl（`impl PeerIdentity`、`impl ReceiverInbox`…）里的方法同样放宽：
# 搬开后这些方法会被兄弟模块（含被搬走的测试模块）调用。trait impl（`impl Drop for …`）
# 里的方法不能加可见性限定，跳过。
foreach ($it in $items) {
	if ($it.Kind -ne 'impl') { continue }
	if ($it.Name -eq 'SessionActor') { continue }
	if ($it.Name -match ' for ') { continue }
	for ($k = $it.Line + 1; $k -le $it.End; $k++) {
		if ($depthAtStart[$k] -ne 1) { continue }
		$raw = $lines[$k]
		if ($raw -notmatch '^\t(async |const )?fn ') { continue }
		if ($raw -match '^\tpub(\(|\s)') { continue }
		Add-Relax $k ($raw -replace '^\t', "`tpub(crate) ")
	}
}

# 结构体字段放宽（只处理具名字段；元组/单元结构体单独处理）。
foreach ($it in $items) {
	if ($it.Kind -ne 'struct') { continue }
	$sig = $lines[$it.Line].Trim()
	# 元组结构体：首字段放宽（actor.rs 里 `TaskAbortGuard(..)` 是构造表达式）。
	# 注意用**放宽后**的头部文本匹配：原文件里这一类是 private `struct X(..)`，
	# 头部放宽后已变成 `pub(crate) struct X(..)`（早期版本漏了这个前缀，导致
	# `E0423: cannot initialize a tuple struct which contains private fields`）。
	$relaxedSig = if ($relax.ContainsKey($it.Line)) { $relax[$it.Line].Trim() } else { $sig }
	if ($relaxedSig -match '^pub(\(crate\) )?struct \w+\((.+)\);$') {
		if ($relaxedSig -notmatch '^pub(\(crate\) )?struct \w+\(pub\(') {
			$varName = ($relaxedSig -replace '^pub(\(crate\) )?struct (\w+)\(.*$', '$2')
			$body = ($relaxedSig -replace '^pub(\(crate\) )?struct \w+\(', '') -replace '\);$', ''
			$head = if ($relax.ContainsKey($it.Line)) { 'pub(crate) struct ' } else { 'struct ' }
			# 头部放宽（若已有）与本处是**同一行**：直接覆盖，不算重复。
			$relax[$it.Line] = "${head}${varName}(pub(crate) ${body});"
		}
		continue
	}
	if (-not $sig.EndsWith('{')) { continue }
	for ($k = $it.Line + 1; $k -lt $it.End; $k++) {
		if ($depthAtStart[$k] -ne 1) { continue }
		$raw = $lines[$k]
		$t = $raw.TrimStart()
		if ($t.StartsWith('//') -or $t.StartsWith('#[') -or $t -eq '') { continue }
		if ($t -match '^pub(\(|\s)') { continue }
		if ($t -notmatch '^[A-Za-z_]\w*\s*:') { continue }
		Add-Relax $k ($raw -replace '^(\t+)', '$1pub(crate) ')
	}
}

# ---------------------------------------------------------------------------
# 7. 组装四个文件 + imports.rs。
# ---------------------------------------------------------------------------
$srcDir = if ($OutDir -ne '') { $OutDir } else { Join-Path $repoRoot 'cb_core/src/session' }
if (-not (Test-Path -LiteralPath $srcDir)) { New-Item -ItemType Directory -Path $srcDir | Out-Null }
if (-not (Test-Path -LiteralPath (Join-Path $srcDir 'transfer'))) {
	New-Item -ItemType Directory -Path (Join-Path $srcDir 'transfer') | Out-Null
}
$utf8 = [System.Text.UTF8Encoding]::new($false)

$targetPath = @{
	imports   = Join-Path $srcDir 'imports.rs'
	actor     = Join-Path $srcDir 'actor.rs'
	handshake = Join-Path $srcDir 'handshake.rs'
	meta      = Join-Path $srcDir 'meta.rs'
	transfer  = Join-Path $srcDir 'transfer/mod.rs'
}

$banner = @{
	imports   = @(
		'// cb_core/src/session/imports.rs',
		'//',
		'// t18 机械拆分：原 `session/actor.rs` 顶部的全部 `use` 语句**原样搬来**，只加了',
		'// `pub(crate)`（纯移动，零行为变更）。拆开后的四个兄弟模块统一 `use super::imports::*;`',
		'// 复用同一批导入，这样拆分不需要逐个文件重算导入表，也不会出现"漏导入"。',
		'//',
		'// 注意：本文件只有 re-export，没有任何逻辑；新增导入请只加在这里。'
	)
	actor     = @(
		'// cb_core/src/session/actor.rs',
		'//',
		'// t18 机械拆分（纯移动，零行为变更）：原 7868 行的单体 `actor.rs` 按 §4.4.10 会话骨架拆成',
		'//   - `actor.rs`     主循环、命令分发、状态迁移、心跳/超时、终态守卫（本文件）；',
		'//   - `handshake.rs` Hello / OPAQUE / TOFU / 预认证预算；',
		'//   - `meta.rs`      元数据与条目删除的限额/授权判定、元数据事件；',
		'//   - `transfer/`    C1 传输执行体（t20 再细拆 state/plan/recv/send/registry）。',
		'//',
		'// 为了跨文件访问，原先的私有项/字段/方法统一放宽到 `pub(crate)`（不扩大 crate 外的公开面）。'
	)
	handshake = @(
		'// cb_core/src/session/handshake.rs',
		'//',
		'// t18 机械拆分（纯移动，零行为变更）：本文件从原 `session/actor.rs` 搬来握手相关实现 ——',
		'// Hello/HelloAck 校验、OPAQUE 登录/响应/确认、TOFU 指纹固定，以及 §4.4.10 的',
		'// **预认证预算**（`PreAuthDeadline`：PreAuth → Authenticating 共享同一个 deadline，',
		'// PAKE 排队时间也计入）。主循环与状态迁移在 `actor.rs`。'
	)
	meta      = @(
		'// cb_core/src/session/meta.rs',
		'//',
		'// t18 机械拆分（纯移动，零行为变更）：本文件从原 `session/actor.rs` 搬来元数据相关实现 ——',
		'// 元数据事件（`ITEM_META_REJECTED`）、入站 meta 限额校验、peer 策略读取与授权判定、',
		'// `ItemDelete` 的属主判定。主循环与状态迁移在 `actor.rs`。'
	)
	transfer  = @(
		'// cb_core/src/session/transfer/mod.rs',
		'//',
		'// t18 机械拆分（纯移动，零行为变更）：本文件从原 `session/actor.rs` 搬来**全部** C1 传输',
		'// 执行体（区间规划、流控决策、payload 收发、sender/receiver 状态机、完整性闸门）。',
		'//',
		'// 目标结构（§4.3.1 / §4.4.10）是 mod.rs + state.rs + plan.rs + recv.rs + send.rs + registry.rs，',
		'// 且 `finish_transfer` 为唯一出口；t18 只做"整块搬家"，细分由 t20 在这个目录内继续。',
		'// `session.rs` 已声明 `mod transfer;`。'
	)
}

$body = @{}      # file -> List[string]（不含 banner/imports）
$origin = @{}    # file -> List[int]（对应原始行号，-1 = 生成行）
foreach ($f in $Files) { $body[$f] = [System.Collections.Generic.List[string]]::new(); $origin[$f] = [System.Collections.Generic.List[int]]::new() }

function Add-BodyLine([string]$f, [string]$text, [int]$src) {
	$body[$f].Add($text)
	$origin[$f].Add($src)
}
function Add-SourceRun([string]$f, [int]$from, [int]$to) {
	for ($k = $from; $k -le $to; $k++) {
		$text = if ($relax.ContainsKey($k)) { $relax[$k] } else { $lines[$k] }
		Add-BodyLine $f $text $k
	}
}
function Add-Gap([string]$f) {
	$last = $body[$f].Count - 1
	if ($last -ge 0 -and $body[$f][$last] -ne '') { Add-BodyLine $f '' -1 }
}

# 7.1 imports.rs：全部 use 语句（加 pub(crate)）。
foreach ($it in $items) {
	if ($it.Kind -ne 'use') { continue }
	for ($k = $it.Start; $k -le $it.End; $k++) {
		$text = $lines[$k]
		if ($k -eq $it.Line) {
			if ($text -notmatch '^use ') { throw "use 语句首行格式异常: 第 $($k + 1) 行 [$text]" }
			$text = "pub(crate) $text"
		}
		Add-BodyLine 'imports' $text $k
	}
	Add-Gap 'imports'
}

# 7.2 其余文件：普通项（按原顺序）→ impl SessionActor → 内联测试模块。
#     每段都把「紧邻、且同属本文件」的孤立注释块（如两段 const 之间的整块说明）
#     一并带走，保证纯移动不丢注释。
$inSpan = New-Object 'bool[]' $lines.Count
foreach ($it in $items) {
	if ($it.Kind -eq 'impl' -and $it.Name -eq 'SessionActor') { continue } # 成员方法单独按方法 span 记账
	for ($k = $it.Start; $k -le $it.End; $k++) { $inSpan[$k] = $true }
}
foreach ($m in $methods) { for ($k = $m.Start; $k -le $m.End; $k++) { $inSpan[$k] = $true } }
# impl 的 header 与收尾 `}` 由各文件重新生成，标记为 span 以便往回聚合注释块时停下。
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
	# 段首的空行交给 Add-Gap 统一生成，避免出现连续两行空行。
	while ($s -lt $start -and $lines[$s].Trim() -eq '') { $s++ }
	return $s
}

foreach ($f in @('actor', 'handshake', 'meta', 'transfer')) {
	$fItems = @($items | Where-Object { $_.Kind -ne 'use' -and -not ($_.Kind -eq 'impl' -and $_.Name -eq 'SessionActor') -and (Get-Target "$($_.Kind)|$($_.Name)") -eq $f })
	$fMethods = @($methods | Where-Object { (Get-Target "method|$($_.Name)") -eq $f })
	$normalItems = @($fItems | Where-Object { $_.Kind -ne 'mod' })
	$testItems = @($fItems | Where-Object { $_.Kind -eq 'mod' })

	foreach ($it in $normalItems) {
		Add-SourceRun $f (Get-ChunkStart $f $it.Start) $it.End
		Add-Gap $f
	}
	if ($fMethods.Count -gt 0) {
		Add-BodyLine $f 'impl SessionActor {' -1
		foreach ($m in $fMethods) {
			# 方法之间属于本文件的孤立注释块也一起带走（原文件里通常没有）。
			Add-SourceRun $f (Get-ChunkStart $f $m.Start) $m.End
			Add-Gap $f
		}
		if ($body[$f][$body[$f].Count - 1] -eq '') { $body[$f].RemoveAt($body[$f].Count - 1); $origin[$f].RemoveAt($origin[$f].Count - 1) }
		Add-BodyLine $f '}' -1
		Add-Gap $f
	}
	foreach ($it in $testItems) {
		Add-SourceRun $f (Get-ChunkStart $f $it.Start) $it.End
		Add-Gap $f
	}
	if ($body[$f].Count -gt 0 -and $body[$f][$body[$f].Count - 1] -eq '') {
		$body[$f].RemoveAt($body[$f].Count - 1)
		$origin[$f].RemoveAt($origin[$f].Count - 1)
	}
}

# ---------------------------------------------------------------------------
# 8. 跨模块导入：谁定义了哪些名字 + 每个文件用到别的模块的哪些名字。
#    （只做机械包含检查；只用于"能不能解析"，不改变任何行为。）
# ---------------------------------------------------------------------------
$definedIn = @{}   # name -> file
foreach ($it in $items) {
	if ($it.Kind -in @('use', 'mod', 'impl', 'other')) { continue }
	$definedIn[$it.Name] = (Get-Target "$($it.Kind)|$($it.Name)")
}

# 测试模块占据的行区间（用于区分 `#[cfg(test)]` 才需要的导入）。
$testRanges = @{}
foreach ($f in $Files) { $testRanges[$f] = @() }
foreach ($it in $items) {
	if ($it.Kind -ne 'mod') { continue }
	$f = Get-Target "mod|$($it.Name)"
	$testRanges[$f] += , @($it.Start, $it.End)
}

$importLines = @{}   # file -> string[]
foreach ($f in @('actor', 'handshake', 'meta', 'transfer')) {
	$normalUsed = @{}
	$testUsed = @{}
	for ($i = 0; $i -lt $body[$f].Count; $i++) {
		$text = $body[$f][$i]
		$t = $text.TrimStart()
		if ($t.StartsWith('//')) { continue }
		$src = $origin[$f][$i]
		$inTest = $false
		if ($src -ge 0) {
			foreach ($r in $testRanges[$f]) { if ($src -ge $r[0] -and $src -le $r[1]) { $inTest = $true; break } }
		}
		foreach ($name in $definedIn.Keys) {
			if ($definedIn[$name] -eq $f) { continue }
			if ($text -notmatch ('\b' + [regex]::Escape($name) + '\b')) { continue }
			if ($inTest) { $testUsed[$name] = $true } else { $normalUsed[$name] = $true }
		}
	}
	$out = [System.Collections.Generic.List[string]]::new()
	foreach ($src in @('imports', 'actor', 'handshake', 'meta', 'transfer')) {
		if ($src -eq $f) { continue }
		$normal = @($normalUsed.Keys | Where-Object { $definedIn[$_] -eq $src } | Sort-Object)
		$testOnly = @($testUsed.Keys | Where-Object { $definedIn[$_] -eq $src -and -not $normalUsed.ContainsKey($_) } | Sort-Object)
		if ($normal.Count -gt 0) {
			$out.Add("pub(crate) use super::$src::{$(($normal) -join ', ')};")
		}
		if ($testOnly.Count -gt 0) {
			$out.Add('#[cfg(test)]')
			$out.Add("pub(crate) use super::$src::{$(($testOnly) -join ', ')};")
		}
	}
	$importLines[$f] = $out.ToArray()
}

# ---------------------------------------------------------------------------
# 9. 写文件。
# ---------------------------------------------------------------------------
foreach ($f in $Files) {
	$sb = [System.Text.StringBuilder]::new()
	foreach ($l in $banner[$f]) { [void]$sb.Append($l).Append("`n") }
	[void]$sb.Append("`n")
	if ($f -eq 'imports') {
		foreach ($l in $body[$f]) { [void]$sb.Append($l).Append("`n") }
	}
	else {
		[void]$sb.Append("use super::imports::*;`n`n")
		if ($importLines[$f].Count -gt 0) {
			foreach ($l in $importLines[$f]) { [void]$sb.Append($l).Append("`n") }
			[void]$sb.Append("`n")
		}
		foreach ($l in $body[$f]) { [void]$sb.Append($l).Append("`n") }
	}
	[System.IO.File]::WriteAllText($targetPath[$f], $sb.ToString(), $utf8)
}

# ---------------------------------------------------------------------------
# 10. 自检：每个原始行恰好被搬走一次（纯移动的可机械判定条件）。
# ---------------------------------------------------------------------------
$seen = New-Object 'int[]' $lines.Count
foreach ($f in $Files) {
	foreach ($src in $origin[$f]) { if ($src -ge 0) { $seen[$src]++ } }
}
# 有意不搬的三行：原文件头注释（新文件各有新 banner）、`impl SessionActor {` 与它的收尾 `}`。
$allowedMissing = @(0, $actorImpl.Line, $actorImpl.End)
$missing = @(); $dup = @()
for ($k = 0; $k -lt $lines.Count; $k++) {
	if ($seen[$k] -gt 1) { $dup += ($k + 1) }
	if ($seen[$k] -eq 0 -and $allowedMissing -contains $k) { continue }
	if ($seen[$k] -eq 0 -and $lines[$k].Trim() -eq '') { continue } # 分隔空行由 Add-Gap 重新生成
	if ($seen[$k] -eq 0) { $missing += ($k + 1) }
}
if ($missing.Count -gt 0) { throw "有 $($missing.Count) 行没被搬走: $($missing -join ',')" }
if ($dup.Count -gt 0) { throw "有 $($dup.Count) 行被搬了两次: $($dup -join ',')" }

Write-Output '[split-actor] 完成：'
foreach ($f in $Files) {
	$p = $targetPath[$f]
	$n = (([System.IO.File]::ReadAllText($p)) -split "`n").Count
	Write-Output ("  {0,-42} {1,5} 行" -f $p.Replace("$repoRoot/", '').Replace('\', '/'), $n)
}


