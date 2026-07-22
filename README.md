# 🌮 taco-ram-cleaner

One-click Windows memory purge for gaming. A single ~270 KB native executable that
lives in your system tray: click it, and your RAM is as clean as after a reboot.

## Why

After closing memory-hungry applications, Windows keeps gigabytes of their file data
in the **standby list** (cached memory). When you then launch a game that asks for
large chunks of RAM, Windows has to free and zero those pages on the fly — causing
stutters and multi-second freezes at launch or during level loads.

taco-ram-cleaner empties the standby list, flushes modified pages, trims every
process working set, and kills orphaned leftover processes (`python` / `node`
zombies whose parent app is long gone) — the same technique as Sysinternals RAMMap
and ISLC, in one click.

## Install

**Option A — download**: grab `taco-ram-cleaner.exe` from the
[latest release](../../releases/latest) and run it. That's all — no installer, no
runtime, no dependencies.

**Option B — build from source** (requires [Rust](https://rustup.rs)):

```
git clone https://github.com/Vincent-0212/taco-ram-cleaner
cd taco-ram-cleaner
cargo build --release
```

The binary is at `target/release/taco-ram-cleaner.exe`.

> Administrator rights are required (UAC prompt on launch): purging the standby
> list needs `SeProfileSingleProcessPrivilege`, which only elevated processes have.

## Usage

| Action | Effect |
|---|---|
| **Left-click** tray icon | Full purge + toast report (`Purge complete — 6.2 GB freed`) |
| **Right-click** tray icon | Menu: `Purge now` · `Auto purge` · `Start with Windows` · `Quit` |
| Hover tray icon | Live free RAM / standby size tooltip |
| `taco-ram-cleaner.exe --purge` | One silent purge, no tray — bind it to a hotkey or launcher |

- **Auto purge**: every 30 s, if the standby list exceeds 4 GB *and* free RAM is
  below 8 GB, the standby list is silently purged. Off by default; toggle it in the
  tray menu (persisted in `HKCU\Software\TacoRamCleaner`).
- **Start with Windows**: registers a scheduled task with highest run level, so it
  starts elevated at logon with **no UAC prompt**. Toggle it off to remove the task.

## How it works

- Memory purge via `NtSetSystemInformation(SystemMemoryListInformation)`:
  empty working sets → flush modified page list → purge low-priority + normal
  standby lists. Undocumented but stable — the interface RAMMap and ISLC use.
- Orphan kill rule: a listed process (`python.exe`, `pythonw.exe`, `node.exe`) is
  terminated **only if its parent process is dead**. Anything still owned by a live
  editor, terminal or IDE is never touched.
- VRAM has no public purge API; killing the orphaned processes that hold it is what
  actually releases it.
- Raw Win32 (tray icon + balloon toast), no UI framework: ~10 MB working set idle,
  0% CPU between clicks.

## Requirements

- Windows 10 / 11, 64-bit
- Administrator rights

## License

[MIT](LICENSE)
