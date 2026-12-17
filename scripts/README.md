# 脚本说明

本目录提供 Windows 本机的编译/更新、安装器与便携包构建、CI 验证和启动耗时测量入口。
日常开发只依赖 .NET 10 SDK 与 Rust 工具链，不需要打开 Visual Studio 2026；只有构建 MSI /
Burn EXE 才额外需要 WiX 3.14 与 MSBuild。

## 不打开 VS 2026：一条命令编译并更新已安装的 ClipBridge

`update-windows-app.ps1` 会把当前源码编译为 Unpackaged Release/x64 产物并镜像更新到本机安装目录：
`cargo build`（`cb_core_ffi`）+ `dotnet publish`（与 `build-windows-installers.ps1` 相同的
SelfContained、PublishReadyToRun、`WindowsPackageType=None`、`GenerateAppxPackageOnBuild=false`
发布参数）+ `robocopy /MIR`。不重新打包安装器，也不经过 WiX。

```powershell
# 改了 Rust 或 C#：一键更新已安装版本并启动
pwsh scripts/update-windows-app.ps1 -Launch

# 只改 C#：跳过 cargo，秒级更新（要求 cb_core_ffi.dll 已存在）
pwsh scripts/update-windows-app.ps1 -SkipRust -Launch

# 后台静默启动（--background，驻留托盘）
pwsh scripts/update-windows-app.ps1 -SkipRust -LaunchBackground

# 开发快速启动（--dev：首次无 Profile 时自动生成本地凭据并存入 DPAPI，免手填口令与 Recovery Key）
pwsh scripts/update-windows-app.ps1 -SkipRust -LaunchDev

# 指定安装目录（Program Files 下的机器级安装需要管理员终端）
pwsh scripts/update-windows-app.ps1 -InstallDir "$env:LOCALAPPDATA\Programs\ClipBridge"

# 便携模式 + 桌面快捷方式；-NoShortcut 跳过开始菜单快捷方式
pwsh scripts/update-windows-app.ps1 -InstallDir D:\Tools\ClipBridge -Portable -DesktopShortcut

# 排错时保留临时 publish stage
pwsh scripts/update-windows-app.ps1 -KeepStage
```

- 安装目录优先级：`-InstallDir` → `HKCU:\Software\ClipBridge\ClipBridgeShell\InstallPath` →
  `HKLM:\Software\ClipBridge\ClipBridgeShell\InstallPath` → `%LOCALAPPDATA%\Programs\ClipBridge`。
- 用户数据目录 `%LOCALAPPDATA%\ClipBridge` 不受镜像同步影响；脚本拒绝把该目录（或其上级、其内部）
  以及源码仓库当作安装目录。便携模式（`ClipBridge.portable`）的数据在 `<安装目录>\data`，
  镜像同步会排除已有的 `data` 目录。
- `-Portable` 放置空标记 `ClipBridge.portable`；不传时保留目标目录已有标记，避免静默切换数据根。
- 更新前会优雅关闭运行中的 `ClipBridgeShell_CS`（先请求关闭主窗口，5 秒未退出再强制结束）。
- per-user 安装会写 `HKCU:\Software\ClipBridge\ClipBridgeShell` 的 `InstallPath`/`Version` 并更新
  开始菜单快捷方式；机器级安装只更新程序文件，不改 HKLM/ARP。
- 脚本会提示检测到的旧版 MSIX 包，但不会自动卸载。它也不重建卸载信息；需要正式安装/卸载请用安装器。

## 构建安装器与便携 ZIP

```powershell
# 便携 ZIP（不需要 WiX，也不经过 MSI）
pwsh scripts/build-windows-portable-zip.ps1

# 全部 Windows 渠道：machine MSI + user EXE + 便携 ZIP（需要 WiX 3.14）
pwsh scripts/build-windows-all.ps1 -WixInstallPath C:\tools\wix314

# 单渠道（MSI / Burn EXE 需要 WiX 与 MSBuild）
pwsh scripts/build-windows-machine-msi.ps1 -WixInstallPath C:\tools\wix314
pwsh scripts/build-windows-user-exe.ps1 -WixInstallPath C:\tools\wix314

# 用 -Formats 组合格式，或复用已有 Rust 产物
pwsh scripts/build-windows-installers.ps1 -Formats machine-msi,portable-zip -SkipRust
```

版本唯一真值是 `platforms/windows/ClipBridgeShell_CS/Version.props`，由 `scripts/version.ps1` 派生。
原生载荷由 `crates/cb_core_ffi` 构建为 `cb_core_ffi.dll`
（`target\x86_64-pc-windows-msvc\release\cb_core_ffi.dll`），随 publish 复制到 stage 和安装目录；
旧脚本/文档里的旧 DLL 名称已不再使用。渠道细节与产物断言见
[Windows 打包渠道](<../docs/windows-build.md>)。

## 跑 CI 验证

```powershell
# 与 CI windows job 一致：先构建 cb_core_ffi.dll，再 restore/format/build/test（含 MSTest）
pwsh -NoProfile -File scripts/ci/windows.ps1 -OutDir dist/ci/windows

# 轻量契约与静态检查（需要 actionlint；可用 -SkipActionlint 跳过）
pwsh scripts/ci/check-config.ps1 -Scope full -AllowMissingActionlint

# 架构门禁
pwsh scripts/ci/arch-gates.ps1 -OutDir "$env:TEMP/ci-logs/arch"
```

日常 CI 契约（7 个 job / 5 个固定任务、不构建安装器）见 [CI 架构](<../docs/ci-architecture.md>)。

## 启动耗时测量

`measure-startup.ps1` 从外部测量“进程创建 → 主窗口就绪（主窗口句柄非 0 且标题非空）”，
不要求应用配合。默认使用 `CB_STARTUP_NO_FOREGROUND=1`（只传给被测进程），
窗口可见但不抢焦点；并会在每次测量后把前台窗口还给用户。恢复失败只告警，不中断测量。

> 测量默认使用 CB_STARTUP_NO_FOREGROUND=1，窗口可见但不抢焦点；并会在每次测量后把前台窗口还给用户。

### 只测一个构建

省略 `-ExeA` 时使用仓库内的默认 Release 外壳：

```powershell
pwsh -NoProfile -File scripts/measure-startup.ps1 -Runs 7
```

也可以显式指定 exe：

```powershell
pwsh -NoProfile -File scripts/measure-startup.ps1 `
  -ExeA 'platforms\windows\ClipBridgeShell_CS\ClipBridgeShell_CS\bin\x64\Release\net10.0-windows10.0.26100.0\win-x64\ClipBridgeShell_CS.exe' `
  -Runs 7
```

- `-Runs` 默认 7，最少 3；每个样本都重新启动进程。
- 每次启动前会结束残留的 `ClipBridgeShell_CS` / 测试宿主并等待 600 ms，
  避免单实例保护让新进程立即退出；清理失败会直接报错。
- 结束后默认结束应用；`-KeepAlive` 只保留最后一次成功启动的实例。
- 某次启动超时或提前退出会记为 `-1`，脚本继续跑完并最终以退出码 1 结束。
- 统计只使用有效样本；失败次数单独报告，存在失败时不要用这组数字下最终结论。

### 同一个 exe 的环境变量 A/B

`-EnvA` / `-EnvB` 接收哈希表，键和值都必须是字符串，只注入对应变体的子进程。
显式传 `-EnvB`（即使 `@{}`）会启用 A/B 模式；省略 `-ExeB` 时 B 复用 A 的路径。
在 PowerShell 会话中建议直接调用脚本，让哈希表保持为对象：

```powershell
# 对照「延迟首帧」：
./scripts/measure-startup.ps1 -Runs 7 -EnvA @{CB_SYNC_SHELL='1'} -EnvB @{}
```

如果需要从 cmd 或新开 `pwsh`，用 `-Command` 让 PowerShell 自己解析哈希表：

```powershell
pwsh -NoProfile -Command "& ./scripts/measure-startup.ps1 -Runs 7 -EnvA @{CB_SYNC_SHELL='1'} -EnvB @{}"
```

> 注意：在 PowerShell 中写成 `pwsh scripts/measure-startup.ps1 -EnvA @{...}` 时，
> 外层 PowerShell 会先把哈希表字符串化再传给原生的 `pwsh`，参数无法还原；
> 请使用上面的直接调用或 `-Command` 形式。

### A/B 两个构建

显式给两个不同的 exe（`-EnvA/-EnvB` 可省略）：

```powershell
pwsh -NoProfile -File scripts/measure-startup.ps1 `
  -ExeA '.\build\A\ClipBridgeShell_CS.exe' `
  -ExeB '.\build\B\ClipBridgeShell_CS.exe' `
  -Runs 9
```

启动顺序是 `A,B,A,B,...`，两个变体共享同一轮的热/IO/系统状态。重点看：

- `median delta (B-A)`：每对 A→B 的差值的中位数，负值表示 B 更快；
- `interleaved pairs`：逐对差值，用来判断方向是否稳定；
- `rough confidence`：只是基于正负号一致性的粗略提示，不是严格统计检验。

先用 `-DryRun` 校验路径并查看计划顺序（不启动、不杀进程、不写 CSV）：

```powershell
pwsh -NoProfile -File scripts/measure-startup.ps1 -Runs 7 -DryRun
```

`-Csv <path>` 会按 `timestamp,variant,run,window_ms,ws_mb` 追加，一行一次启动，便于跨会话积累。
`-TimeoutSec` 默认 20。若想观察正常抢焦点行为，可加 `-NoForeground:$false`（安全网仍生效）。

### 与应用内 trace 配合

设置 `CB_STARTUP_TRACE=1` 后启动，会写入：

```
%LOCALAPPDATA%\ClipBridge\startup.log
```

其中包含每阶段标记，例如 `app-ctor-enter`、`mainwindow-created`、`shellpage-created`、
`window-activated`、`mainpage-loaded`。适合定位慢在哪个阶段。

注意：trace 本身有开销，**端到端 A/B 数字必须在没有该环境变量时测**；
trace 只用于解释阶段耗时。

### 已知的 A/B 开关

其他 agent 正在加入以下环境变量开关：

- `CB_SYNC_SHELL=1`
- `CB_SYNC_MAINPAGE_LOADED=1`
- `CB_WIN_NO_MICA=1`
- `CB_WIN_NO_ICON=1`
- `CB_WIN_NO_PERSIST=1`

这些变量通过 `-EnvA` / `-EnvB` 注入时只影响对应变体，测量后父进程环境会恢复。
做 A/B 时只让被验证的开关不同，其余开关保持一致，否则比较的就不只是目标差异。

### 测量方法学（踩过的坑，务必遵守）

这些规则是实测踩出来的，违反任意一条都会得到"看起来很确定但其实错误"的数字。

1. **取值必须按 pid 定位本次运行。**
   应用把每个阶段的 "距进程创建毫秒数 + 绝对时间戳 + 相位名" 追加到
   `%LOCALAPPDATA%\ClipBridge\startup.log`，每次运行以 `--- run <时间> pid=<pid> ---` 开头。
   只读"日志尾部若干行"会在本次运行尚未写出该相位时读到上一轮的旧值，
   表现为大量 `Δ=0`。必须先用 `Start-Process -PassThru` 拿到 pid，再只解析该 pid 那一段。

2. **测量期间不要轮询读日志文件。**
   每 60ms 读整个日志会与被测进程的写入抢锁，实测造成 ±500ms 的离群值。
   正确做法：启动 → 固定等待 2.5~3s → 结束进程 → 事后一次性读取。

3. **先跑零假设检验（null test）。**
   让 A、B 两臂使用完全相同的配置跑 9 对，真实差值应为 0。
   实测结果：Δ 范围 −36..+31ms、中位数 −9.3ms。
   含义：单对噪声约 ±35ms，且存在约 −10ms 的"后测略快于先测"的系统偏差。
   **因此收益必须超过约 15ms 才能判定为真。**

4. **屏幕外模式的数字比屏幕上低约 77ms。**
   `CB_STARTUP_OFFSCREEN=1` 用 `SetWindowPos` 把窗口移到虚拟桌面外，
   不做真实合成就返回，所以内部打点偏低。
   → A/B 差值可以用屏幕外模式（两臂同偏差、用户完全看不到窗口）；
   → 报"绝对耗时"必须用屏幕上模式。

5. **绝对数字跨会话不可比。**
   同一份二进制在不同时间测得的绝对值会差 100~200ms（机器负载、Defender、后台编译）。
   只有同一会话内的**配对差值**可信；跨提交比较请用 `git archive <提交>` 导出干净副本、
   单独构建出旧二进制，然后两个 exe 交替测（脚本已支持 `-ExeA` / `-ExeB`）。

6. **强制终止 WinUI 进程可能需要数秒。**
   清理逻辑把"拒绝访问"当作"正在退出"处理，并允许最多 10 秒；若清理失败，
   脚本会直接报错而不是产出脏数据。
