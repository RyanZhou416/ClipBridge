#!/usr/bin/env pwsh
<#
.SYNOPSIS
    把 cb_core/src/store.rs 机械拆成 store/{mod,schema,items,history,cache,peers,reader,wal,gc}.rs（纯移动，零行为变更）。

.DESCRIPTION
    规则（与 t16 契约一致）：
      - 只搬代码 + 最小可见性调整（子模块内的 `impl Store` 私有方法 → `pub(super)`），
        SQL 文本 / DDL / 事务边界 / 错误文案 / 常量值**逐字不动**。
      - 每个子文件只写一行 `use super::*;`：父模块（store/mod.rs）的私有 use 绑定对子模块可见，
        因此 Connection/params/Path 等 import 不需要重复，也不会产生 unused_imports。
      - `mod.rs` 只放：Store 结构、共享 DTO、共享只读查询自由函数、`open`、re-export。
      - `store.rs` 里的 `mod schema_tests` 按被测主语拆到各文件的 `#[cfg(test)] mod tests`；
        跨模块共用的测试辅助函数收敛到 `mod.rs` 的 `#[cfg(test)] mod test_util`。
      - 既有的断言、`#[test]` 集合、测试用例名一律不变（脚本会打印 before/after 函数清单）。

    -Outline : 只解析并打印归属/行数/函数清单，不写任何文件。
    -Apply   : 生成 store/ 下 9 个文件，删除 cb_core/src/store.rs，并写出前后函数清单证据文件。

.NOTES
    t16 专用。生成结果可随时用 git 复查；脚本本身不跑任何构建/测试。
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
$srcPath = Join-Path $repoRoot 'cb_core/src/store.rs'
$outDir = Join-Path $repoRoot 'cb_core/src/store'
$reviewMode = ($OutDirectory -ne '')
if ($reviewMode) { $outDir = $OutDirectory }
if (-not (Test-Path -LiteralPath $srcPath)) { throw "找不到源文件: $srcPath" }
if ($Apply -and (Test-Path -LiteralPath $outDir)) {
	$existing = @(Get-ChildItem -LiteralPath $outDir -Filter '*.rs' -ErrorAction SilentlyContinue)
	if ($existing.Count -gt 0) { throw "目标目录已有 .rs 文件，拒绝覆盖: $outDir" }
}

# ---------------------------------------------------------------------------
# 1. 读入并按 LF 切行（仓库 newline_style=Unix）；同时计算每行行首的花括号深度与词法状态。
#    词法扫描只关心「字符串/注释里的花括号不算」与「行尾是否仍在字符串里」。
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
$state = 'code' # code | line_comment | block_comment | string | raw | char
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
	$stateAtEnd[$li] = $state
}

if ($depth -ne 0) { throw "花括号不平衡：文件结束时 depth=$depth（词法扫描失败，停止）" }

# ---------------------------------------------------------------------------
# 2. 顶层构造（depth 0）定位：use 块 → 头；其余每个构造含其紧邻的文档注释/属性前缀。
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
	# 其余 depth 0 行（如 `];`、单独 `}`）忽略
}
if ($pendingStart -ge 0) { throw "第 $($pendingStart + 1) 行的属性/文档注释悬空（解析失败）" }

for ($k = 0; $k -lt $constructs.Count; $k++) {
	if ($k + 1 -lt $constructs.Count) { $end = $constructs[$k + 1].Start - 1 } else { $end = $lineCount - 1 }
	while ($end -gt $constructs[$k].Header -and $lines[$end].Trim() -eq '') { $end-- }
	$constructs[$k] | Add-Member -NotePropertyName End -NotePropertyValue $end
}

function Get-ConstructName([string]$t) {
	if ($t -match '^impl\b') { return (($t -replace '\s*\{\s*$', '').Trim()) }
	if ($t -match '^(?:pub(?:\([a-z]+\))?\s+)?(?:const|static|type|fn|struct|enum|union|trait|mod)\s+([A-Za-z_][A-Za-z0-9_]*)') { return $Matches[1] }
	throw "无法从构造头解析名字: $t"
}
foreach ($c in $constructs) { $c | Add-Member -NotePropertyName Name -NotePropertyValue (Get-ConstructName $c.HeaderText) }

# ---------------------------------------------------------------------------
# 3. 内部条目解析：`impl X { ... }` 的方法、`mod schema_tests { ... }` 的测试/辅助项。
# ---------------------------------------------------------------------------
function Get-BraceItemRange {
	param($Lines, $DepthAtStart, $StateAtEnd, [int]$HeaderIndex, [int]$EndIndex, [int]$ItemDepth)
	# 返回条目 Start/End（0-based，含文档/属性前缀）；条目收尾行是本层缩进的 `}`。
	$items = [System.Collections.Generic.List[object]]::new()
	$li = $HeaderIndex + 1
	while ($li -lt $EndIndex) {
		$itemStartPattern = '^' + ("`t" * $ItemDepth) + '(?:pub(?:\([a-z]+\))? )?(?:async )?(?:fn |const |static |type |struct |enum |union |mod )'
		if ($DepthAtStart[$li] -eq $ItemDepth -and $Lines[$li] -match $itemStartPattern) {
			$start = $li
			$probe = $li - 1
			while ($probe -gt $HeaderIndex) {
				$trim = $Lines[$probe].Trim()
				if ($DepthAtStart[$probe] -ne $ItemDepth) { break }
				if ($trim -eq '}') { break }
				if ($trim -eq '') { $probe--; continue }
				if ($trim.StartsWith('///') -or $trim.StartsWith('//!') -or $trim.StartsWith('//') -or $trim.StartsWith('#[') -or $trim.StartsWith('/**') -or $trim.StartsWith('*')) {
					$start = $probe
					$probe--
					continue
				}
				break
			}
			$sigLine = $Lines[$li].Trim()
			$end = -1
			$probe = $li
			if ($sigLine -match '^(?:pub(?:\([a-z]+\))?\s+)?(?:const|static|type)\s') {
				# 无花括号的条目（const/static/type）：收到「行尾已回到代码态且以 ; 结束」的行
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
			if ($end -lt 0) { throw "解析条目结束失败（第 $($li + 1) 行）: $($Lines[$li].Trim())" }
			$isTest = $false
			for ($a = $start; $a -lt $li; $a++) { if ($Lines[$a].Trim() -match '^#\[(tokio::)?test') { $isTest = $true } }
			$kind = 'fn'
			if ($sigLine -match '^(?:pub(?:\([a-z]+\))?\s+)?const\s') { $kind = 'const' }
			if ($sigLine -notmatch '^(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?(?:fn|const|static|type|struct|enum|union|mod)\s+([A-Za-z_][A-Za-z0-9_]*)') {
				throw "无法解析条目名（第 $($li + 1) 行）: $sigLine"
			}
			$name = $Matches[1]
			$items.Add([pscustomobject]@{ Name = $name; Start = $start; End = $end; FnLine = $li; IsTest = $isTest; Kind = $kind })
			$li = $end + 1
			continue
		}
		$li++
	}
	return , $items
}

# --- impl Store：按方法切分 ---
$implStore = $constructs | Where-Object { $_.HeaderText -eq 'impl Store {' }
if ($null -eq $implStore) { throw '找不到顶层 `impl Store {`' }
$storeMethods = Get-BraceItemRange -Lines $lines -DepthAtStart $depthAtStart -StateAtEnd $stateAtEnd -HeaderIndex $implStore.Header -EndIndex $implStore.End -ItemDepth 1
if ($storeMethods.Count -eq 0) { throw 'impl Store 内没有解析到方法' }
foreach ($m in $storeMethods) { $m | Add-Member -NotePropertyName File -NotePropertyValue $null }

# --- mod schema_tests：测试函数 + 测试辅助 ---
$testMod = $constructs | Where-Object { $_.Name -eq 'schema_tests' }
if ($null -eq $testMod) { throw '找不到 `mod schema_tests`' }
$testItems = Get-BraceItemRange -Lines $lines -DepthAtStart $depthAtStart -StateAtEnd $stateAtEnd -HeaderIndex $testMod.Header -EndIndex $testMod.End -ItemDepth 1
foreach ($t in $testItems) { $t | Add-Member -NotePropertyName File -NotePropertyValue $null }

# --- 3b. 构造内部覆盖自检：impl Store / mod schema_tests 的每一行必须落在某个条目或界限行上。
#         没有这一条，「上一构造的尾部注释块」会被静默吞掉（本次就抓到过）。
function Assert-InnerCoverage($construct, $items, $Lines, [string]$label) {
	$covered = New-Object 'bool[]' ($construct.End - $construct.Start + 1)
	foreach ($it in $items) { for ($k = $it.Start; $k -le $it.End; $k++) { $covered[$k - $construct.Start] = $true } }
	$firstStart = ($items | Measure-Object -Property Start -Minimum).Minimum
	for ($k = $construct.Start; $k -le $construct.End; $k++) {
		if ($covered[$k - $construct.Start]) { continue }
		if ($k -lt $firstStart) { continue } # 构造的属性/文档前缀、头行与模块级 use 前置
		$trim = $Lines[$k].Trim()
		if ($trim -eq '') { continue }
		if ($k -eq $construct.End -and $trim -eq '}') { continue }
		throw "$label 第 $($k + 1) 行不属于任何条目（疑似丢行）: $trim"
	}
}
Assert-InnerCoverage $implStore $storeMethods $lines 'impl Store'
Assert-InnerCoverage $testMod $testItems $lines 'mod schema_tests'

# ---------------------------------------------------------------------------
# 4. 归属表（改这里就能调平衡；未登记的构造/方法/测试一律报错，保证零丢失）。
# ---------------------------------------------------------------------------
$ImplStoreFile = @{}
function Assign-Method([string]$file, [string[]]$names) {
	foreach ($n in $names) {
		if ($ImplStoreFile.ContainsKey($n)) { throw "方法重复归属: $n" }
		$ImplStoreFile[$n] = $file
	}
}
Assign-Method 'schema' @(
	'init_pragmas', 'ensure_schema', 'rebuild_schema', 'migration_from', 'migration_chain_available',
	'apply_migrations', 'convert_auto_vacuum_after_migration', 'schema_ready', 'schema_core_ready'
)
Assign-Method 'mod' @('open', 'row_to_item_meta')
Assign-Method 'items' @(
	'kind_to_str', 'get_item_meta_by_id', 'insert_remote_item',
	'get_item_owner', 'get_item_sha256', 'get_item_mime', 'get_file_meta'
)
Assign-Method 'history' @(
	'insert_meta_and_history', 'history_count_for_account', 'list_history_metas', 'list_history_metas_paged',
	'soft_delete_history_keep_latest', 'soft_delete_item', 'history_total_count_for_account', 'activity_buckets'
)
Assign-Method 'cache' @(
	'mark_cache_missing', 'mark_all_cache_missing', 'mark_cache_present', 'mark_cache_present_with_durability',
	'mark_cache_durable', 'get_cache_durable', 'select_durability_pending', 'sync_candidates_for_cache_sha',
	'touch_cache', 'get_cache_present', 'cache_row_count_for_sha', 'sum_present_bytes',
	'list_present_cache_rows', 'list_present_cache_hashes', 'select_lru_present'
)
Assign-Method 'peers' @(
	'get_peer_fingerprint', 'save_peer_fingerprint', 'delete_peer_fingerprint',
	'get_or_create_peer_rule', 'upsert_peer_rule', 'get_peer_rule', 'list_peer_rules'
)
Assign-Method 'gc' @(
	'purge_history_oldest_excess', 'purge_history_beyond_retention',
	'clear_core_db', 'compact_orphan_items', 'compact_unreferenced_cache_rows', 'incremental_vacuum',
	'list_referenced_content_hashes', 'has_other_live_content_reference'
)

$TopFile = @{
	# Store 结构与共享 DTO/常量留在 mod.rs
	'Store'                                     = 'mod'
	'CacheRow'                                  = 'mod'
	'ActivityBucket'                            = 'mod'
	'PeerRule'                                  = 'mod'
	'DEFAULT_HISTORY_RETENTION_ROWS_PER_ACCOUNT' = 'mod'
	'HISTORY_RETENTION_ENV'                     = 'mod'
	# 入站 ItemMeta 逻辑上限（落库前校验，api/session 都以 crate::store:: 引用，留在 mod.rs）
	'MAX_ITEM_META_ID_BYTES'                    = 'mod'
	'MAX_ITEM_META_FILES'                       = 'mod'
	'MAX_ITEM_META_REL_NAME_BYTES'              = 'mod'
	'MAX_ITEM_META_PREVIEW_BYTES'               = 'mod'
	'MAX_ITEM_META_TOTAL_BYTES'                 = 'mod'
	'MetaLimitKind'                             = 'mod'
	'impl MetaLimitKind'                        = 'mod'
	'MetaLimitViolation'                        = 'mod'
	'is_safe_meta_id'                           = 'mod'
	'preview_serialized_len'                    = 'mod'
	'meta_logical_size'                         = 'mod'
	'validate_inbound_item_meta'                = 'mod'
	# 共享只读查询自由函数（Store 方法 + StoreReader 方法都调用，留在 mod.rs 供子模块 glob 使用）
	'query_item_owner'                          = 'mod'
	'query_item_mime'                           = 'mod'
	'query_peer_rule'                           = 'mod'
	'query_item_meta_by_id'                     = 'mod'
	'query_list_history_metas'                  = 'mod'
	'query_list_history_metas_paged'            = 'mod'
	'query_sum_present_bytes'                   = 'mod'
	'query_list_present_cache_rows'             = 'mod'
	'query_activity_buckets'                    = 'mod'
	# schema.rs
	'SCHEMA_VERSION'                            = 'schema'
	'DROP_OWNED_TABLES_DDL'                     = 'schema'
	'SCHEMA_DDL'                                = 'schema'
	'MigrationStep'                             = 'schema'
	'Migration'                                 = 'schema'
	'MIGRATIONS'                                = 'schema'
	'migrate_v3_to_v4'                          = 'schema'
	'migrate_v4_to_v5'                          = 'schema'
	'test_hooks'                                = 'schema'
	# reader.rs / wal.rs
	'READ_POOL_SIZE'                            = 'reader'
	'StoreReader'                               = 'reader'
	'impl StoreReader'                          = 'reader'
	'ReadConnGuard'                             = 'reader'
	"impl ReadConnGuard<'_>"                    = 'reader'
	"impl Drop for ReadConnGuard<'_>"          = 'reader'
	'open_read_only_connection'                 = 'reader'
	'WAL_MAINTENANCE_JOURNAL_SIZE_LIMIT'        = 'wal'
	'WAL_AUTOCHECKPOINT_PAGES'                  = 'wal'
	'WAL_MAINTENANCE_BUSY_TIMEOUT_MS'           = 'wal'
	'WAL_TRUNCATE_BUSY_TIMEOUT_MS'              = 'wal'
	'WAL_RESTART_BUSY_TIMEOUT_MS'               = 'wal'
	'CheckpointOutcome'                         = 'wal'
	'WalMaintainer'                             = 'wal'
	'impl WalMaintainer'                        = 'wal'
	'wal_size_bytes'                            = 'wal'
}

$TestFile = @{
	# 迁移/PRAGMA/结构指纹 —— schema.rs
	'v4_db_migrates_to_v5_sets_auto_vacuum_and_preserves_all_rows' = 'schema'
	'fresh_db_is_v5_with_all_tables_and_indices_and_auto_vacuum' = 'schema'
	'v3_db_migrates_to_v5_and_preserves_all_rows' = 'schema'
	'failed_migration_returns_err_and_leaves_db_at_previous_version' = 'schema'
	'newer_schema_version_is_rejected_without_data_loss' = 'schema'
	'target_version_fingerprint_mismatch_rebuilds' = 'schema'
	'init_pragmas_are_applied' = 'schema'
	'fresh_db_is_stamped_and_reopened_without_rebuild' = 'schema'
	'legacy_v2_without_files_json_is_rebuilt' = 'schema'
	'expires_column_is_gone_and_intermediate_v2_is_rebuilt' = 'schema'
	'kind_check_and_history_cascade_are_enforced' = 'schema'
	'missing_durable_column_forces_rebuild' = 'schema'
	'user_version' = 'schema'
	'item_columns' = 'schema'
	'index_exists' = 'schema'
	'V3_SCHEMA_DDL' = 'schema'
	'create_v3_db' = 'schema'
	'create_v4_db' = 'schema'
	# 条目/元数据上限 —— items.rs
	'insert_remote_item_strips_peer_supplied_local_path' = 'items'
	'referenced_hashes_include_cache_items_and_file_blobs' = 'items'
	'other_live_content_reference_respects_soft_delete' = 'items'
	'inbound_meta_limits_accept_boundaries_and_reject_oversize' = 'items'
	'inbound_meta_id_whitelist_rejects_control_and_path_chars' = 'items'
	'inbound_meta_preview_serialized_size_boundary' = 'items'
	'inbound_meta_total_size_cap_rejects_oversize_aggregate' = 'items'
	'insert_remote_item_rejects_oversize_meta' = 'items'
	'limit_meta' = 'items'
	'limit_file' = 'items'
	# 缓存状态机 —— cache.rs
	'durable_defaults_to_one_and_sweep_lists_only_pending_rows' = 'cache'
	# 保留/回收 —— gc.rs
	'history_retention_purges_oldest_rows_and_keeps_newest' = 'gc'
	'compaction_deletes_only_unreferenced_items_and_cache_rows' = 'gc'
	'compaction_respects_per_call_row_bounds' = 'gc'
	'incremental_vacuum_reclaims_freelist_pages_after_deletes' = 'gc'
	'insert_cache_row' = 'gc'
	'cache_row_exists' = 'gc'
	'insert_orphan_item' = 'gc'
	'file_list_meta' = 'gc'
	# 只读池 —— reader.rs
	'read_pool_matches_store_query_results' = 'reader'
	'read_pool_is_bounded_and_does_not_leak_connections' = 'reader'
	'read_pool_connections_are_query_only' = 'reader'
	'read_pool_readers_see_consistent_snapshots_while_writes_proceed' = 'reader'
	'read_pool_matches_informational_lookups' = 'reader'
	# WAL 维护 —— wal.rs
	'wal_maintainer_passive_checkpoint_backfills_frames_but_does_not_shrink_wal' = 'wal'
	'wal_maintainer_restart_then_next_commit_truncates_wal_to_journal_limit' = 'wal'
	'wal_maintainer_uses_independent_connection_and_keeps_autocheckpoint_off' = 'wal'
	# 跨模块共用的测试辅助 → test_util（mod.rs 内）
	'test_item_meta' = 'test_util'
	'count_rows' = 'test_util'
}

# --- 校验：所有构造/方法/测试都必须有归属 ---
foreach ($c in $constructs) {
	if ($c.Name -eq 'impl Store' -or $c.Name -eq 'schema_tests') { continue }
	if (-not $TopFile.ContainsKey($c.Name)) {
		throw "顶层构造未登记归属：$($c.Name)（第 $($c.Start + 1) 行）——先在 `$TopFile 里登记"
	}
	$c | Add-Member -NotePropertyName File -NotePropertyValue $TopFile[$c.Name]
}
foreach ($m in $storeMethods) {
	if (-not $ImplStoreFile.ContainsKey($m.Name)) { throw "impl Store 方法未登记归属：$($m.Name)（第 $($m.FnLine + 1) 行）" }
	$m.File = $ImplStoreFile[$m.Name]
}
foreach ($t in $testItems) {
	if (-not $TestFile.ContainsKey($t.Name)) { throw "schema_tests 条目未登记归属：$($t.Name)（第 $($t.FnLine + 1) 行）" }
	$t.File = $TestFile[$t.Name]
}
$extra = @($ImplStoreFile.Keys | Where-Object { -not ($storeMethods | Where-Object { $_.Name -eq $_ }) }) # 占位，真正校验在下面
foreach ($n in $ImplStoreFile.Keys) {
	if (-not ($storeMethods | Where-Object { $_.Name -eq $n })) { throw "归属表里的方法在 impl Store 中不存在：$n" }
}
foreach ($n in $TestFile.Keys) {
	if (-not ($testItems | Where-Object { $_.Name -eq $n })) { throw "归属表里的条目在 mod schema_tests 中不存在：$n" }
}

# ---------------------------------------------------------------------------
# 5. 行覆盖自检：除空行外，每一行都必须有归属（防止静默丢代码）。
# ---------------------------------------------------------------------------
$claimed = New-Object 'bool[]' $lineCount
foreach ($i in $headerUseIndices) { $claimed[$i] = $true }
foreach ($c in $constructs) {
	# 构造整体先标记，再把 impl Store / schema_tests 的「可搬移行」交给内部条目
	for ($i = $c.Start; $i -le $c.End; $i++) { $claimed[$i] = $true }
}
$unclaimed = @()
for ($i = 0; $i -lt $lineCount; $i++) {
	if ($claimed[$i]) { continue }
	if ($lines[$i].Trim() -eq '') { continue }
	$unclaimed += ($i + 1)
}
if ($unclaimed.Count -gt 0) { throw "以下行没有归属（疑似丢代码）：$($unclaimed -join ', ')" }

# ---------------------------------------------------------------------------
# 6. 生成文件内容
# ---------------------------------------------------------------------------
$FileOrder = @('mod', 'schema', 'items', 'history', 'cache', 'peers', 'reader', 'wal', 'gc')
$FileTitle = @{
	mod     = 'cb_core/src/store/mod.rs'
	schema  = 'cb_core/src/store/schema.rs'
	items   = 'cb_core/src/store/items.rs'
	history = 'cb_core/src/store/history.rs'
	cache   = 'cb_core/src/store/cache.rs'
	peers   = 'cb_core/src/store/peers.rs'
	reader  = 'cb_core/src/store/reader.rs'
	wal     = 'cb_core/src/store/wal.rs'
	gc      = 'cb_core/src/store/gc.rs'
}
$FilePurpose = @{
	schema  = 'schema 版本、DDL、迁移链与 PRAGMA 调优。'
	items   = 'items / history 行映射、入库（含入站元数据落库前校验）。'
	history = '历史查询与软删除。'
	cache   = 'content_cache 状态机（present/durable/访问时间/LRU）。'
	peers   = 'trusted_peers 指纹与 peer_rules 共享策略。'
	reader  = '只读查询连接池与查询自由函数。'
	wal     = 'WAL 维护线程（checkpoint 策略）。'
	gc      = '保留期裁剪、孤儿/未引用行回收、增量 vacuum。'
}

function Get-Block([int]$start, [int]$end, $Lines) { return ($Lines[$start..$end] -join "`n") }

# 收集每个文件的块（按源码顺序）
$blocks = @{}
foreach ($f in $FileOrder) { $blocks[$f] = [System.Collections.Generic.List[object]]::new() }
$implHeaderLine = $lines[$implStore.Header]

# 6.1 头部 import 重新分配：拆分后 mod.rs 不能再 import 只有子模块才用的名字
#     （否则 mod.rs 触发 unused_imports，clippy -D warnings 会红）。
#     源文件的 use 行必须与预期集合一致；不一致就报错，避免静默丢/加 import。
$srcUseLines = @($headerUseIndices | ForEach-Object { $lines[$_].TrimEnd() })
$expectedUseLines = @(
	'use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};',
	'use std::collections::HashSet;',
	'use std::fs;',
	'use std::path::{Path, PathBuf};',
	'use std::sync::atomic::{AtomicUsize, Ordering};',
	'use std::sync::{Condvar, Mutex};',
	'use std::time::Duration;',
	'use crate::model::{FileMeta, ItemKind, ItemMeta, ItemPreview};'
)
$srcSorted = ($srcUseLines | Sort-Object) -join "`n"
$expSorted = ($expectedUseLines | Sort-Object) -join "`n"
if ($srcSorted -ne $expSorted) { throw "store.rs 顶部 use 块与脚本预期不一致（源文件已漂移）：`n$srcSorted" }
$headerBlock = @(
	'use rusqlite::{params, Connection, OptionalExtension, Row};',
	'use std::fs;',
	'use std::path::{Path, PathBuf};',
	'',
	'use crate::model::{FileMeta, ItemKind, ItemMeta, ItemPreview};'
) -join "`n"

# 子模块各自需要的 import（在 `use super::*;` 之后单独成组，避免 rustfmt 重排歧义）
$ExtraImports = @{
	schema = @('use rusqlite::Transaction;')
	reader = @('use std::sync::atomic::{AtomicUsize, Ordering};', 'use std::sync::{Condvar, Mutex};')
	wal    = @('use std::sync::Mutex;', 'use std::time::Duration;')
	gc     = @('use std::collections::HashSet;')
}

# 6.2 impl Store 的方法块
foreach ($f in $FileOrder) {
	if ($f -eq 'mod') { continue }
	$ms = @($storeMethods | Where-Object { $_.File -eq $f } | Sort-Object Start)
	if ($ms.Count -eq 0) { continue }
	$parts = [System.Collections.Generic.List[string]]::new()
	foreach ($m in $ms) {
		$chunk = Get-Block $m.Start $m.End $lines
		# 子模块内的私有方法提升为 pub(super)：只加可见性关键字，签名其余字符不动
		$chunk = $chunk -replace "(?m)^`tfn ", "`tpub(super) fn "
		$parts.Add($chunk)
	}
	$blocks[$f].Add(($implHeaderLine + "`n" + ($parts -join "`n`n") + "`n}"))
}
$msMod = @($storeMethods | Where-Object { $_.File -eq 'mod' } | Sort-Object Start)
$modImplParts = [System.Collections.Generic.List[string]]::new()
foreach ($m in $msMod) { $modImplParts.Add((Get-Block $m.Start $m.End $lines)) }
if ($modImplParts.Count -gt 0) { $blocks['mod'].Add(($implHeaderLine + "`n" + ($modImplParts -join "`n`n") + "`n}")) }

# 6.3 顶层构造（impl Store / schema_tests 已单独处理）
foreach ($c in $constructs | Sort-Object Start) {
	if ($c.Name -eq 'impl Store' -or $c.Name -eq 'schema_tests') { continue }
	$f = $c.File
	if ($f -eq 'mod') { $blocks['mod'].Add((Get-Block $c.Start $c.End $lines)) }
	elseif ($f -eq 'test_util') { throw "顶层构造不能归属 test_util: $($c.Name)" }
	elseif ($f -in $FileOrder) { $blocks[$f].Add((Get-Block $c.Start $c.End $lines)) }
	else { throw "未知归属: $f" }
}

# 6.4 测试块（test_util 是 mod.rs 内的辅助模块，其余就近放进各文件的 mod tests）
foreach ($f in $FileOrder) {
	$ts = @($testItems | Where-Object { $_.File -eq $f } | Sort-Object Start)
	if ($ts.Count -eq 0) { continue }
	$parts = [System.Collections.Generic.List[string]]::new()
	foreach ($t in $ts) { $parts.Add((Get-Block $t.Start $t.End $lines)) }
	$body = $parts -join "`n`n"
	$blocks[$f].Add("#[cfg(test)]`nmod tests {`n`tuse super::*;`n`n`tuse crate::store::*;`n`n`tuse crate::store::test_util::*;`n`n" + $body + "`n}")
}

# 6.4b mod.rs 的 test_util：跨模块共用的测试辅助函数
$tu = @($testItems | Where-Object { $_.File -eq 'test_util' } | Sort-Object Start)
if ($tu.Count -gt 0) {
	$parts = [System.Collections.Generic.List[string]]::new()
	foreach ($t in $tu) { $parts.Add(((Get-Block $t.Start $t.End $lines) -replace "(?m)^`tfn ", "`tpub(super) fn ")) }
	$blocks['mod'].Add("#[cfg(test)]`npub(crate) mod test_util {`n`tuse super::*;`n`n" + ($parts -join "`n`n") + "`n}")
}

# 6.5 mod.rs：模块声明 + re-export（pub 项被搬走后必须在 mod.rs 重新导出）
$declLines = [System.Collections.Generic.List[string]]::new()
foreach ($f in @('cache', 'gc', 'history', 'items', 'peers', 'reader', 'schema', 'wal')) { $declLines.Add("mod $f;") }

$reexportLines = [System.Collections.Generic.List[string]]::new()
foreach ($c in $constructs | Sort-Object Start) {
	if ($c.Name -eq 'impl Store' -or $c.Name -eq 'schema_tests') { continue }
	if ($c.File -eq 'mod' -or $c.File -eq 'test_util') { continue }
	if ($c.HeaderText -notmatch '^pub\s') { continue }
	if ($c.Name.StartsWith('impl ')) { continue }
	$reexportLines.Add("pub use $($c.File)::$($c.Name);")
}
$reexportLines = @($reexportLines | Sort-Object)

# 注：`impl Store` 的方法不需要 re-export —— 固有方法的可见性不因 impl 所在子模块是私有而收窄，
# 由类型可达性决定（facade 模式）。跨模块调用的**私有**方法已在本脚本里统一提升为 pub(super)。

$modHeader = @(
	'// cb_core/src/store/mod.rs',
	'//',
	'// t16 机械拆分：本模块由 `store.rs` 按 §4.3.1 **纯移动**而来（零行为变更）。',
	'// 这里只放 Store 结构、共享 DTO/上限常量、共享只读查询自由函数与 re-export；',
	'// schema/items/history/cache/peers/reader/wal/gc 各管一域，测试就近放在各自文件里。'
) -join "`n"

$modExtra = [System.Collections.Generic.List[string]]::new()
$modExtra.Add(($declLines -join "`n"))
if ($reexportLines.Count -gt 0) { $modExtra.Add(($reexportLines -join "`n`n")) }

# 6.6 组装
$outputs = @{}
foreach ($f in $FileOrder) {
	$all = [System.Collections.Generic.List[string]]::new()
	if ($f -eq 'mod') {
		$all.Add($modHeader)
		$all.Add($headerBlock)
		foreach ($x in $modExtra) { $all.Add($x) }
	}
	else {
		$banner = @(
			"// $($FileTitle[$f])",
			'//',
			"// t16 机械拆分：本文件内容从 `store.rs` 按 §4.3.1 **原样搬来**（纯移动，零行为变更）。",
			"// 归属：$($FilePurpose[$f])"
		) -join "`n"
		$all.Add($banner)
		$all.Add('use super::*;')
		if ($ExtraImports.ContainsKey($f)) { foreach ($x in $ExtraImports[$f]) { $all.Add($x) } }
	}
	foreach ($b in $blocks[$f]) { $all.Add($b) }
	$outputs[$f] = ($all -join "`n`n")
}

# ---------------------------------------------------------------------------
# 7. 报告 / 写文件
# ---------------------------------------------------------------------------
# 7.0a 结构自检：每个生成文件的 `{}` 必须回到 0（字符串/注释/生命周期不计数）。
function Get-FinalDepth([string]$text) {
	$chars = $text.ToCharArray()
	$n = $chars.Count
	$depth = 0
	$state = 'code'
	$bn = 0
	$rh = 0
	for ($i = 0; $i -lt $n; $i++) {
		$c = $chars[$i]
		switch ($state) {
			'line' { if ($c -eq "`n") { $state = 'code' } }
			'block' {
				if ($c -eq '/' -and ($i + 1) -lt $n -and $chars[$i + 1] -eq '*') { $bn++; $i++; continue }
				if ($c -eq '*' -and ($i + 1) -lt $n -and $chars[$i + 1] -eq '/') { $bn--; $i++; if ($bn -le 0) { $state = 'code'; $bn = 0 }; continue }
			}
			'str' {
				if ($c -eq '\') { $i++; continue }
				if ($c -eq '"') { $state = 'code' }
			}
			'char' {
				if ($c -eq '\') { $i++; continue }
				if ($c -eq "'") { $state = 'code' }
			}
			'raw' {
				if ($c -eq '"') {
					$ok = $true
					for ($k = 1; $k -le $rh; $k++) { if (($i + $k) -ge $n -or $chars[$i + $k] -ne '#') { $ok = $false; break } }
					if ($ok) { $state = 'code'; $i += $rh; continue }
				}
			}
			default {
				if ($c -eq '/' -and ($i + 1) -lt $n -and $chars[$i + 1] -eq '/') { $state = 'line'; $i++; continue }
				if ($c -eq '/' -and ($i + 1) -lt $n -and $chars[$i + 1] -eq '*') { $state = 'block'; $bn = 1; $i++; continue }
				if ($c -eq '"') { $state = 'str'; continue }
				if ($c -eq 'r') {
					$j = $i + 1
					$h = 0
					while ($j -lt $n -and $chars[$j] -eq '#') { $h++; $j++ }
					if ($j -lt $n -and $chars[$j] -eq '"') { $state = 'raw'; $rh = $h; $i = $j; continue }
				}
				if ($c -eq "'") {
					# 生命周期（'a / '_）不是字符字面量：跳过标识符，避免误入 char 状态吞掉大括号
					if (($i + 1) -lt $n -and ([char]::IsLetterOrDigit($chars[$i + 1]) -or $chars[$i + 1] -eq '_')) {
						$j = $i + 1
						while ($j -lt $n -and ([char]::IsLetterOrDigit($chars[$j]) -or $chars[$j] -eq '_')) { $j++ }
						if ($j -lt $n -and $chars[$j] -eq "'") { $state = 'char' }
						$i = $j - 1
						continue
					}
					$state = 'char'
					continue
				}
				if ($c -eq '{') { $depth++ }
				if ($c -eq '}') { $depth-- }
			}
		}
	}
	return $depth
}
foreach ($f in $FileOrder) {
	$d = Get-FinalDepth $outputs[$f]
	if ($d -ne 0) { throw "$($FileTitle[$f]) 花括号不平衡（最终 depth=$d，切割点错位）" }
}

# 7.0 零丢失自检：每个「应搬移单元」在生成结果里至少出现一次（配合第 5 节的行覆盖断言）
$expectedNames = [System.Collections.Generic.List[string]]::new()
foreach ($m in $storeMethods) { $expectedNames.Add($m.Name) }
foreach ($c in $constructs) {
	if ($c.Name -eq 'impl Store' -or $c.Name -eq 'schema_tests') { continue }
	if ($c.Name.StartsWith('impl ')) { continue } # 其余 impl 整块搬运，内部方法不计入
	if ($c.HeaderText -match '^(?:pub(?:\([a-z]+\))?\s+)?(?:fn|const|static)\s') { $expectedNames.Add($c.Name) }
}
foreach ($t in $testItems) { $expectedNames.Add($t.Name) }

$inventoryBefore = [System.Collections.Generic.List[string]]::new()
foreach ($c in $constructs | Sort-Object Start) {
	if ($c.Name -eq 'schema_tests') { continue }
	if ($c.Name -eq 'impl Store') {
		foreach ($m in $storeMethods | Sort-Object Start) { $inventoryBefore.Add("method`t$($m.Name)`t$($m.File)") }
		continue
	}
	$inventoryBefore.Add("item`t$($c.Name)`t$($c.File)")
}
foreach ($t in $testItems | Sort-Object Start) {
	$kind = if ($t.IsTest) { 'test' } else { 'test-helper' }
	$inventoryBefore.Add("$kind`t$($t.Name)`t$($t.File)")
}
$inventoryAfter = [System.Collections.Generic.List[string]]::new()
$afterCount = @{}
foreach ($f in $FileOrder) {
	foreach ($line in ($outputs[$f] -split "`n")) {
		if ($line -match "^(?:`t)?(?:pub(?:\([a-z]+\))? )?(?:async )?(?:fn|const) ([A-Za-z_][A-Za-z0-9_]*)") {
			$nm = $Matches[1]
			$inventoryAfter.Add("fn`t$nm`t$f")
			if (-not $afterCount.ContainsKey($nm)) { $afterCount[$nm] = 0 }
			$afterCount[$nm]++
		}
	}
}
$missing = @($expectedNames | Where-Object { -not $afterCount.ContainsKey($_) })
if ($missing.Count -gt 0) { throw "生成结果缺少以下单元（零丢失自检失败）：$($missing -join ', ')" }

# 7.0b import 自检：mod.rs 保留的 import 必须在 mod.rs 体内被用到；子模块新增 import 同理。
function Test-ImportUsed([string]$body, [string]$name) {
	if (([regex]::Matches($body, "\b$([regex]::Escape($name))\b")).Count -ge 2) { return $true }
	if ($name -eq 'OptionalExtension') { return ($body -match '\.optional\(') }
	return $false
}
foreach ($n in @('params', 'Connection', 'OptionalExtension', 'Row', 'fs', 'Path', 'PathBuf', 'FileMeta', 'ItemKind', 'ItemMeta', 'ItemPreview')) {
	if (-not (Test-ImportUsed $outputs['mod'] $n)) { throw "mod.rs 的 import 未使用（会触发 unused_imports）：$n" }
}
foreach ($f in $ExtraImports.Keys) {
	foreach ($line in $ExtraImports[$f]) {
		$m = [regex]::Matches($line, '([A-Za-z_][A-Za-z0-9_]*)')
		foreach ($mm in $m) {
			$n = $mm.Groups[1].Value
			if ($n -in @('use', 'std', 'rusqlite', 'sync', 'atomic', 'time', 'collections')) { continue }
			if (-not (Test-ImportUsed $outputs[$f] $n)) { throw "$f.rs 新增 import 未使用：$n" }
		}
	}
}

"== 拆分计划（源码 $lineCount 行 / impl Store 方法 $($storeMethods.Count) / schema_tests 条目 $($testItems.Count)）=="
foreach ($f in $FileOrder) {
	$textOut = $outputs[$f]
	$n = ($textOut -split "`n").Count
	"  {0,-8} {1,5} 行  {2}" -f $f, $n, $FileTitle[$f]
}
""
"== 测试去向（用例 $((@($testItems | Where-Object IsTest)).Count) / 辅助 $((@($testItems | Where-Object { -not $_.IsTest })).Count)）=="
foreach ($f in @('schema', 'items', 'cache', 'gc', 'reader', 'wal', 'test_util')) {
	$names = @($testItems | Where-Object { $_.File -eq $f } | Sort-Object Start | ForEach-Object { $_.Name })
	if ($names.Count -eq 0) { "  {0,-10} （无）" -f $f; continue }
	"  {0,-10} {1,2} 项: {2}" -f $f, $names.Count, ($names -join ', ')
}
""
"== 顶层构造归属 =="
foreach ($c in $constructs | Sort-Object Start) {
	if ($c.Name -eq 'schema_tests') { continue }
	if ($c.Name -eq 'impl Store') { "  {0,-42} -> {1}（{2} 个方法）" -f 'impl Store', '分派', $storeMethods.Count; continue }
	"  {0,-42} -> {1}" -f $c.Name, $c.File
}
""
if ($Outline) { "（-Outline：未写任何文件）"; return }

# --- 写文件 ---
$utf8 = [System.Text.UTF8Encoding]::new($false)
New-Item -ItemType Directory -Path $outDir -Force | Out-Null
foreach ($f in $FileOrder) {
	$path = Join-Path $outDir "$f.rs"
	[System.IO.File]::WriteAllText($path, $outputs[$f] + "`n", $utf8)
}
if ($reviewMode) {
	"（审查模式 -OutDir：未删除 cb_core/src/store.rs，未写证据文件）"
	return
}
Remove-Item -LiteralPath $srcPath

$evidenceDir = Join-Path $repoRoot 'tools/refactor'
[System.IO.File]::WriteAllText((Join-Path $evidenceDir 'store-split-functions-before.txt'), (($inventoryBefore | Sort-Object) -join "`n") + "`n", $utf8)
[System.IO.File]::WriteAllText((Join-Path $evidenceDir 'store-split-functions-after.txt'), (($inventoryAfter | Sort-Object) -join "`n") + "`n", $utf8)

"已写入 cb_core/src/store/{mod,schema,items,history,cache,peers,reader,wal,gc}.rs，并删除 cb_core/src/store.rs"
"函数清单证据：tools/refactor/store-split-functions-{before,after}.txt"
