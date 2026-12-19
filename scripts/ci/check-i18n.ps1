#Requires -Version 7.0
<#
.SYNOPSIS
    Static localization gate for Windows WinUI3Localizer (.resw + XAML Uids + C# lookups).

.DESCRIPTION
    Migrated from Argus's scripts/i18n.mjs quality discipline:
    1. Both zh-cn and en-us Resources.resw must be valid XML with zero duplicate keys
       and zero empty values.
    2. Key sets between zh-cn and en-us must be 100% symmetric (no missing or extra keys).
    3. Format placeholders ({0}, {1}, ...) must match across locales.
    4. en-us values must not contain Han/CJK characters (except native language names).
    5. Every l:Uids.Uid="..." in Shell XAML must resolve in both locales (exact key for
       dotted Uids, or prefix "<Uid>." / exact match for bare Uids).
    6. Every LocalizationService.GetString("...") literal in Shell C# must exist in both locales.
#>
[CmdletBinding()]
param(
    [string]$RepoRoot = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)),
    [switch]$ReportUnused
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = [IO.Path]::GetFullPath($RepoRoot).TrimEnd('\', '/')
$shellRoot = Join-Path $root 'platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS'
$stringsRoot = Join-Path $shellRoot 'Strings'
$zhPath = Join-Path $stringsRoot 'zh-cn/Resources.resw'
$enPath = Join-Path $stringsRoot 'en-us/Resources.resw'

$errors = [System.Collections.Generic.List[string]]::new()
function Add-I18nError([string]$Message) {
    $errors.Add($Message)
    Write-Host "ERROR: $Message" -ForegroundColor Red
}

function Read-ReswMap {
    param([string]$Path, [string]$Locale)
    $map = [ordered]@{}
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        Add-I18nError "[$Locale] missing resource file: $Path"
        return $map
    }

    $settings = [System.Xml.XmlReaderSettings]::new()
    $settings.DtdProcessing = [System.Xml.DtdProcessing]::Prohibit
    $settings.XmlResolver = $null
    $doc = [System.Xml.XmlDocument]::new()
    try {
        $reader = [System.Xml.XmlReader]::Create($Path, $settings)
        try { $doc.Load($reader) } finally { $reader.Dispose() }
    } catch {
        Add-I18nError "[$Locale] invalid XML in ${Path}: $($_.Exception.Message)"
        return $map
    }

    foreach ($node in $doc.SelectNodes('/root/data')) {
        $name = [string]$node.GetAttribute('name')
        if ([string]::IsNullOrWhiteSpace($name)) {
            Add-I18nError "[$Locale] <data> entry with empty name attribute"
            continue
        }
        if ($map.Contains($name)) {
            Add-I18nError "[$Locale] duplicate key '$name'"
            continue
        }
        $valNode = $node.SelectSingleNode('value')
        $value = if ($null -eq $valNode) { '' } else { [string]$valNode.InnerText }
        if ([string]::IsNullOrWhiteSpace($value)) {
            Add-I18nError "[$Locale] empty value for key '$name'"
        }
        $map[$name] = $value
    }
    return $map
}

function Get-PlaceholderSet([string]$Text) {
    $set = [System.Collections.Generic.SortedSet[string]]::new([StringComparer]::Ordinal)
    foreach ($m in [regex]::Matches($Text, '\{(\d+)(?:[^}]*)\}')) {
        $null = $set.Add($m.Groups[1].Value)
    }
    return ($set -join ',')
}

$zhMap = Read-ReswMap -Path $zhPath -Locale 'zh-cn'
$enMap = Read-ReswMap -Path $enPath -Locale 'en-us'

# 0) MakePRI resource-vs-scope collision check (cannot define both 'X' and 'X.Y')
foreach ($pair in @(@('zh-cn', $zhMap), @('en-us', $enMap))) {
    $loc = [string]$pair[0]
    $map = $pair[1]
    $allKeys = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($k in $map.Keys) { $null = $allKeys.Add($k) }
    foreach ($k in $map.Keys) {
        $idx = $k.IndexOf('.')
        while ($idx -gt 0) {
            $parent = $k.Substring(0, $idx)
            if ($allKeys.Contains($parent)) {
                Add-I18nError "[$loc] PRI scope collision: '$parent' is defined both as a resource and as a scope ('$k')"
            }
            $idx = $k.IndexOf('.', $idx + 1)
        }
    }
}

# 1) Key symmetry
foreach ($key in $zhMap.Keys) {
    if (-not $enMap.Contains($key)) {
        Add-I18nError "[en-us] missing key '$key' (present in zh-cn)"
    }
}
foreach ($key in $enMap.Keys) {
    if (-not $zhMap.Contains($key)) {
        Add-I18nError "[zh-cn] missing key '$key' (present in en-us)"
    }
}

# 2) Placeholder parity & Han check in en-us
$enHanAllowList = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$null = $enHanAllowList.Add('Settings_Lang_Chinese.Content')

foreach ($key in $zhMap.Keys) {
    if (-not $enMap.Contains($key)) { continue }
    $zhPh = Get-PlaceholderSet $zhMap[$key]
    $enPh = Get-PlaceholderSet $enMap[$key]
    if ($zhPh -ne $enPh) {
        Add-I18nError "placeholder mismatch for '$key': zh-cn={$zhPh} vs en-us={$enPh}"
    }
    if (-not $enHanAllowList.Contains($key) -and $enMap[$key] -match '[\u4E00-\u9FFF]') {
        Add-I18nError "[en-us] contains Han characters in '$key': $($enMap[$key])"
    }
}

# 3) Every XAML l:Uids.Uid must resolve in both locales
$referencedKeys = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$xamlFiles = @(Get-ChildItem -Path $shellRoot -Recurse -Filter '*.xaml' -File |
    Where-Object { $_.FullName -notmatch '\\(bin|obj)\\' })

$xamlUidCount = 0
foreach ($file in $xamlFiles) {
    $rel = [IO.Path]::GetRelativePath($root, $file.FullName).Replace('\', '/')
    $content = [IO.File]::ReadAllText($file.FullName)
    foreach ($m in [regex]::Matches($content, 'l:Uids\.Uid="([^"]+)"')) {
        $uid = $m.Groups[1].Value
        $xamlUidCount++
        if ($uid.Contains('.')) {
            if (-not $zhMap.Contains($uid)) { Add-I18nError "${rel}: XAML Uid '$uid' missing in zh-cn" }
            if (-not $enMap.Contains($uid)) { Add-I18nError "${rel}: XAML Uid '$uid' missing in en-us" }
            $null = $referencedKeys.Add($uid)
        } else {
            $prefix = "$uid."
            $zhHits = @($zhMap.Keys | Where-Object { $_ -ceq $uid -or $_.StartsWith($prefix, [StringComparison]::Ordinal) })
            $enHits = @($enMap.Keys | Where-Object { $_ -ceq $uid -or $_.StartsWith($prefix, [StringComparison]::Ordinal) })
            if ($zhHits.Count -eq 0) { Add-I18nError "${rel}: XAML Uid '$uid' has no matching entry in zh-cn" }
            if ($enHits.Count -eq 0) { Add-I18nError "${rel}: XAML Uid '$uid' has no matching entry in en-us" }
            foreach ($h in $zhHits) { $null = $referencedKeys.Add($h) }
        }
    }
}

# 4) Every C# LocalizationService.GetString("literal", ...) must resolve in both locales
$csFiles = @(Get-ChildItem -Path $shellRoot -Recurse -Filter '*.cs' -File |
    Where-Object { $_.FullName -notmatch '\\(bin|obj)\\' })

$csKeyCount = 0
foreach ($file in $csFiles) {
    $rel = [IO.Path]::GetRelativePath($root, $file.FullName).Replace('\', '/')
    $content = [IO.File]::ReadAllText($file.FullName)
    foreach ($m in [regex]::Matches($content, '(?:LocalizationService\.)?GetString\(\s*"([^"]+)"')) {
        $key = $m.Groups[1].Value
        $csKeyCount++
        if (-not $zhMap.Contains($key)) { Add-I18nError "${rel}: C# GetString('$key') missing in zh-cn" }
        if (-not $enMap.Contains($key)) { Add-I18nError "${rel}: C# GetString('$key') missing in en-us" }
        $null = $referencedKeys.Add($key)
    }
}

if ($ReportUnused) {
    $unused = @($zhMap.Keys | Where-Object { -not $referencedKeys.Contains($_) } | Sort-Object)
    Write-Host "Unused keys ($($unused.Count)):"
    foreach ($u in $unused) { Write-Host "  $u" }
}

if ($errors.Count -gt 0) {
    Write-Host "FAIL: i18n check found $($errors.Count) error(s)." -ForegroundColor Red
    exit 1
}

Write-Host "OK: i18n check passed (zh-cn=$($zhMap.Count), en-us=$($enMap.Count), xamlUids=$xamlUidCount, csKeys=$csKeyCount, errors=0)"
exit 0
