# taco-ram-cleaner

Single-binary Windows tray utility (Rust + `windows-sys`, no other runtime deps) that
purges the standby list / modified pages / working sets and kills orphaned
python/node processes. The resource footprint **is** the product: stay one
dependency-free exe (~270 KB, ~10 MB RAM idle), raw Win32 only, no UI framework.

## Build & test

- `cargo build --release` → `target/release/taco-ram-cleaner.exe`
- `cargo test` must run **unelevated**: the `requireAdministrator` manifest is
  embedded in release builds only (see `build.rs`); embedding it in test builds
  fails with os error 740.
- Manual verification of the purge needs an elevated shell; measure the standby
  list via WMI `Win32_PerfFormattedData_PerfOS_Memory` before/after `--purge`.

## Architecture (everything in `src/main.rs`)

- Purge: `NtSetSystemInformation(SystemMemoryListInformation = 80)` with commands
  2 (empty working sets), 3 (flush modified), 5 then 4 (purge standby). ntdll
  bindings are declared manually with `#[link(name = "ntdll")]` — no Wdk features.
- Ghost kill rule: KILL_LIST processes are terminated only when their parent PID is
  absent from the Toolhelp snapshot (orphans). PID reuse makes an orphan look owned
  → it is skipped; always keep the failure direction "spare", never "kill".
- Tray: `Shell_NotifyIconW`; the toast is a `NIF_INFO` balloon (renders as a native
  toast on Win11, no WinRT). TaskbarCreated is re-registered after Explorer restarts.
- Settings: `HKCU\Software\TacoRamCleaner` (AutoMode DWORD). Autostart: scheduled
  task `TacoRamCleaner` created with `/RL HIGHEST` (elevated logon start, no UAC).

## Gotchas

- `WNDCLASSW` in `windows-sys` is gated behind the `Win32_Graphics_Gdi` feature.
- Windows perf counter names are localized — never query `\Memory\...` by English
  name; use `NtQuerySystemInformation` or WMI instead.
- `GlobalMemoryStatusEx.ullAvailPhys` includes standby pages: report freed memory
  from `SYSTEM_MEMORY_LIST_INFORMATION` free+zeroed deltas, not from "available".
