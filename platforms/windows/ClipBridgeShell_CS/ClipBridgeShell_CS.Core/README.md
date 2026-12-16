# ClipBridgeShell_CS.Core

Plain .NET 10 class library shared by the Windows shell and its MSTest probes.

- `Native/Generated/cb_core.cs`, `Native/Generated/cb_log_store.cs` — UniFFI
  generated bindings. They are compiled as-is and must not be hand-edited; their
  `public` types (`ClipBridge.Native.Core`, `ClipBridge.Native.LogStore`) are the
  only Core and log-store DTOs and are consumed directly by the shell.
- `Native/CoreDataPlane.cs` — the only hand-written native interop: the five
  `cb_data_*` primitives from `crates/cb_core_ffi/include/cb_data.h`.
- `Services/CoreCallbackBridge.cs` — wraps the host `KeyStoreProvider` with a
  defensive silence gate (`Seal`) and forwards `CoreEventEnvelope` / `LogRecord`
  batches unchanged.
- `Services/CoreLifecycleHost.cs` — single-client lifecycle, `CoreState`
  machine, lock-free health snapshots, the UniFFI async `TriggerGc`,
  diagnostics, and the `core_error_code` projection.
- `Services/LogStoreBridge.cs` — independent `cb_log_store` wrapper
  (`logs.db`, zero coupling to `CoreLifecycleHost`).
- `Models/CoreState.cs` — host-only state: `CoreState`, `CoreDiagnostics`, and
  the host-owned open request. There is no mirror DTO or error-mapping layer.

No third-party runtime packages are referenced.
