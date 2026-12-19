# scripts/AGENTS.md

Rules for PowerShell/Bash/Python automation under `scripts/`.

## Key Entries
- `scripts/verify.ps1` (tested by `scripts/ci/test-verify.ps1`) — changed-file minimal verification router matching the root `AGENTS.md` evidence matrix.
- `scripts/ci/windows.ps1` — canonical Windows Release/x64/R2R CI gate (Rust DLL + PE exports + UniFFI zero-diff + i18n + third-party notices + restore + format + NuGet vulnerability + build + MSTest).
- `scripts/ci/check-i18n.ps1` — Windows `.resw` symmetry, PRI scope collision, placeholder parity, and XAML/C# key resolution gate.
- `scripts/ci/check-notices.ps1` — generates (`-Update`) and verifies `THIRD-PARTY-NOTICES.txt` against `Cargo.lock` + `ClipBridgeShell_CS.csproj`.
- `scripts/ci/check-config.ps1` & `scripts/ci/test-plan.ps1` — CI workflow contract, plan classifier, and PowerShell/Bash/XML syntax verification.
- `scripts/ui-verify.ps1` & `scripts/compare-shots.ps1` — 100% offscreen (hidden-desktop default) step-driven real-window UI verification and pixel diffing (`-VisibleWgc` opt-in for live wallpaper Mica sampling).
- `scripts/perf-ab.ps1` & `scripts/leak-soak.ps1` — offscreen alternating A/B startup/navigation performance comparison and handle/GDI/memory soak check.
- `scripts/nightly-install-smoke.ps1` — disposable-environment real install/upgrade/uninstall & UI smoke verification (never run installers on the dev machine).
- `scripts/update-windows-app.ps1` — CLI local build & update without Visual Studio (`-LaunchDev` for dev auto-setup).

## Discipline
- When adding a new script under `scripts/`, register its classification rule in `scripts/ci/plan.psm1` and its syntax declaration in `scripts/ci/check-config.ps1` so daily CI stays deterministic.
- Validate script edits with `pwsh -NoProfile -File scripts/ci/check-config.ps1 -Scope full -AllowMissingActionlint` and `pwsh -NoProfile -File scripts/ci/test-plan.ps1`.
