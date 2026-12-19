# platforms/windows/AGENTS.md

Domain rules for the Unpackaged WinUI 3 Windows Shell (`ClipBridgeShell_CS`).

## Structural Invariants
- `ClipBridgeShell_CS.Core`: **zero NuGet dependencies**, AOT/Trim clean (`-p:EnableAotAnalyzer=true -p:EnableTrimAnalyzer=true` with 0 warnings). Put pure parsing, formatting, statistics aggregation, and policy/state decisions here so they are covered by headless MSTest.
- `ClipBridgeShell_CS`: handwritten `.cs` files <= 500 lines; XAML uses **100% `x:Bind`** (zero `{Binding}`).
- Do not build the entire `.sln` as a C# validation step (it includes WiX installer projects); always use `scripts/ci/windows.ps1` or target concrete `.csproj` files.
- Never edit generated UniFFI bindings under `ClipBridgeShell_CS.Core/Native/Generated/` by hand; regenerate via `scripts/generate-bindings.ps1`.

## Visual, Mica & Localization Rules
- Keep seamless Windows 11 Mica across the full window: `NavigationViewContentBackground` and `NavigationViewContentGridBorderBrush` must be `Transparent` in **all three** `ThemeDictionaries` keys (`Default`, `Dark`, `Light` — WinUI 3 `generic.xaml` resolves dark `Follow System` through `Default`), with border thickness & corner radius `0`.
- Never use synthetic `WM_ACTIVATE` hacks on the WinAppSDK 2.0 window; update title-bar caption colors via `AppWindowTitleBar` and DWM immersive dark mode attributes.
- Every `l:Uids.Uid` in XAML and `LocalizationService.GetString("...")` in C# must resolve in both `Strings/zh-cn/Resources.resw` and `Strings/en-us/Resources.resw` with zero duplicates and zero MakePRI resource-vs-scope collisions (`X` and `X.Y` cannot coexist).

## Mandatory Verification
- Logic/Core changes: `pwsh -NoProfile -File scripts/ci/windows.ps1 -OutDir dist/ci/windows -CheckBindings`.
- Any XAML/Theme/Layout/Resource change: also run `pwsh -NoProfile -File scripts/ci/check-i18n.ps1` and `pwsh -NoProfile -File scripts/ui-verify.ps1 -Suite smoke` (or `-Suite full` for shell/theme/multi-page changes) and inspect the resulting `summary.json` and WGC PNG captures.
