<#
.SYNOPSIS
    不打开 Visual Studio 2026，一键从当前源码编译并更新本机已安装的 ClipBridge。

.DESCRIPTION
    适用于日常改完 Rust/C# 后只想更新本机安装目录、不想重新打包安装器的场景：
      1. 探测已安装目录：-InstallDir > HKCU 注册表 > HKLM 注册表 > %LOCALAPPDATA%\Programs\ClipBridge
      2. cargo build -p cb_core_ffi --release --locked --target x86_64-pc-windows-msvc
         （-SkipRust 可跳过，纯改 C# 时秒级更新；复用 DLL 不等于“本次源码已验证”）
      3. dotnet publish 到独立临时 stage：与 scripts/build-windows-installers.ps1 完全一致的
         Unpackaged Release/x64、win-x64、SelfContained、PublishReadyToRun、
         WindowsPackageType=None、GenerateAppxPackageOnBuild=false 发布参数
      4. 先 CloseMainWindow 优雅关闭运行中的 ClipBridgeShell_CS，5 秒未退出再强制结束
      5. robocopy /MIR 镜像更新安装目录（只替换程序文件；%LOCALAPPDATA%\ClipBridge 用户数据
         绝不触碰，目标目录等于/包含用户数据目录或源码仓库时会直接拒绝）
      6. per-user 安装写 HKCU 的 InstallPath/Version 并更新开始菜单快捷方式；可选桌面快捷方式
      7. 按 -Launch / -LaunchBackground 启动新版，清理临时 stage

    本脚本不运行 MSI/EXE 安装器、不重建 ARP 卸载信息、不自动卸载旧 MSIX；它只更新程序文件。
    仅支持 Windows x64。退出码：0 成功；2 参数/目标目录错误；1 构建或更新失败。

.PARAMETER InstallDir
    目标安装目录。不传时按顺序探测：HKCU:\Software\ClipBridge\ClipBridgeShell\InstallPath →
    HKLM:\Software\ClipBridge\ClipBridgeShell\InstallPath → %LOCALAPPDATA%\Programs\ClipBridge。
    Program Files 下的机器级安装需要管理员终端；未提权时脚本会提示改用管理员终端，或
    -InstallDir "$env:LOCALAPPDATA\Programs\ClipBridge"。

.PARAMETER SkipRust
    跳过 cargo build，直接复用 target\x86_64-pc-windows-msvc\release\cb_core_ffi.dll。
    仍要求该 DLL 已存在。

.PARAMETER Portable
    在目标目录放置空标记 ClipBridge.portable（便携模式：数据位于 <安装目录>\data）。
    未传此开关时保留目标目录已有的标记，避免静默切换数据根。

.PARAMETER DesktopShortcut
    同时在桌面创建/更新 ClipBridge 快捷方式。

.PARAMETER NoShortcut
    不更新开始菜单快捷方式。

.PARAMETER Launch
    更新完成后启动 ClipBridgeShell_CS.exe。

.PARAMETER LaunchBackground
    更新完成后以 --background 启动（静默驻留托盘）。与 -Launch 同时传时按后台启动。

.PARAMETER LaunchDev
    更新完成后附带 --dev 启动（首次无 Profile 时自动生成本地凭据并写入 DPAPI，跳过手动创建与 Recovery Key 确认）。可与 -LaunchBackground 组合。

.PARAMETER KeepStage
    保留临时 publish stage 目录以便排错（失败时同样保留）。

.EXAMPLE
    pwsh scripts/update-windows-app.ps1

.EXAMPLE
    pwsh scripts/update-windows-app.ps1 -SkipRust -Launch

.EXAMPLE
    pwsh scripts/update-windows-app.ps1 -InstallDir "$env:LOCALAPPDATA\Programs\ClipBridge" -Portable -LaunchBackground
#>
[CmdletBinding()]
param(
    [string]$InstallDir,
    [switch]$SkipRust,
    [switch]$Portable,
    [switch]$DesktopShortcut,
    [switch]$NoShortcut,
    [switch]$Launch,
    [switch]$LaunchBackground,
    [switch]$LaunchDev,
    [switch]$KeepStage
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$appProject = Join-Path $repoRoot 'platforms\windows\ClipBridgeShell_CS\ClipBridgeShell_CS\ClipBridgeShell_CS.csproj'
$versionPropsPath = Join-Path $repoRoot 'platforms\windows\ClipBridgeShell_CS\Version.props'
$rustDll = Join-Path $repoRoot 'target\x86_64-pc-windows-msvc\release\cb_core_ffi.dll'
$appProcessName = 'ClipBridgeShell_CS'

# ---------------------------------------------------------------------------
# 探测 / 安全保护辅助
# ---------------------------------------------------------------------------

function Get-RegistryInstallPath {
    param([Parameter(Mandatory)][string]$KeyPath)
    if (-not (Test-Path -LiteralPath $KeyPath)) { return $null }
    $item = Get-ItemProperty -LiteralPath $KeyPath -Name 'InstallPath' -ErrorAction SilentlyContinue
    if ($null -eq $item) { return $null }
    $property = $item.PSObject.Properties['InstallPath']
    if ($null -eq $property) { return $null }
    $value = [string]$property.Value
    if ([string]::IsNullOrWhiteSpace($value)) { return $null }
    return $value
}

function Test-IsAdministrator {
    try {
        $identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
        $principal = [System.Security.Principal.WindowsPrincipal]::new($identity)
        return $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
    }
    catch {
        return $false
    }
}

function Test-IsUnderDirectory {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Root
    )
    $fullPath = [System.IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
    $fullRoot = [System.IO.Path]::GetFullPath($Root).TrimEnd('\', '/')
    if ($fullPath -ieq $fullRoot) { return $true }
    return $fullPath.StartsWith($fullRoot + '\', [System.StringComparison]::OrdinalIgnoreCase)
}

function Test-IsProgramFilesPath {
    param([Parameter(Mandatory)][string]$Path)
    foreach ($root in @($env:ProgramFiles, ${env:ProgramFiles(x86)})) {
        if ([string]::IsNullOrWhiteSpace([string]$root)) { continue }
        if (Test-IsUnderDirectory -Path $Path -Root ([string]$root)) { return $true }
    }
    return $false
}

function Assert-SafeInstallDir {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$DataRoot,
        [Parameter(Mandatory)][string]$RepositoryRoot
    )
    if ([string]::IsNullOrWhiteSpace($Path)) {
        throw [System.ArgumentException]::new('目标安装目录为空；请用 -InstallDir 指定安装目录。')
    }
    $full = [System.IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
    if ($full -eq '') {
        throw [System.ArgumentException]::new('目标安装目录无效。')
    }
    $pathRoot = [System.IO.Path]::GetPathRoot($full)
    if (-not [string]::IsNullOrWhiteSpace($pathRoot) -and $full -ieq $pathRoot.TrimEnd('\', '/')) {
        throw [System.ArgumentException]::new("拒绝更新：目标目录不能是驱动器根目录（$full）。")
    }
    $dataFull = [System.IO.Path]::GetFullPath($DataRoot).TrimEnd('\', '/')
    if ($full -ieq $dataFull) {
        throw [System.ArgumentException]::new(
            "拒绝更新：目标目录解析为 $full，等于用户数据目录（%LOCALAPPDATA%\ClipBridge）；镜像同步会删除用户数据。请改用安装目录，例如 %LOCALAPPDATA%\Programs\ClipBridge。")
    }
    if ($dataFull.StartsWith($full + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
        throw [System.ArgumentException]::new(
            "拒绝更新：目标目录 $full 是用户数据目录 $dataFull 的上级目录；镜像同步会波及用户数据。")
    }
    if ($full.StartsWith($dataFull + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
        throw [System.ArgumentException]::new(
            "拒绝更新：目标目录 $full 位于用户数据目录 $dataFull 内；程序文件不能与用户数据混放。")
    }
    $repoFull = [System.IO.Path]::GetFullPath($RepositoryRoot).TrimEnd('\', '/')
    if ($full -ieq $repoFull -or $repoFull.StartsWith($full + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
        throw [System.ArgumentException]::new(
            "拒绝更新：目标目录 $full 是源码仓库或其上级目录；robocopy /MIR 会删除源码。")
    }
    return $full
}

function Assert-InstallTargetIsAppDirectory {
    param([Parameter(Mandatory)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) { return }
    $entries = @(Get-ChildItem -LiteralPath $Path -Force -ErrorAction SilentlyContinue)
    if ($entries.Count -eq 0) { return }
    if (Test-Path -LiteralPath (Join-Path $Path 'ClipBridgeShell_CS.exe') -PathType Leaf) { return }
    throw [System.ArgumentException]::new(
        "拒绝更新：目标目录已存在且非空，但没有 ClipBridgeShell_CS.exe：$Path。为避免 robocopy /MIR 误删无关文件，请确认 -InstallDir 是否正确，或先手动清空该目录。")
}

function Get-AppVersion {
    param([Parameter(Mandatory)][string]$VersionPropsPath)
    if (-not (Test-Path -LiteralPath $VersionPropsPath -PathType Leaf)) {
        throw [System.IO.FileNotFoundException]::new("找不到版本文件：$VersionPropsPath")
    }
    $xml = [xml](Get-Content -LiteralPath $VersionPropsPath -Raw)
    $node = $xml.SelectSingleNode('/Project/PropertyGroup/Version')
    if ($null -eq $node) {
        throw [System.InvalidOperationException]::new("Version.props 缺少 <Version>：$VersionPropsPath")
    }
    $version = [string]$node.InnerText
    $version = $version.Trim()
    if ($version -notmatch '^\d+\.\d+\.\d+$') {
        throw [System.InvalidOperationException]::new("Version 必须是 3 段 semver（如 0.1.0），实际: $version")
    }
    return $version
}

function Get-AppDataDirectory {
    $appData = $env:APPDATA
    if ([string]::IsNullOrWhiteSpace($appData)) {
        $appData = [System.Environment]::GetFolderPath('ApplicationData')
    }
    if ([string]::IsNullOrWhiteSpace($appData)) { return $null }
    return $appData
}

# ---------------------------------------------------------------------------
# 旧 MSIX 探测（只读，不卸载）
# ---------------------------------------------------------------------------

function Get-LegacyMsixPackageNames {
    $names = [System.Collections.Generic.List[string]]::new()
    try {
        foreach ($package in @(Get-AppxPackage -Name '*ClipBridge*' -ErrorAction Stop)) {
            $fullName = [string]$package.PackageFullName
            if (-not [string]::IsNullOrWhiteSpace($fullName)) { $names.Add($fullName) }
        }
        return @($names)
    }
    catch {
        # PowerShell 7 默认不带 Appx 模块；改用 Windows PowerShell 宿主做一次只读探测。
    }

    if ([string]::IsNullOrWhiteSpace($env:SystemRoot)) { return @($names) }
    $legacyHost = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    if (-not (Test-Path -LiteralPath $legacyHost -PathType Leaf)) { return @($names) }
    try {
        $probe = 'Get-AppxPackage -Name ''*ClipBridge*'' | ForEach-Object { $_.PackageFullName }'
        $output = @(& $legacyHost -NoProfile -NonInteractive -Command $probe 2>$null)
        if ($LASTEXITCODE -eq 0) {
            foreach ($line in $output) {
                $text = [string]$line
                if (-not [string]::IsNullOrWhiteSpace($text)) { $names.Add($text.Trim()) }
            }
        }
    }
    catch {
        return @($names)
    }
    return @($names)
}

# ---------------------------------------------------------------------------
# 进程 / 快捷方式辅助
# ---------------------------------------------------------------------------

function Stop-RunningApp {
    param([Parameter(Mandatory)][string]$ProcessName)
    $running = @(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue)
    if ($running.Count -eq 0) {
        Write-Host "  未发现运行中的 $ProcessName"
        return
    }
    $ids = ($running | ForEach-Object { $_.Id }) -join ', '
    Write-Host "  发现 $($running.Count) 个进程（pid: $ids）；先请求关闭主窗口"
    foreach ($item in $running) {
        try { $null = $item.CloseMainWindow() } catch { }
    }
    $deadline = (Get-Date).AddSeconds(5)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 200
        if (@(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue).Count -eq 0) {
            Write-Host '  已优雅退出'
            return
        }
    }
    $remaining = @(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue)
    if ($remaining.Count -gt 0) {
        Write-Host '  5 秒内未退出，强制结束进程'
        foreach ($item in $remaining) {
            try { Stop-Process -Id $item.Id -Force -ErrorAction Stop } catch { }
        }
    }
    $deadline = (Get-Date).AddSeconds(5)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 200
        if (@(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue).Count -eq 0) { break }
    }
    $stillRunning = @(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue)
    if ($stillRunning.Count -gt 0) {
        $stillIds = ($stillRunning | ForEach-Object { $_.Id }) -join ', '
        throw [System.InvalidOperationException]::new(
            "无法结束正在运行的 $ProcessName（pid: $stillIds）；请手动关闭后重试。")
    }
    # 给文件句柄与单实例互斥体的释放留一点时间。
    Start-Sleep -Milliseconds 500
}

function New-ClipBridgeShortcut {
    param(
        [Parameter(Mandatory)][string]$ShortcutPath,
        [Parameter(Mandatory)][string]$TargetPath,
        [Parameter(Mandatory)][string]$WorkingDirectory
    )
    $parent = Split-Path -Parent $ShortcutPath
    if (-not [string]::IsNullOrWhiteSpace($parent) -and -not (Test-Path -LiteralPath $parent -PathType Container)) {
        New-Item -ItemType Directory -Force -Path $parent | Out-Null
    }
    $shell = $null
    $shortcut = $null
    try {
        $shell = New-Object -ComObject WScript.Shell
        $shortcut = $shell.CreateShortcut($ShortcutPath)
        $shortcut.TargetPath = $TargetPath
        $shortcut.WorkingDirectory = $WorkingDirectory
        $shortcut.IconLocation = "$TargetPath,0"
        $shortcut.Description = 'ClipBridge - 跨设备剪贴板同步工具'
        $shortcut.Save()
    }
    finally {
        if ($null -ne $shortcut) { [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shortcut) }
        if ($null -ne $shell) { [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shell) }
    }
}

# ---------------------------------------------------------------------------
# 主流程
# ---------------------------------------------------------------------------

$exitCode = 0
$stageDir = $null
try {
    # ---------- 安装目录 / 版本 ----------
    $localAppData = $env:LOCALAPPDATA
    if ([string]::IsNullOrWhiteSpace($localAppData)) {
        $localAppData = [System.Environment]::GetFolderPath('LocalApplicationData')
    }
    if ([string]::IsNullOrWhiteSpace($localAppData)) {
        throw [System.InvalidOperationException]::new('无法解析 %LOCALAPPDATA%；请检查用户环境变量。')
    }
    $localAppData = [System.IO.Path]::GetFullPath($localAppData).TrimEnd('\', '/')
    $dataRoot = Join-Path $localAppData 'ClipBridge'

    $installSource = ''
    $candidateInstallDir = ''
    if (-not [string]::IsNullOrWhiteSpace($InstallDir)) {
        $installSource = '-InstallDir 参数'
        $candidateInstallDir = [Environment]::ExpandEnvironmentVariables($InstallDir)
    }
    else {
        $registryInstall = Get-RegistryInstallPath -KeyPath 'HKCU:\Software\ClipBridge\ClipBridgeShell'
        if (-not [string]::IsNullOrWhiteSpace($registryInstall)) {
            $installSource = 'HKCU 注册表 InstallPath'
            $candidateInstallDir = [Environment]::ExpandEnvironmentVariables($registryInstall)
        }
        else {
            $registryInstall = Get-RegistryInstallPath -KeyPath 'HKLM:\Software\ClipBridge\ClipBridgeShell'
            if (-not [string]::IsNullOrWhiteSpace($registryInstall)) {
                $installSource = 'HKLM 注册表 InstallPath'
                $candidateInstallDir = [Environment]::ExpandEnvironmentVariables($registryInstall)
            }
            else {
                $installSource = '默认 per-user 安装目录'
                $candidateInstallDir = Join-Path $localAppData 'Programs\ClipBridge'
            }
        }
    }

    $installDirFull = Assert-SafeInstallDir -Path $candidateInstallDir -DataRoot $dataRoot -RepositoryRoot $repoRoot

    if (Test-IsProgramFilesPath -Path $installDirFull) {
        if (-not (Test-IsAdministrator)) {
            $message = "目标安装目录位于 Program Files，当前会话未提权：$installDirFull`n" +
                "请用「以管理员身份运行」的 PowerShell 重新执行本脚本，或不更新机器级安装、改为当前用户目录：`n" +
                "  pwsh scripts/update-windows-app.ps1 -InstallDir `"$localAppData\Programs\ClipBridge`""
            throw [System.InvalidOperationException]::new($message)
        }
    }

    Assert-InstallTargetIsAppDirectory -Path $installDirFull

    if (-not (Test-Path -LiteralPath $installDirFull -PathType Container)) {
        Write-Warning "安装目录尚不存在，将创建：$installDirFull"
    }

    $version = Get-AppVersion -VersionPropsPath $versionPropsPath
    $targetExe = Join-Path $installDirFull 'ClipBridgeShell_CS.exe'
    $portableMarkerPath = Join-Path $installDirFull 'ClipBridge.portable'
    $portableDataDir = Join-Path $installDirFull 'data'

    Write-Host "更新目标: $installDirFull（来源: $installSource）"
    Write-Host "版本:     $version（来自 Version.props）"

    # ---------- 旧 MSIX 提示（只提示，不卸载） ----------
    $legacyMsix = @(Get-LegacyMsixPackageNames)
    if ($legacyMsix.Count -eq 0) {
        Write-Host '旧版 MSIX 检测: 未发现 ClipBridge MSIX 包'
    }
    else {
        Write-Host '旧版 MSIX 检测: 发现以下包（当前架构为 Unpackaged WinUI 3，本脚本不会自动卸载）：'
        foreach ($name in $legacyMsix) { Write-Host "  - $name" }
        Write-Host '  如需移除旧包，可自行执行：Get-AppxPackage -Name ''*ClipBridge*'' | Remove-AppxPackage'
    }

    # ---------- Rust ----------
    if (-not $SkipRust) {
        Write-Host '[1/5] cargo build -p cb_core_ffi --release --locked --target x86_64-pc-windows-msvc'
        Push-Location -LiteralPath $repoRoot
        try {
            & cargo build -p cb_core_ffi --release --locked --target x86_64-pc-windows-msvc
            if ($LASTEXITCODE -ne 0) {
                throw [System.InvalidOperationException]::new("cargo 构建失败（exit $LASTEXITCODE）")
            }
        }
        finally {
            Pop-Location
        }
    }
    else {
        Write-Warning '已跳过 cargo build：复用已有 cb_core_ffi.dll，不能作为“本次源码已验证”的证据。'
    }
    if (-not (Test-Path -LiteralPath $rustDll -PathType Leaf)) {
        throw [System.IO.FileNotFoundException]::new("缺少原生库 $rustDll；请去掉 -SkipRust 先构建一次。")
    }
    $inputDllSha256 = (Get-FileHash -LiteralPath $rustDll -Algorithm SHA256).Hash

    # ---------- publish → 独立临时 stage ----------
    $stageDir = Join-Path ([System.IO.Path]::GetTempPath()) ('clipbridge-update-stage-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
    Write-Host "[2/5] dotnet publish → $stageDir"
    # 与 build-windows-installers.ps1 的 publish 参数保持完全一致；以下属性由 win10-x64 发布配置
    # 与 csproj 提供：SelfContained=True、PublishReadyToRun=True（Release）、WindowsPackageType=None
    # （Unpackaged）、RuntimeIdentifier/RID=win-x64（Platform=x64）。
    $publishArgs = @(
        'publish', $appProject,
        '-c', 'Release',
        '-p:Platform=x64',
        '-p:PublishProfile=win10-x64',
        '-p:SkipRustBuild=true',
        '-p:GenerateAppxPackageOnBuild=false',
        '-p:GenerateAppxPackageOnPublish=false',
        '-p:AppxPackageSigningEnabled=false',
        '-p:AppxSymbolPackageEnabled=false',
        '-p:AppxBundle=Never',
        '-o', $stageDir
    )
    # 在仓库根目录执行，确保使用 global.json 锁定的 SDK（用户可能从任意目录调用本脚本）。
    $publishExit = 1
    Push-Location -LiteralPath $repoRoot
    try {
        & dotnet @publishArgs
        $publishExit = $LASTEXITCODE
    }
    finally {
        Pop-Location
    }
    if ($publishExit -ne 0) {
        throw [System.InvalidOperationException]::new("dotnet publish 失败（exit $publishExit）")
    }

    foreach ($relative in @('ClipBridgeShell_CS.exe', 'cb_core_ffi.dll', 'App.xbf', 'MainWindow.xbf', 'Views\HomePage.xbf', 'ClipBridgeShell_CS.pri', 'Assets\LogDocument\index.html')) {
        $required = Join-Path $stageDir $relative
        if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
            throw [System.IO.FileNotFoundException]::new("publish 后 stage 缺少必需载荷：$relative（$stageDir）")
        }
    }
    # 与安装器 stage 一致：去掉 pdb/xml，避免把调试符号同步进安装目录。
    $junkFiles = @(Get-ChildItem -LiteralPath $stageDir -Recurse -File -Include '*.pdb', '*.xml' -ErrorAction SilentlyContinue)
    foreach ($file in $junkFiles) {
        Remove-Item -LiteralPath $file.FullName -Force
    }
    $stageDllSha256 = (Get-FileHash -LiteralPath (Join-Path $stageDir 'cb_core_ffi.dll') -Algorithm SHA256).Hash
    if ($stageDllSha256 -ine $inputDllSha256) {
        throw [System.InvalidOperationException]::new(
            "publish stage 的 cb_core_ffi.dll hash ($stageDllSha256) 与构建输入 ($inputDllSha256) 不一致：可能复制到了旧 DLL。")
    }

    # ---------- 关闭运行中的外壳 ----------
    Write-Host "[3/5] 关闭运行中的 $appProcessName"
    Stop-RunningApp -ProcessName $appProcessName

    # ---------- 镜像更新安装目录 ----------
    Write-Host "[4/5] robocopy /MIR → $installDirFull"
    if (-not (Test-Path -LiteralPath $installDirFull -PathType Container)) {
        New-Item -ItemType Directory -Force -Path $installDirFull | Out-Null
    }
    $hadPortableMarker = Test-Path -LiteralPath $portableMarkerPath -PathType Leaf

    $robocopyArgs = @($stageDir, $installDirFull, '/MIR', '/R:3', '/W:1', '/NFL', '/NDL', '/NJH', '/NJS', '/NP')
    # 便携模式的数据在 <安装目录>\data，绝不能被 /MIR 清理掉。
    if (Test-Path -LiteralPath $portableDataDir -PathType Container) {
        $robocopyArgs += '/XD'
        $robocopyArgs += $portableDataDir
    }
    & robocopy @robocopyArgs
    $robocopyExit = $LASTEXITCODE
    if ($robocopyExit -ge 8) {
        throw [System.InvalidOperationException]::new(
            "robocopy 同步失败（exit $robocopyExit）；目标目录可能被占用或权限不足：$installDirFull")
    }

    if ($Portable) {
        [System.IO.File]::WriteAllText($portableMarkerPath, '', [System.Text.UTF8Encoding]::new($false))
        Write-Host '  已启用便携模式：ClipBridge.portable（数据位于 <安装目录>\data）'
    }
    elseif ($hadPortableMarker) {
        if (-not (Test-Path -LiteralPath $portableMarkerPath -PathType Leaf)) {
            [System.IO.File]::WriteAllText($portableMarkerPath, '', [System.Text.UTF8Encoding]::new($false))
        }
        Write-Host '  已保留原有的便携标记 ClipBridge.portable（未传 -Portable，不切换数据根）'
    }

    if (-not (Test-Path -LiteralPath $targetExe -PathType Leaf)) {
        throw [System.IO.FileNotFoundException]::new("镜像同步后安装目录缺少 ClipBridgeShell_CS.exe：$installDirFull")
    }

    # ---------- 注册表 / 快捷方式 ----------
    Write-Host '[5/5] 注册表与快捷方式'
    $isPerUser = -not (Test-IsProgramFilesPath -Path $installDirFull)
    if ($isPerUser) {
        $registryKey = 'HKCU:\Software\ClipBridge\ClipBridgeShell'
        if (-not (Test-Path -LiteralPath $registryKey)) {
            New-Item -Path $registryKey -Force | Out-Null
        }
        New-ItemProperty -LiteralPath $registryKey -Name 'InstallPath' -Value $installDirFull -PropertyType String -Force | Out-Null
        New-ItemProperty -LiteralPath $registryKey -Name 'Version' -Value $version -PropertyType String -Force | Out-Null
        Write-Host "  已写入 HKCU\Software\ClipBridge\ClipBridgeShell：InstallPath=$installDirFull；Version=$version"
    }
    else {
        Write-Host '  机器级安装（Program Files）：不改 HKLM 注册表与 ARP，仅更新程序文件'
    }

    if ($NoShortcut) {
        Write-Host '  已按 -NoShortcut 跳过开始菜单快捷方式'
    }
    else {
        $appData = Get-AppDataDirectory
        if ([string]::IsNullOrWhiteSpace($appData)) {
            Write-Warning '无法解析 %APPDATA%，跳过开始菜单快捷方式。'
        }
        else {
            try {
                $programsDir = Join-Path $appData 'Microsoft\Windows\Start Menu\Programs'
                $primaryShortcut = Join-Path $programsDir 'ClipBridge.lnk'
                New-ClipBridgeShortcut -ShortcutPath $primaryShortcut -TargetPath $targetExe -WorkingDirectory $installDirFull
                Write-Host "  已更新开始菜单快捷方式：$primaryShortcut"
                # MSI 布局还会在 Programs\ClipBridge\ClipBridge.lnk 放一份；存在时一并更新，避免旧目标残留。
                $msiLayoutShortcut = Join-Path (Join-Path $programsDir 'ClipBridge') 'ClipBridge.lnk'
                if (Test-Path -LiteralPath $msiLayoutShortcut -PathType Leaf) {
                    New-ClipBridgeShortcut -ShortcutPath $msiLayoutShortcut -TargetPath $targetExe -WorkingDirectory $installDirFull
                    Write-Host "  已同步 MSI 布局快捷方式：$msiLayoutShortcut"
                }
            }
            catch {
                Write-Warning "开始菜单快捷方式更新失败（不影响程序文件更新）：$($_.Exception.Message)"
            }
        }
    }

    if ($DesktopShortcut) {
        try {
            $desktopDir = [System.Environment]::GetFolderPath('DesktopDirectory')
            if ([string]::IsNullOrWhiteSpace($desktopDir)) {
                $desktopDir = Join-Path $env:USERPROFILE 'Desktop'
            }
            $desktopShortcut = Join-Path $desktopDir 'ClipBridge.lnk'
            New-ClipBridgeShortcut -ShortcutPath $desktopShortcut -TargetPath $targetExe -WorkingDirectory $installDirFull
            Write-Host "  已更新桌面快捷方式：$desktopShortcut"
        }
        catch {
            Write-Warning "桌面快捷方式更新失败（不影响程序文件更新）：$($_.Exception.Message)"
        }
    }

    # ---------- 摘要 ----------
    $installedDll = Join-Path $installDirFull 'cb_core_ffi.dll'
    if (-not (Test-Path -LiteralPath $installedDll -PathType Leaf)) {
        throw [System.IO.FileNotFoundException]::new("安装目录缺少 cb_core_ffi.dll：$installDirFull")
    }
    $installedDllSha256 = (Get-FileHash -LiteralPath $installedDll -Algorithm SHA256).Hash
    Write-Host ''
    Write-Host '========== 更新完成 =========='
    Write-Host "安装目录             : $installDirFull"
    Write-Host "版本                 : $version"
    Write-Host "安装来源             : $installSource"
    Write-Host "cb_core_ffi.dll SHA256: $installedDllSha256"
    if (Test-Path -LiteralPath $portableMarkerPath -PathType Leaf) {
        Write-Host "用户数据             : 便携模式，位于 $portableDataDir；%LOCALAPPDATA%\ClipBridge 未被触碰"
    }
    else {
        Write-Host '用户数据             : %LOCALAPPDATA%\ClipBridge 保持完好（本脚本只镜像程序目录）'
    }

    # ---------- 启动 ----------
    if ($Launch -or $LaunchBackground -or $LaunchDev) {
        $launchArgs = [System.Collections.Generic.List[string]]::new()
        if ($LaunchBackground) { $launchArgs.Add('--background') }
        if ($LaunchDev) { $launchArgs.Add('--dev') }
        if ($launchArgs.Count -gt 0) {
            $argText = $launchArgs -join ' '
            Write-Host "启动: $targetExe $argText"
            Start-Process -FilePath $targetExe -ArgumentList $launchArgs.ToArray() -WorkingDirectory $installDirFull
        }
        else {
            Write-Host "启动: $targetExe"
            Start-Process -FilePath $targetExe -WorkingDirectory $installDirFull
        }
    }
}
catch {
    Write-Error -ErrorAction Continue $_
    if ($_.Exception -is [System.ArgumentException]) {
        $exitCode = 2
    }
    else {
        $exitCode = 1
    }
}
finally {
    if ($null -ne $stageDir -and (Test-Path -LiteralPath $stageDir -PathType Container)) {
        if ($KeepStage) {
            Write-Host "stage 已保留: $stageDir"
        }
        else {
            try {
                Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction Stop
                Write-Host "已清理临时 stage: $stageDir"
            }
            catch {
                Write-Warning "临时 stage 清理失败（可手动删除）：$stageDir ($($_.Exception.Message))"
            }
        }
    }
}

exit $exitCode
