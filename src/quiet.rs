//! Quiet mode: cap the CPU so fans slow down, keep the PC awake while idling,
//! turn the screen off, and close other apps.

use windows::Win32::Foundation::{CloseHandle, HLOCAL, HWND, LPARAM, LocalFree, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex, PowerSetActiveScheme,
    PowerWriteACValueIndex, PowerWriteDCValueIndex, SetThreadExecutionState,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId, HWND_BROADCAST,
    IsWindowVisible, PostMessageW, SC_MONITORPOWER, WM_CLOSE, WM_SYSCOMMAND, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, GUID};

pub const CPU_CAP: u32 = 40;
const SUB_PROCESSOR: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
const PROC_MAX: GUID = GUID::from_u128(0xbc5038f7_23e0_4960_96da_33abaf5935ec);

/// Original "maximum processor state" (AC, DC), saved so a crash cannot leave the CPU capped.
fn saved_file() -> std::path::PathBuf {
    crate::data_dir().join("cpu_limit.txt")
}

fn with_scheme<T>(f: impl FnOnce(&GUID) -> T) -> Option<T> {
    unsafe {
        let mut p: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut p).is_err() || p.is_null() {
            return None;
        }
        let r = f(&*p);
        LocalFree(Some(HLOCAL(p as _)));
        Some(r)
    }
}

fn write_max(scheme: &GUID, ac: u32, dc: u32) -> bool {
    unsafe {
        let ok = PowerWriteACValueIndex(None, scheme, Some(&SUB_PROCESSOR), Some(&PROC_MAX), ac).is_ok()
            && PowerWriteDCValueIndex(None, scheme, Some(&SUB_PROCESSOR), Some(&PROC_MAX), dc) == 0;
        ok && PowerSetActiveScheme(None, Some(scheme)).is_ok() // re-apply so the change takes effect now
    }
}

pub fn cpu_capped() -> bool {
    saved_file().exists()
}

/// Caps the CPU at CPU_CAP percent, or restores the saved values.
pub fn set_cpu_cap(on: bool) -> bool {
    if on == cpu_capped() {
        return true;
    }
    with_scheme(|s| unsafe {
        if on {
            let (mut ac, mut dc) = (100u32, 100u32);
            let _ = PowerReadACValueIndex(None, Some(s), Some(&SUB_PROCESSOR), Some(&PROC_MAX), &mut ac);
            let _ = PowerReadDCValueIndex(None, Some(s), Some(&SUB_PROCESSOR), Some(&PROC_MAX), &mut dc);
            std::fs::write(saved_file(), format!("{ac} {dc}")).is_ok() && write_max(s, CPU_CAP.min(ac), CPU_CAP.min(dc))
        } else {
            let text = std::fs::read_to_string(saved_file()).unwrap_or_default();
            let mut v = text.split_whitespace().filter_map(|x| x.parse::<u32>().ok());
            let (ac, dc) = (v.next().unwrap_or(100), v.next().unwrap_or(100));
            write_max(s, ac, dc) && std::fs::remove_file(saved_file()).is_ok()
        }
    })
    .unwrap_or(false)
}

/// Stops Windows from sleeping while games are idling (the screen may still turn off).
/// Must be called from the UI thread: the flag lives as long as that thread.
pub fn keep_awake(on: bool) {
    unsafe {
        SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS });
    }
}

pub fn screen_off() {
    std::thread::spawn(|| {
        // Wait for the click's mouse movement to settle, or it wakes the screen again.
        std::thread::sleep(std::time::Duration::from_millis(800));
        unsafe {
            let _ = PostMessageW(Some(HWND_BROADCAST), WM_SYSCOMMAND, WPARAM(SC_MONITORPOWER as usize), LPARAM(2));
        }
    });
}

/// An app with at least one normal window open.
pub struct OpenApp {
    pub exe: String,
    pub title: String,
    pub windows: Vec<isize>,
}

const KEEP: &[&str] = &["explorer.exe", "steam.exe", "steamwebhelper.exe", "applicationframehost.exe", "textinputhost.exe"];

fn exe_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        ok.then(|| path.rsplit('\\').next().unwrap_or(&path).to_string())
    }
}

/// Lists the apps a user would see in the taskbar, except Steam, Explorer and SteamFarm.
pub fn open_apps() -> Vec<OpenApp> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        unsafe {
            let list = &mut *(l.0 as *mut Vec<(isize, u32, String)>);
            let tool = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as _, 4);
            if IsWindowVisible(h).as_bool() && !tool && cloaked == 0 && GetWindow(h, GW_OWNER).is_err() {
                let mut buf = [0u16; 256];
                let n = GetWindowTextW(h, &mut buf) as usize;
                if n > 0 {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    list.push((h.0 as isize, pid, String::from_utf16_lossy(&buf[..n])));
                }
            }
            BOOL(1)
        }
    }
    let mut wins: Vec<(isize, u32, String)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut wins as *mut _ as isize));
    }
    let me = std::process::id();
    let mut apps: Vec<OpenApp> = Vec::new();
    for (h, pid, title) in wins {
        if pid == me {
            continue;
        }
        let Some(exe) = exe_name(pid) else { continue };
        if KEEP.contains(&exe.to_lowercase().as_str()) {
            continue;
        }
        match apps.iter_mut().find(|a| a.exe.eq_ignore_ascii_case(&exe)) {
            Some(a) => a.windows.push(h),
            None => apps.push(OpenApp { exe, title, windows: vec![h] }),
        }
    }
    apps.sort_by_key(|a| a.exe.to_lowercase());
    apps
}

/// Asks the windows to close, like clicking X: apps can still ask to save first.
pub fn close(windows: &[isize]) {
    for &h in windows {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}
