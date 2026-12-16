# ClipBridgeShell_CS.Core

Plain .NET 10 class library shared by the Windows shell and its MSTest probes.

- `Native/Generated/cb_core.cs`, `Native/Generated/cb_log_store.cs` — UniFFI
  generated bindings. They are compiled as-is and must not be hand-edited.
- `Native/CoreDataPlane.cs` — the only hand-written native interop: the five
  `cb_data_*` primitives from `crates/cb_core_ffi/include/cb_data.h`.
- `Services/CoreCallbackBridge.cs` — adapts `KeyStoreProvider`, `CoreEventSink`,
  and `LogSinkCallback` with a defensive silence gate (`Seal`).
- `Services/CoreLifecycleHost.cs` — single-client lifecycle, `CoreState`
  machine, lock-free health snapshots, and typed error mapping through the
  top-level `core_error_code` function.
- `Services/CoreMapping.cs` — generated-to-public projection helpers.
- `Services/LogStoreBridge.cs` — independent `cb_log_store` wrapper
  (`logs.db`, zero coupling to `CoreLifecycleHost`).
- `Models/` — public shell-facing state, diagnostics, event, and log records.

No third-party runtime packages are referenced.
