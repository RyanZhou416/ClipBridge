# AGENTS.md

Repository-wide contract for AI agents working in ClipBridge. Domain-specific
rules live next to the code — read the matching file before editing that area:

- `crates/AGENTS.md` — Rust workspace (`cb_core`, `cb_core_ffi`, `cb_log_store`), UniFFI/data-plane surface, and G1–G16 architecture gates.
- `platforms/windows/AGENTS.md` — Unpackaged WinUI 3 Shell, Core zero-NuGet boundary, XAML `x:Bind`, i18n, and visual/layout conventions.
- `tools/window-probe/AGENTS.md` — Non-intrusive `--test-mode` isolation, WGC single-window capture, layout/Mica/text audits, and pixel diffing.
- `scripts/AGENTS.md` — CI entry points, packaging/update scripts, performance A/B, and resource soak tests.

## Architecture & Active Scope
- **Rust workspace**: 3 crates only (`crates/cb_core`, `crates/cb_core_ffi`, `crates/cb_log_store`). Single native delivery library (`cb_core_ffi.dll`) exposing UniFFI control-plane bindings + exactly 5 `cb_data_*` zero-copy data-plane primitives.
- **Windows Shell** (active target): Unpackaged WinUI 3 (`platforms/windows/ClipBridgeShell_CS`) targeting Release/x64/win-x64/R2R; delivered via MSI, user EXE, and portable ZIP only (no MSIX/StoreUpload/winget in CI or public releases).
- **Android & macOS**: deferred until Windows is complete; shared Rust/ABI CI inputs route to `rust` + `windows`.
- **Authoritative specs**: [docs/architecture.md](<docs/architecture.md>), [docs/engineering-plan.md](<docs/engineering-plan.md>), [ADR-012](<docs/adr/012-architecture-reset.md>), and the 4 root master documents (do not bulk-edit root Chinese master docs unless explicitly asked).

## Hard Constraints
1. **Never disturb the user's active desktop or data**:
   - Automated UI/perf/leak runs must default to **100% offscreen execution inside a dedicated hidden Win32 Desktop** (`CreateDesktopW` via `ClipBridge.WindowProbe host --hidden-desktop`, never `SwitchDesktop`, with a 2 GiB `KILL_ON_JOB_CLOSE` Job Object and 50ms foreground watchdog) using `--test-mode`, an isolated temp `--data-root`, and `--test-pipe`. Even under explicit `-VisibleWgc`, never activate the window (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`, no `WS_EX_APPWINDOW`, `EnableWindow(false)`, `HWND_BOTTOM`), never steal foreground focus, never touch `%LOCALAPPDATA%\ClipBridge`, and never run installers on the dev machine.
   - Never accept `Degraded` as a positive native integration result.
2. **Never commit untracked local probes**: always exclude `platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/Helpers/DragPerfProbe.cs` if present.
3. **Git & CI discipline**:
   - Develop by committing and pushing directly to `main`; CI must not create branches/PRs or reintroduce `release-please`.
   - Public Windows releases run only through the explicit manual workflow (`.github/workflows/release-windows.yml`); never dispatch releases or alter signing/environment settings merely to test CI.
   - Preserve security gates (`cargo deny`, NuGet High/Critical vulnerability checks); never downgrade them to `continue-on-error`.
4. **No weakening of cryptographic/security guarantees**: keep E2EE, `DeviceKey` / `SpaceKey` separation, OPAQUE/SAS/CBID guarantees intact.
5. **Zero-copy & thin boundaries**: keep `cb_core_ffi` thin, `ClipBridgeShell_CS.Core` zero-NuGet + AOT/Trim clean, handwritten C# files <= 500 lines, and XAML 100% `x:Bind` (zero `{Binding}`).

## Change-to-Evidence Verification Matrix
Run `pwsh -NoProfile -File scripts/verify.ps1` (or `-DryRun` to inspect the plan) to automatically execute the minimal required verification for your changed files, or run the matching gates below:

| What changed | Required machine-verifiable evidence |
| --- | --- |
| Docs / `AGENTS.md` only | Diff & local link check (`scripts/ci/check-config.ps1`) |
| Rust (`crates/**`, `Cargo.toml`) | `scripts/ci/arch-gates.ps1`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `scripts/verify-ffi-surface.ps1` |
| UniFFI / FFI surface | Above Rust gates + `scripts/ci/windows.ps1 -OutDir dist/ci/windows -CheckBindings` (zero-diff generated C# bindings) |
| Windows C# logic / ViewModels / Core | `scripts/ci/windows.ps1 -OutDir dist/ci/windows -CheckBindings` (0 warnings Release Shell, format clean, all MSTest suites PASS) + AOT/Trim build of `ClipBridgeShell_CS.Core` |
| Windows XAML / Theme / Mica / Layout / Localization | Above Windows CI + `scripts/ci/check-i18n.ps1` + **offscreen hidden-desktop real-window verification** via `scripts/ui-verify.ps1 -Suite smoke` (or `-Suite full` for cross-page/theme/shell changes) proving non-blank captures, transparent `NavigationView ContentGrid`, alignment delta <= 2.5px, zero raw-key leaks, zero overflow, zero text overlap, and zero foreground theft |
| Dependencies (`Cargo.lock`, `.csproj`, `THIRD-PARTY-NOTICES.txt`) | `scripts/ci/check-notices.ps1` (regenerate with `-Update` when dependencies change) |
| Performance / Startup / Resource usage | Offscreen alternating A/B evidence via `scripts/perf-ab.ps1` (consistent pair direction) and/or `scripts/leak-soak.ps1` handle/memory stability report |
| CI / Packaging / Release scripts | `scripts/ci/check-config.ps1 -Scope full -AllowMissingActionlint`, `scripts/ci/test-plan.ps1`, `scripts/ci/test-packaging.ps1`, and matching `scripts/ci/test-release-*.ps1` |
