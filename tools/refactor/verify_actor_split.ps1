#!/usr/bin/env pwsh
<#
.SYNOPSIS
    独立验证 t18 的 actor.rs 拆分是「纯移动」（零行为变更）。

.DESCRIPTION
    不依赖 split-actor.ps1 的内部记账，直接对拍：
      原文件 = `git show HEAD:cb_core/src/session/actor.rs`
      新文件 = session/{actor,handshake,meta,imports}.rs + session/transfer/mod.rs

    比的是**空白分隔的 token 多重集合**（不是行）：rustfmt 会因为我加的 `pub(crate) `
    前缀把长签名折行，行级对拍会假报警；token 级对拍对折行不敏感，仍然能抓住
    "搬丢了 / 搬重了 / 改了一个字"。

    只允许三类差异，且都在比较前剔除：
      1. 可见性放宽：`pub(crate) ` token（拆分前 actor.rs 顶层/字段/方法里没有这个串）；
      2. 装配行：文件 banner、`use super::imports::*;`、生成的跨模块
         `pub(crate) use super::…::{…};`（可能折行）、`impl SessionActor {` 与它的收尾 `}`；
      3. 空行。

.NOTES
    只读校验：不写任何文件。t18 / §4.4.10。
#>
param(
	[string]$RepoRoot = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)),
	# 新文件所在目录（默认工作树）。指向 split-actor.ps1 -OutDir 生成的"拆分基线"时，
	# 验证的是**纯移动**本身；指向工作树时，差异即 t18 后续的有意语义改动。
	[string]$NewRoot = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$newFiles = @(
	'cb_core/src/session/actor.rs',
	'cb_core/src/session/handshake.rs',
	'cb_core/src/session/meta.rs',
	'cb_core/src/session/imports.rs',
	'cb_core/src/session/transfer/mod.rs'
)

$originalText = & git -C $RepoRoot show 'HEAD:cb_core/src/session/actor.rs'
if ($LASTEXITCODE -ne 0) { throw 'git show 失败：拿不到 HEAD 版本的 actor.rs' }
$originalLines = @(($originalText -join "`n") -split "`n")

function Get-Tokens([string[]]$src) {
	$kept = [System.Collections.Generic.List[string]]::new()
	$banner = 'undecided' # undecided | in | done
	$skipUse = $false
	$pendingTestAttr = $false
	for ($i = 0; $i -lt $src.Count; $i++) {
		$line = $src[$i].TrimEnd("`r")
		$t = $line.Trim()

		# 1) 文件 banner：只吃开头那段 `// cb_core/src/session/...` 注释。
		if ($banner -eq 'undecided') {
			if ($t -eq '') { continue }
			if ($t -match '^// cb_core/src/session/') { $banner = 'in'; continue }
			$banner = 'done'
		}
		elseif ($banner -eq 'in') {
			if ($t -eq '') { $banner = 'done' }
			continue
		}

		# 2) 生成的跨模块 use（可能折行，吃到 `;` 结束）。
		if ($skipUse) {
			if ($t.EndsWith(';')) { $skipUse = $false }
			continue
		}
		if ($t -match '^pub\(crate\) use super::\w+::') {
			$skipUse = -not $t.EndsWith(';')
			continue
		}
		if ($t -match '^use super::imports::\*;$') { continue }

		# 3) 为生成的 use 加上的 `#[cfg(test)]`（它下一行才是那条 use，那条会被上面吃掉）。
		if ($t -eq '#[cfg(test)]') {
			$j = $i + 1
			while ($j -lt $src.Count -and $src[$j].Trim() -eq '') { $j++ }
			if ($j -lt $src.Count -and $src[$j].Trim() -match '^pub\(crate\) use super::\w+::') { continue }
			$kept.Add($line)
			continue
		}

		# 4) impl 包装（各文件重新生成）。
		if ($t -eq 'impl SessionActor {') { continue }
		if ($t -eq '}') { continue }

		if ($t -eq '') { continue }
		$kept.Add($line)
	}
	# 5) 词法归一化：剥掉放宽用的 `pub(crate) `（行首与元组字段里都有），再把标点两侧
	#    补空格（等价于"按 token 比"，对 rustfmt 折行/合并不敏感），最后按空白切分。
	$tokens = [System.Collections.Generic.List[string]]::new()
	foreach ($l in $kept) {
		$norm = $l -replace 'pub\(crate\) ', ''
		$norm = $norm -replace '([^A-Za-z0-9_])', ' $1 '
		foreach ($tok in ($norm -split '\s+')) {
			if ($tok -eq '') { continue }
			$tokens.Add($tok)
		}
	}
	# 6) 尾逗号归一化：rustfmt 在折行时会补 `, )` / `, }` / `, ]` 的尾逗号（纯格式，无语义）。
	$out = [System.Collections.Generic.List[string]]::new()
	for ($i = 0; $i -lt $tokens.Count; $i++) {
		if ($tokens[$i] -eq ',' -and ($i + 1) -lt $tokens.Count -and $tokens[$i + 1] -in @(')', '}', ']')) { continue }
		$out.Add($tokens[$i])
	}
	return , $out
}

function Get-Counts($tokens) {
	$m = @{}
	foreach ($t in $tokens) { if ($m.ContainsKey($t)) { $m[$t]++ } else { $m[$t] = 1 } }
	return $m
}

$origTokens = Get-Tokens -src $originalLines
$newTokens = [System.Collections.Generic.List[string]]::new()
foreach ($f in $newFiles) {
	$rel = $f -replace '^cb_core/src/session/', ''
	$p = if ($NewRoot -ne '') { Join-Path $NewRoot $rel } else { Join-Path $RepoRoot $f }
	if (-not (Test-Path -LiteralPath $p)) { throw "缺少产物文件: $p" }
	$lines = @(([System.IO.File]::ReadAllText($p)).TrimEnd("`n") -split "`n")
	foreach ($t in (Get-Tokens -src $lines)) { $newTokens.Add($t) }
}

$origCount = Get-Counts $origTokens
$newCount = Get-Counts $newTokens

$diff = @()
foreach ($k in $origCount.Keys) {
	$c = if ($newCount.ContainsKey($k)) { $newCount[$k] } else { 0 }
	if ($c -ne $origCount[$k]) { $diff += ("原 {0} 次 / 新 {1} 次   {2}" -f $origCount[$k], $c, $k) }
}
foreach ($k in $newCount.Keys) {
	if (-not $origCount.ContainsKey($k)) { $diff += ("原 0 次 / 新 {0} 次   {1}" -f $newCount[$k], $k) }
}

Write-Output ("原文件 token = {0}；新文件 token 合计 = {1}（已剔除装配行与 pub(crate)）" -f $origTokens.Count, $newTokens.Count)
if ($diff.Count -eq 0) {
	Write-Output 'PASS：token 多重集合完全一致 —— 拆分是纯移动（除可见性放宽与装配行）。'
	exit 0
}
Write-Output ("FAIL：{0} 处 token 计数不一致（最多列 40 条）：" -f $diff.Count)
$diff | Select-Object -First 40 | ForEach-Object { Write-Output "  - $_" }
exit 1
