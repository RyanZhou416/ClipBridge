# ClipBridge Windows shell (Unpackaged WinUI 3)

M5.0 skeleton for the Windows shell. Windows is delivered as a single
**Unpackaged WinUI 3** application; MSIX packaging is out of scope.

## Layout

- `App.xaml` / `App.xaml.cs` — DI container, window-before-Core startup order.
- `MainWindow` — hosts `Views/ShellPage`.
- `Views/ShellPage` — fixed 6-entry `NavigationView` (`Home` / `History` /
  `Transfers` / `Devices` / `Logs` / `Settings`) plus the Core status strip.
- `Services/LocalSettingsService` — source-generated `System.Text.Json` host
  preferences (`<app_data_dir>/settings.json`).
- `Services/ThemeSelectorService`, `PageService`, `NavigationService` — theme and
  navigation infrastructure.
- `Helpers/StartupTrace.cs` — opt-in `CB_STARTUP_TRACE=1` marks. The local
  `Helpers/DragPerfProbe.cs` probe is intentionally left untouched.

## Native delivery

The shell loads the single native delivery library `cb_core_ffi.dll` built from
`crates/cb_core_ffi`. The project targets `BuildCoreFfi` / `CopyCoreFfiDll` accept
`-p:SkipRustBuild=true`, `-p:RequireCoreFfi=true`, and `-p:RustTargetDir=<dir>`
for CI. Control-plane access uses only the generated bindings; the only
hand-written native interop is the five `cb_data_*` primitives in
`ClipBridgeShell_CS.Core/Native/CoreDataPlane.cs`.

## M5.0 scope

The six pages show the stage placeholder and a read-only `CoreDiagnostics`
projection. Core unlock/DPAPI storage, event Stores, clipboard ingest, QuickPaste,
Devices, Transfers, and the full Logs page land in M5.1–M5.7.
