# tools/window-probe/AGENTS.md

Rules for the isolated UI verification probe (`tools/window-probe`) and `scripts/ui-verify.ps1` / `scripts/compare-shots.ps1`.

## Non-Intrusive Desktop Contract
- **Default mode is 100% offscreen**: `ClipBridge.WindowProbe host --hidden-desktop` launches `ClipBridgeShell_CS` on a dedicated invisible Win32 Desktop (`CreateDesktopW`, never `SwitchDesktop`) inside a 2 GiB `KILL_ON_JOB_CLOSE` Job Object, captures offscreen frames via `PrintWindow(PW_RENDERFULLCONTENT)` on a thread attached to that desktop, and runs a 50ms foreground-theft watchdog on the user's desktop.
- Always pass `--test-mode --test-id <id> --data-root <temp> --test-pipe <pipe>` so the shell skips single-instance Mutex, tray icon, global hotkeys, and real clipboard hooking, and uses DPAPI file secrets inside the temp data root.
- Even when `-VisibleWgc` is explicitly requested (to sample live desktop wallpaper Mica via WGC), the shell enforces `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` without `WS_EX_APPWINDOW`, `EnableWindow(false)`, and `HWND_BOTTOM`, and `foregroundTheftCount` must remain `0`.
- Capture ONLY the target HWND (never capture the full desktop).

## Audit Standards
- Scenarios are driven by JSON step files (`tools/window-probe/steps/smoke.json`, `tools/window-probe/steps/full.json`) and any temporary exemption must be recorded with a reason in `tools/window-probe/audit-allow.json`.
- Fix layout, brush, or localization bugs in the app — never weaken thresholds in `ui-verify.ps1` to force a green run:
  - `NavigationView ContentGrid.backgroundAlpha == 0`
  - `SettingsPage` `headerToCardLeftDelta <= 2.5` and centered gap diff <= 4.0
  - `textAudit.rawKeyLeakCount == 0`, `textAudit.overflowCount == 0`, and `textAudit.overlapCount == 0`
  - PNG `contrast >= 8` (proves non-blank rendering)
- Always clean up the isolated temp data directory and terminate the test process in `finally`.
