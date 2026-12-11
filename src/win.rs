//! Win32 helpers: registry read (no reg.exe console), and hiding Steam's
//! achievement toasts and their sound while the app unlocks achievements.

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::Media::Audio::{
    IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_CREATE, EVENT_OBJECT_NAMECHANGE, EnumWindows, GWL_EXSTYLE, GetMessageW, GetWindowLongPtrW,
    GetWindowTextW, IsWindowVisible, LWA_ALPHA, MSG, SW_HIDE, SetLayeredWindowAttributes, SetWindowLongPtrW, ShowWindow,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, HSTRING, Interface};

/// Reads a REG_SZ value from HKEY_CURRENT_USER.
pub fn reg_string(sub: &str, value: &str) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(sub),
            &HSTRING::from(value),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if r.is_err() {
        return None;
    }
    let n = (len as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..n]))
}

pub static HIDE_TOASTS: AtomicBool = AtomicBool::new(false);
/// Unix ms until which toasts are hidden and Steam is muted. Extended by each unlock and each toast seen.
static HIDE_UNTIL: AtomicU64 = AtomicU64::new(0);
const QUIET_MS: u64 = 8000;

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn active() -> bool {
    HIDE_TOASTS.load(Ordering::Relaxed) && now_ms() < HIDE_UNTIL.load(Ordering::Relaxed)
}

/// Call right before unlocking: hide toasts and mute Steam until it stops showing them.
pub fn expect_toasts() {
    if HIDE_TOASTS.load(Ordering::Relaxed) {
        HIDE_UNTIL.fetch_max(now_ms() + QUIET_MS, Ordering::Relaxed);
    }
}

fn title(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Makes a toast window fully transparent and hides it, so not even one frame shows.
fn suppress(h: HWND) {
    if !title(h).starts_with("notificationtoasts_") {
        return;
    }
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex | (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize);
        let _ = SetLayeredWindowAttributes(h, Default::default(), 0, LWA_ALPHA);
        let _ = ShowWindow(h, SW_HIDE);
    }
    // Steam queues one toast per achievement; keep going while they arrive.
    HIDE_UNTIL.fetch_max(now_ms() + QUIET_MS, Ordering::Relaxed);
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, _event: u32, h: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    // OBJID_WINDOW / CHILDID_SELF: the window itself, not a control inside it.
    if id_object == 0 && id_child == 0 && active() {
        suppress(h);
    }
}

unsafe extern "system" fn on_enum(h: HWND, _: windows::Win32::Foundation::LPARAM) -> BOOL {
    if unsafe { IsWindowVisible(h) }.as_bool() {
        suppress(h);
    }
    BOOL(1)
}

/// Starts the watchers: a window-event hook that catches each toast as it is
/// created or titled, a polling fallback, and the Steam audio mute.
pub fn start_toast_hider() {
    restore_audio_from_last_run();
    std::thread::spawn(|| unsafe {
        let _hook = SetWinEventHook(
            EVENT_OBJECT_CREATE,
            EVENT_OBJECT_NAMECHANGE,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
    std::thread::spawn(|| {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut muted = false;
        loop {
            if active() {
                unsafe {
                    let _ = EnumWindows(Some(on_enum), Default::default());
                }
                set_steam_mute(true); // also catches audio sessions Steam opens mid-way
                muted = true;
                std::thread::sleep(Duration::from_millis(5));
            } else {
                if muted {
                    set_steam_mute(false);
                    muted = false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    });
}

/// Audio sessions this app muted, by session instance id. Persisted so a crash
/// mid-unlock cannot leave Steam muted for good.
static MUTED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn muted_file() -> std::path::PathBuf {
    crate::data_dir().join("muted_sessions.txt")
}

fn is_steam(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        let path = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
        ok && (path.ends_with("\\steamwebhelper.exe") || path.ends_with("\\steam.exe"))
    }
}

/// Mutes (or restores) Steam's audio sessions on the default output device.
/// Only unmutes sessions this app muted, never ones the user muted.
fn set_steam_mute(mute: bool) {
    let mut guard = MUTED.lock().unwrap();
    let set = guard.get_or_insert_with(HashSet::new);
    let r: windows::core::Result<()> = (|| unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
        let list = mgr.GetSessionEnumerator()?;
        for i in 0..list.GetCount()? {
            let ctl = list.GetSession(i)?;
            let ctl2: IAudioSessionControl2 = ctl.cast()?;
            let Ok(pid) = ctl2.GetProcessId() else { continue };
            if !is_steam(pid) {
                continue;
            }
            let id = ctl2.GetSessionInstanceIdentifier()?.to_string()?;
            let vol: ISimpleAudioVolume = ctl.cast()?;
            if mute {
                if !set.contains(&id) && !vol.GetMute()?.as_bool() {
                    vol.SetMute(true, std::ptr::null())?;
                    set.insert(id);
                }
            } else if set.remove(&id) {
                vol.SetMute(false, std::ptr::null())?;
            }
        }
        Ok(())
    })();
    let _ = r;
    if !mute {
        set.clear();
    }
    let _ = if set.is_empty() {
        std::fs::remove_file(muted_file())
    } else {
        std::fs::write(muted_file(), set.iter().cloned().collect::<Vec<_>>().join("\n"))
    };
}

fn restore_audio_from_last_run() {
    let Ok(text) = std::fs::read_to_string(muted_file()) else { return };
    std::thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        *MUTED.lock().unwrap() = Some(text.lines().map(String::from).collect());
        set_steam_mute(false);
    });
}

/// Called when the app closes: give Steam its sound back.
pub fn restore_audio_now() {
    let _ = std::thread::spawn(|| {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        set_steam_mute(false);
    })
    .join();
}

/// Full paths of all running processes, lowercase with backslashes.
pub fn process_paths() -> Vec<String> {
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, e.th32ProcessID) {
                let mut buf = [0u16; 512];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                    out.push(String::from_utf16_lossy(&buf[..len as usize]).to_lowercase());
                }
                let _ = CloseHandle(h);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}
