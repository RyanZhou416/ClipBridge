# ClipBridge Windows MSTest probes

M5.0 native probe suites for the Windows shell. All tests are plain
`[TestMethod]`s; none touch the WinUI app model or the real user data root.
Every host under test receives a unique temporary directory as its data root,
and an in-memory implementation of the generated UniFFI `KeyStoreProvider`.

## Required suites

The CI entry (`scripts/ci/windows.ps1`) identifies mandatory suites by TRX class
name:

- `ClipBridgeShell_CS.Tests.MSTest.CoreBindingProbeTests` — profile round-trip,
  duplicate profile lock, typed error mapping, data-root isolation, and the
  concurrent `trigger_gc` async probe.
- `ClipBridgeShell_CS.Tests.MSTest.DataPlaneProbeTests` — all five `cb_data_*`
  primitives plus post-shutdown `InvalidInstance`.
- `ClipBridgeShell_CS.Tests.MSTest.CallbackSilenceProbeTests` — 50 lifecycle
  cycles with zero callbacks after `Shutdown`.
- `ClipBridgeShell_CS.Tests.MSTest.LogStoreProbeTests` — bootstrap push, query,
  stats, delete, shutdown through the independent `cb_log_store` namespace.

## Native library

`cb_core_ffi.dll` is copied to the test output directory by the
`CopyCoreFfiDll` target from `$(RustTargetDir)` (default
`target/x86_64-pc-windows-msvc/release`). Pass `-p:RustTargetDir=<dir>` or
`-p:RequireCoreFfi=true` the same way as the shell project.

## WinUI test host

`Initialize.cs` keeps the Windows App SDK bootstrap used by the pre-reset suite
because the test project keeps `UseWinUI=true` for the MSTest WinUI adapter
assets. No `[UITestMethod]` is used here.
