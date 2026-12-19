# tools/window-probe/AGENTS.md

Rules for the isolated UI verification probe (`tools/window-probe`) and `scripts/ui-verify.ps1` / `scripts/compare-shots.ps1`.

## Non-Intrusive Desktop Contract
- Always launch `ClipBridgeShell_CS` with `--test-mode --test-id <id> --data-root <temp> --test-pipe <pipe>`.
- The shell must show via `HWND_BOTTOM` + `SW_SHOWNOACTIVATE` (never `window.Activate()`), skip single-instance Mutex, tray icon, global hotkeys, and real clipboard hooking, and use DPAPI file secrets inside the temp data root.
- `ClipBridge.WindowProbe check-foreground --pid <pid>` must confirm the test instance never becomes the foreground window.
- Capture ONLY the target HWND via `Windows.Graphics.Capture` (`ClipBridge.WindowProbe capture`); never capture the full desktop.

## Audit Standards
- Fix layout, brush, or localization bugs in the app — never weaken thresholds in `ui-verify.ps1` to force a green run:
  - `NavigationView ContentGrid.backgroundAlpha == 0`
  - `SettingsPage` `headerToCardLeftDelta <= 2.5` and centered gap diff <= 4.0
  - `textAudit.rawKeyLeakCount == 0` and `textAudit.overflowCount == 0`
  - WGC PNG `contrast >= 8` (proves non-blank rendering)
- Always clean up the isolated temp data directory and terminate the test process in `finally`.
