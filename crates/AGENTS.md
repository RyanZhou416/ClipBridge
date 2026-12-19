# crates/AGENTS.md

Domain rules for the 3-crate Rust workspace (`cb_core`, `cb_core_ffi`, `cb_log_store`).

## Boundaries
- `cb_core`: single source of truth for clipboard ingest, CAS, E2EE OpLog, iroh 1.x mesh networking, pairing/SAS, directed file transfer, backups, and `.cbid` migration.
- `cb_core_ffi`: thin UniFFI control-plane adapter + **exactly 5** `cb_data_*` zero-copy data-plane exports (`cb_data_ingest_bytes`, `cb_data_ingest_file`, `cb_data_open_blob_path`, `cb_data_read_slice`, `cb_data_release_lease`). Never expand raw `#[no_mangle]` exports or pass bulk payload bytes over UniFFI DTOs.
- `cb_log_store`: decoupled SQLite log store; must remain usable when Core is locked or degraded.

## Mandatory Checks
1. `pwsh -NoProfile -File scripts/ci/arch-gates.ps1` (enforces G1–G16 capability single-source, crate DAG, callback gate, and file/dir budgets).
2. `cargo fmt --all -- --check`
3. `cargo clippy --workspace --all-targets --locked -- -D warnings`
4. `cargo test --workspace --locked`
5. `pwsh -NoProfile -File scripts/verify-ffi-surface.ps1` (and with `-BinaryPath` against release `cb_core_ffi.dll` when FFI changes).
6. When updating dependencies: `cargo deny check advisories bans licenses sources`.
