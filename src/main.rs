// Taco RAM Cleaner — one-click memory purge for gaming (tray + toast, no window).
// Purges the Windows standby list / modified pages / working sets and kills
// orphaned leftover processes (python/node left behind by closed apps).
#![windows_subsystem = "windows"]

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, LUID, POINT, WPARAM,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
    TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
    TerminateProcess, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, LoadImageW, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer, TrackPopupMenu,
    TranslateMessage, IMAGE_ICON, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};

// ---------------------------------------------------------------- config ---

/// Leftover process names killed on purge — only when their parent is dead.
const KILL_LIST: &[&str] = &["python.exe", "pythonw.exe", "node.exe"];
/// Auto mode: purge standby when it exceeds this and free RAM is below floor.
const AUTO_STANDBY_MAX: u64 = 4 << 30; // 4 GB
const AUTO_AVAILABLE_FLOOR: u64 = 8 << 30; // 8 GB
const TIMER_PERIOD_MS: u32 = 30_000;

const TASK_NAME: &str = "TacoRamCleaner";
const REG_KEY: &str = "Software\\TacoRamCleaner";
const REG_AUTO: &str = "AutoMode";

const WM_TRAY: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1;
const TIMER_ID: usize = 1;
const CMD_PURGE: usize = 10;
const CMD_AUTO: usize = 11;
const CMD_STARTUP: usize = 12;
const CMD_QUIT: usize = 13;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PAGE_SIZE: u64 = 4096;

// ----------------------------------------------------------- ntdll bindings ---

// SystemMemoryListInformation (class 80) — the same undocumented-but-stable
// interface used by RAMMap and ISLC.
const SYSTEM_MEMORY_LIST_INFORMATION: i32 = 80;
const MEMORY_EMPTY_WORKING_SETS: u32 = 2;
const MEMORY_FLUSH_MODIFIED_LIST: u32 = 3;
const MEMORY_PURGE_STANDBY_LIST: u32 = 4;
const MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST: u32 = 5;

#[link(name = "ntdll")]
extern "system" {
    fn NtSetSystemInformation(class: i32, info: *mut c_void, len: u32) -> i32;
    fn NtQuerySystemInformation(class: i32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct MemoryListInfo {
    zero_page_count: usize,
    free_page_count: usize,
    modified_page_count: usize,
    modified_no_write_page_count: usize,
    bad_page_count: usize,
    page_count_by_priority: [usize; 8],
    repurposed_pages_by_priority: [usize; 8],
    modified_page_count_page_file: usize,
}

impl MemoryListInfo {
    fn standby_bytes(&self) -> u64 {
        self.page_count_by_priority.iter().map(|&p| p as u64).sum::<u64>() * PAGE_SIZE
    }
    fn free_bytes(&self) -> u64 {
        (self.zero_page_count as u64 + self.free_page_count as u64) * PAGE_SIZE
    }
}

fn query_memory_lists() -> MemoryListInfo {
    let mut info = MemoryListInfo::default();
    let mut ret = 0u32;
    unsafe {
        NtQuerySystemInformation(
            SYSTEM_MEMORY_LIST_INFORMATION,
            &mut info as *mut _ as *mut c_void,
            std::mem::size_of::<MemoryListInfo>() as u32,
            &mut ret,
        );
    }
    info
}

/// Returns the NTSTATUS (0 = success).
fn memory_command(command: u32) -> i32 {
    let mut cmd = command;
    unsafe {
        NtSetSystemInformation(
            SYSTEM_MEMORY_LIST_INFORMATION,
            &mut cmd as *mut _ as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    }
}

// ------------------------------------------------------------------ state ---

static AUTO_MODE: AtomicBool = AtomicBool::new(false);
static STARTUP_ON: AtomicBool = AtomicBool::new(false);
static TRAY_HICON: AtomicUsize = AtomicUsize::new(0);
static TASKBAR_RESTART_MSG: AtomicUsize = AtomicUsize::new(0);

// ---------------------------------------------------------------- helpers ---

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn put_wstr(dst: &mut [u16], s: &str) {
    let mut n = 0;
    for u in s.encode_utf16().take(dst.len() - 1) {
        dst[n] = u;
        n += 1;
    }
    dst[n] = 0;
}

/// "5.2" — one decimal.
fn fmt_gb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1u64 << 30) as f64)
}

fn memory_status() -> MEMORYSTATUSEX {
    let mut st: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    st.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut st) };
    st
}

fn enable_privileges() {
    // SeProfileSingleProcess is required by the standby purge; SeIncreaseQuota
    // by the working-set trim; SeDebug lets us terminate stubborn leftovers.
    for name in [
        "SeProfileSingleProcessPrivilege",
        "SeIncreaseQuotaPrivilege",
        "SeDebugPrivilege",
    ] {
        unsafe {
            let mut token = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) == 0 {
                continue;
            }
            let mut luid = LUID { LowPart: 0, HighPart: 0 };
            if LookupPrivilegeValueW(null(), wide(name).as_ptr(), &mut luid) != 0 {
                let tp = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
                };
                AdjustTokenPrivileges(token, 0, &tp, 0, null_mut(), null_mut());
            }
            CloseHandle(token);
        }
    }
}

// ------------------------------------------------------------ ghost kills ---

/// Kills processes from KILL_LIST whose parent is gone (true leftovers).
/// A python/node still owned by a live VS Code / Claude / terminal is spared.
fn kill_ghosts() -> u32 {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() {
        return 0;
    }
    let mut procs: Vec<(u32, u32, String)> = Vec::new();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    unsafe {
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
                procs.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }

    let me = unsafe { GetCurrentProcessId() };
    let alive: Vec<u32> = procs.iter().map(|p| p.0).collect();
    let mut killed = 0u32;
    for (pid, ppid, name) in &procs {
        if *pid == me || !KILL_LIST.contains(&name.as_str()) {
            continue;
        }
        // ponytail: parent-in-snapshot check only; a reused parent PID makes a
        // ghost look owned and we skip it — safe direction, no creation-time check.
        if *ppid != 0 && alive.contains(ppid) {
            continue;
        }
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, *pid);
            if !h.is_null() {
                if TerminateProcess(h, 1) != 0 {
                    killed += 1;
                }
                CloseHandle(h);
            }
        }
    }
    killed
}

// ------------------------------------------------------------------ purge ---

struct PurgeReport {
    freed: u64,
    standby_before: u64,
    standby_after: u64,
    killed: u32,
    failed: bool,
}

fn purge_full() -> PurgeReport {
    let before = query_memory_lists();
    let killed = kill_ghosts();
    if killed > 0 {
        std::thread::sleep(std::time::Duration::from_millis(400)); // let them tear down
    }
    memory_command(MEMORY_EMPTY_WORKING_SETS);
    memory_command(MEMORY_FLUSH_MODIFIED_LIST);
    memory_command(MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST);
    let status = memory_command(MEMORY_PURGE_STANDBY_LIST);
    let after = query_memory_lists();
    PurgeReport {
        freed: after.free_bytes().saturating_sub(before.free_bytes()),
        standby_before: before.standby_bytes(),
        standby_after: after.standby_bytes(),
        killed,
        failed: status != 0,
    }
}

fn purge_standby_only() {
    memory_command(MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST);
    memory_command(MEMORY_PURGE_STANDBY_LIST);
}

fn format_report(r: &PurgeReport) -> (String, String) {
    if r.failed {
        return (
            "Purge incomplete".into(),
            "Standby list purge failed.\nRun Taco RAM Cleaner as administrator.".into(),
        );
    }
    let ghosts = match r.killed {
        0 => "none".into(),
        n => format!("{n} killed"),
    };
    (
        format!("Purge complete — {} GB freed", fmt_gb(r.freed)),
        format!(
            "Standby: {} → {} GB\nOrphans (python/node): {}",
            fmt_gb(r.standby_before),
            fmt_gb(r.standby_after),
            ghosts
        ),
    )
}

// ------------------------------------------------------------------- tray ---

fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid
}

fn tray_add(hwnd: HWND) {
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = TRAY_HICON.load(Ordering::Relaxed) as *mut c_void;
    put_wstr(&mut nid.szTip, "Taco RAM Cleaner — click to purge");
    unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
    tray_update_tooltip(hwnd);
}

fn tray_update_tooltip(hwnd: HWND) {
    let st = memory_status();
    let standby = query_memory_lists().standby_bytes();
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_TIP;
    put_wstr(
        &mut nid.szTip,
        &format!(
            "Taco RAM Cleaner — click to purge\nFree RAM {} / {} GB • Standby {} GB",
            fmt_gb(st.ullAvailPhys),
            fmt_gb(st.ullTotalPhys),
            fmt_gb(standby)
        ),
    );
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}

fn tray_toast(hwnd: HWND, title: &str, body: &str) {
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    put_wstr(&mut nid.szInfoTitle, title);
    put_wstr(&mut nid.szInfo, body);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}

// -------------------------------------------------------- settings & task ---

fn load_auto_mode() -> bool {
    let mut val = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(REG_KEY).as_ptr(),
            wide(REG_AUTO).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut val as *mut _ as *mut c_void,
            &mut size,
        )
    };
    status == 0 && val != 0
}

fn save_auto_mode(on: bool) {
    let val: u32 = on as u32;
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            wide(REG_KEY).as_ptr(),
            wide(REG_AUTO).as_ptr(),
            REG_DWORD,
            &val as *const _ as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

fn schtasks(args: &[&str]) -> bool {
    Command::new("schtasks")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn startup_task_exists() -> bool {
    schtasks(&["/Query", "/TN", TASK_NAME])
}

fn toggle_startup_task() -> bool {
    if STARTUP_ON.load(Ordering::Relaxed) {
        if schtasks(&["/Delete", "/F", "/TN", TASK_NAME]) {
            STARTUP_ON.store(false, Ordering::Relaxed);
        }
    } else {
        let exe = std::env::current_exe().unwrap_or_default();
        let tr = format!("\"{}\"", exe.display());
        // Scheduled task with highest run level = starts elevated at logon
        // without a UAC prompt (a plain Run key cannot do that).
        if schtasks(&["/Create", "/F", "/TN", TASK_NAME, "/TR", &tr, "/SC", "ONLOGON", "/RL", "HIGHEST"]) {
            STARTUP_ON.store(true, Ordering::Relaxed);
        }
    }
    STARTUP_ON.load(Ordering::Relaxed)
}

// -------------------------------------------------------------- wnd proc ---

fn show_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        let checked = |on: bool| if on { MF_CHECKED } else { 0 };
        AppendMenuW(menu, MF_STRING, CMD_PURGE, wide("Purge now").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(
            menu,
            MF_STRING | checked(AUTO_MODE.load(Ordering::Relaxed)),
            CMD_AUTO,
            wide("Auto purge (standby > 4 GB)").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | checked(STARTUP_ON.load(Ordering::Relaxed)),
            CMD_STARTUP,
            wide("Start with Windows").as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, CMD_QUIT, wide("Quit").as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd); // required, else the menu never closes
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        if cmd != 0 {
            PostMessageW(hwnd, WM_COMMAND, cmd as usize, 0);
        }
    }
}

fn do_purge(hwnd: HWND) {
    let report = purge_full();
    let (title, body) = format_report(&report);
    tray_toast(hwnd, &title, &body);
    tray_update_tooltip(hwnd);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => match lparam as u32 {
            WM_LBUTTONUP => do_purge(hwnd),
            WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
            _ => {}
        },
        WM_COMMAND => match wparam & 0xFFFF {
            CMD_PURGE => do_purge(hwnd),
            CMD_AUTO => {
                let on = !AUTO_MODE.load(Ordering::Relaxed);
                AUTO_MODE.store(on, Ordering::Relaxed);
                save_auto_mode(on);
            }
            CMD_STARTUP => {
                toggle_startup_task();
            }
            CMD_QUIT => {
                DestroyWindow(hwnd);
            }
            _ => {}
        },
        WM_TIMER if wparam == TIMER_ID => {
            if AUTO_MODE.load(Ordering::Relaxed) {
                let standby = query_memory_lists().standby_bytes();
                let avail = memory_status().ullAvailPhys;
                if standby > AUTO_STANDBY_MAX && avail < AUTO_AVAILABLE_FLOOR {
                    purge_standby_only(); // silent: no kills, no trim, no toast
                }
            }
            tray_update_tooltip(hwnd);
        }
        WM_DESTROY => {
            let nid = base_nid(hwnd);
            Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
        }
        _ => {
            // Explorer restarted: the tray is new, re-add our icon.
            if msg == TASKBAR_RESTART_MSG.load(Ordering::Relaxed) as u32 {
                tray_add(hwnd);
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }
    0
}

// ------------------------------------------------------------------- main ---

fn main() {
    // `--purge`: one silent purge, no tray — bindable to a hotkey or launcher,
    // and usable while the tray instance is running.
    if std::env::args().any(|a| a == "--purge") {
        enable_privileges();
        purge_full();
        return;
    }
    unsafe {
        // Single instance.
        CreateMutexW(null(), 1, wide("TacoRamCleanerSingleton").as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }

        enable_privileges();
        AUTO_MODE.store(load_auto_mode(), Ordering::Relaxed);
        STARTUP_ON.store(startup_task_exists(), Ordering::Relaxed);
        TASKBAR_RESTART_MSG.store(
            RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) as usize,
            Ordering::Relaxed,
        );

        let hinst = GetModuleHandleW(null());
        let icon = LoadImageW(hinst, wide("TRAY_ICON").as_ptr(), IMAGE_ICON, 0, 0, 0);
        TRAY_HICON.store(icon as usize, Ordering::Relaxed);

        let class_name = wide("TacoRamCleanerWnd");
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinst;
        wc.lpszClassName = class_name.as_ptr();
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide("Taco RAM Cleaner").as_ptr(),
            WS_OVERLAPPED,
            0, 0, 0, 0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );

        tray_add(hwnd);
        SetTimer(hwnd, TIMER_ID, TIMER_PERIOD_MS, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ------------------------------------------------------------------ tests ---

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_list_info_layout_matches_ntdll() {
        // SYSTEM_MEMORY_LIST_INFORMATION is 22 pointer-sized fields on x64.
        assert_eq!(std::mem::size_of::<MemoryListInfo>(), 22 * 8);
    }

    #[test]
    fn gb_formatting() {
        assert_eq!(fmt_gb(5 << 30), "5.0");
        assert_eq!(fmt_gb(5_583_457_485), "5.2");
        assert_eq!(fmt_gb(0), "0.0");
    }

    #[test]
    fn report_formatting() {
        let (title, body) = format_report(&PurgeReport {
            freed: 6 << 30,
            standby_before: 5 << 30,
            standby_after: 1 << 28,
            killed: 2,
            failed: false,
        });
        assert_eq!(title, "Purge complete — 6.0 GB freed");
        assert!(body.contains("5.0 → 0.2 GB"));
        assert!(body.contains("2 killed"));

        let (title, _) = format_report(&PurgeReport {
            freed: 0,
            standby_before: 0,
            standby_after: 0,
            killed: 0,
            failed: true,
        });
        assert_eq!(title, "Purge incomplete");
    }
}
