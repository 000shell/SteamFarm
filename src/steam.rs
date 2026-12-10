//! Steamworks flat API, loaded at runtime. Every function here runs in a child
//! process started with SteamAppId set: one process can only "be" one game.

use libloading::Library;
use std::ffi::{CStr, CString, c_char, c_void};
use std::io::{BufRead, Read};
use std::path::PathBuf;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const DLL: &[u8] = include_bytes!("../assets/steam_api64.dll");
const USER_STATS_RECEIVED: i32 = 1101;
const USER_STATS_STORED: i32 = 1102;

#[repr(C)]
struct CallbackMsg {
    user: i32,
    id: i32,
    param: *const u8,
    size: i32,
}

struct Api {
    lib: Library,
    stats: *mut c_void,
    pipe: i32,
}

/// Writes the embedded DLL next to the app data so the exe stays a single file.
fn dll_path() -> Result<PathBuf, String> {
    let dir = crate::data_dir();
    let path = dir.join("steam_api64.dll");
    let same = std::fs::metadata(&path).map(|m| m.len() == DLL.len() as u64).unwrap_or(false);
    if !same {
        std::fs::write(&path, DLL).map_err(|e| format!("write dll: {e}"))?;
    }
    Ok(path)
}

impl Api {
    fn init() -> Result<Api, String> {
        unsafe {
            let lib = Library::new(dll_path()?).map_err(|e| format!("load dll: {e}"))?;
            let init: libloading::Symbol<unsafe extern "C" fn(*mut c_char) -> i32> =
                lib.get(b"SteamAPI_InitFlat").map_err(|e| e.to_string())?;
            let mut err = [0 as c_char; 1024];
            let r = init(err.as_mut_ptr());
            if r != 0 {
                let msg = CStr::from_ptr(err.as_ptr()).to_string_lossy();
                return Err(match r {
                    2 => "Steam is not running".into(),
                    _ => format!("SteamAPI_InitFlat {r}: {msg}"),
                });
            }
            lib.get::<unsafe extern "C" fn()>(b"SteamAPI_ManualDispatch_Init").map_err(|e| e.to_string())?();
            let pipe = lib.get::<unsafe extern "C" fn() -> i32>(b"SteamAPI_GetHSteamPipe").map_err(|e| e.to_string())?();
            let stats = lib
                .get::<unsafe extern "C" fn() -> *mut c_void>(b"SteamAPI_SteamUserStats_v013")
                .map_err(|e| e.to_string())?();
            if stats.is_null() {
                return Err("ISteamUserStats unavailable".into());
            }
            Ok(Api { lib, stats, pipe })
        }
    }

    fn sym<T>(&self, name: &[u8]) -> libloading::Symbol<'_, T> {
        unsafe { self.lib.get(name).expect("missing export in steam_api64.dll") }
    }

    /// Pumps callbacks until `want` arrives (returns its EResult) or the timeout ends.
    fn wait_for(&self, want: i32, timeout: Duration) -> Option<i32> {
        let run_frame = self.sym::<unsafe extern "C" fn(i32)>(b"SteamAPI_ManualDispatch_RunFrame");
        let next = self.sym::<unsafe extern "C" fn(i32, *mut CallbackMsg) -> bool>(b"SteamAPI_ManualDispatch_GetNextCallback");
        let free = self.sym::<unsafe extern "C" fn(i32)>(b"SteamAPI_ManualDispatch_FreeLastCallback");
        let num = self.sym::<unsafe extern "C" fn(*mut c_void) -> u32>(b"SteamAPI_ISteamUserStats_GetNumAchievements");
        let start = Instant::now();
        while start.elapsed() < timeout {
            // Steam skips UserStatsReceived when it already has the stats cached.
            if want == USER_STATS_RECEIVED && unsafe { num(self.stats) } > 0 {
                return Some(1);
            }
            unsafe {
                run_frame(self.pipe);
                let mut msg = CallbackMsg { user: 0, id: 0, param: std::ptr::null(), size: 0 };
                while next(self.pipe, &mut msg) {
                    let mut result = None;
                    // UserStatsReceived_t / UserStatsStored_t: u64 game id, then i32 EResult.
                    if msg.id == want && msg.size >= 12 {
                        result = Some(i32::from_le_bytes(*(msg.param.add(8) as *const [u8; 4])));
                    }
                    free(self.pipe);
                    if result.is_some() {
                        return result;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    fn achievements(&self) -> Vec<Achievement> {
        let num = self.sym::<unsafe extern "C" fn(*mut c_void) -> u32>(b"SteamAPI_ISteamUserStats_GetNumAchievements");
        let name = self.sym::<unsafe extern "C" fn(*mut c_void, u32) -> *const c_char>(b"SteamAPI_ISteamUserStats_GetAchievementName");
        let attr = self.sym::<unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> *const c_char>(
            b"SteamAPI_ISteamUserStats_GetAchievementDisplayAttribute",
        );
        let get = self.sym::<unsafe extern "C" fn(*mut c_void, *const c_char, *mut bool, *mut u32) -> bool>(
            b"SteamAPI_ISteamUserStats_GetAchievementAndUnlockTime",
        );
        let text = |p: *const c_char| if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() };
        let perms = schema_permissions();
        let mut out = Vec::new();
        unsafe {
            for i in 0..num(self.stats) {
                let api_ptr = name(self.stats, i);
                let api = text(api_ptr);
                let (mut done, mut time) = (false, 0u32);
                get(self.stats, api_ptr, &mut done, &mut time);
                out.push(Achievement {
                    title: text(attr(self.stats, api_ptr, c"name".as_ptr())),
                    desc: text(attr(self.stats, api_ptr, c"desc".as_ptr())),
                    hidden: text(attr(self.stats, api_ptr, c"hidden".as_ptr())) == "1",
                    protected: perms.get(&api).is_some_and(|p| p & 3 != 0),
                    api,
                    unlocked: done,
                    time,
                });
            }
        }
        out
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        unsafe { self.sym::<unsafe extern "C" fn()>(b"SteamAPI_Shutdown")() };
    }
}

#[derive(Clone, Debug)]
pub struct Achievement {
    pub api: String,
    pub title: String,
    pub desc: String,
    pub hidden: bool,
    pub unlocked: bool,
    pub time: u32,
    /// Only the game's own servers may set it; the client API refuses.
    pub protected: bool,
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

impl Achievement {
    pub fn to_line(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            clean(&self.api),
            self.unlocked as u8,
            self.time,
            self.hidden as u8,
            self.protected as u8,
            clean(&self.title),
            clean(&self.desc)
        )
    }
    pub fn from_line(l: &str) -> Option<Achievement> {
        let f: Vec<&str> = l.splitn(7, '\t').collect();
        (f.len() == 7).then(|| Achievement {
            api: f[0].into(),
            unlocked: f[1] == "1",
            time: f[2].parse().unwrap_or(0),
            hidden: f[3] == "1",
            protected: f[4] == "1",
            title: f[5].into(),
            desc: f[6].into(),
        })
    }
}

/// Ok(false): the game has no stats or achievements on Steam (EResult 2, or no answer).
fn load_stats(api: &Api) -> Result<bool, String> {
    match api.wait_for(USER_STATS_RECEIVED, Duration::from_secs(10)) {
        Some(1) => Ok(true),
        Some(2) | None => Ok(false),
        Some(r) => Err(format!("stats did not load (EResult {r}); is the game on your account?")),
    }
}

/// Child modes. Each returns the process exit code.
pub fn run_child(mode: &str) -> i32 {
    let res = match mode {
        "--idle" => idle(),
        "--ach-list" => list(),
        "--ach-apply" => apply(),
        "--ach-unlock-all" => unlock_all(),
        _ => Err(format!("unknown mode {mode}")),
    };
    match res {
        Ok(()) => 0,
        Err(e) => {
            println!("ERR\t{e}");
            1
        }
    }
}

fn idle() -> Result<(), String> {
    let _api = Api::init()?;
    println!("OK");
    // The parent holds our stdin: EOF means it closed or died, so stop farming.
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
    Ok(())
}

fn list() -> Result<(), String> {
    let api = Api::init()?;
    if !load_stats(&api)? {
        return Ok(());
    }
    for a in api.achievements() {
        println!("{}", a.to_line());
    }
    Ok(())
}

/// Reads "1 api_name" (unlock) or "0 api_name" (lock) lines from stdin.
fn apply() -> Result<(), String> {
    let api = Api::init()?;
    if !load_stats(&api)? {
        return Err("this game has no achievements".into());
    }
    let set = api.sym::<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>(b"SteamAPI_ISteamUserStats_SetAchievement");
    let clear = api.sym::<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>(b"SteamAPI_ISteamUserStats_ClearAchievement");
    let store = api.sym::<unsafe extern "C" fn(*mut c_void) -> bool>(b"SteamAPI_ISteamUserStats_StoreStats");
    let (mut changed, mut asked) = (0, 0);
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Some((op, name)) = line.split_once(' ') else { continue };
        let Ok(c) = CString::new(name) else { continue };
        asked += 1;
        let ok = unsafe { if op == "1" { set(api.stats, c.as_ptr()) } else { clear(api.stats, c.as_ptr()) } };
        changed += ok as u32;
    }
    if asked > 0 && changed == 0 {
        return Err("Steam refused: these achievements are protected and only the game can change them".into());
    }
    if !unsafe { store(api.stats) } {
        return Err("StoreStats failed".into());
    }
    match api.wait_for(USER_STATS_STORED, Duration::from_secs(15)) {
        Some(1) | None => {
            println!("OK\t{changed}");
            Ok(())
        }
        Some(r) => Err(format!("Steam refused to save (EResult {r})")),
    }
}

/// Unlocks every locked achievement of the game. Prints "OK\t<count>"; 0 when it has none.
fn unlock_all() -> Result<(), String> {
    let api = Api::init()?;
    if !load_stats(&api)? {
        println!("OK\t0");
        return Ok(());
    }
    let set = api.sym::<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>(b"SteamAPI_ISteamUserStats_SetAchievement");
    let store = api.sym::<unsafe extern "C" fn(*mut c_void) -> bool>(b"SteamAPI_ISteamUserStats_StoreStats");
    let mut changed = 0;
    for a in api.achievements().into_iter().filter(|a| !a.unlocked && !a.protected) {
        let Ok(c) = CString::new(a.api) else { continue };
        changed += unsafe { set(api.stats, c.as_ptr()) } as u32;
    }
    if changed > 0 {
        if !unsafe { store(api.stats) } {
            return Err("StoreStats failed".into());
        }
        if let Some(r) = api.wait_for(USER_STATS_STORED, Duration::from_secs(15)).filter(|r| *r != 1) {
            return Err(format!("Steam refused to save (EResult {r})"));
        }
    }
    println!("OK\t{changed}");
    Ok(())
}

/// Achievement API name -> "permission" from Steam's cached stats schema
/// (appcache/stats/UserGameStatsSchema_<appid>.bin, binary KeyValues).
fn schema_permissions() -> HashMap<String, i64> {
    let appid = std::env::var("SteamAppId").unwrap_or_default();
    let path = crate::library::steam_dir().join(format!("appcache/stats/UserGameStatsSchema_{appid}.bin"));
    let mut out = HashMap::new();
    if let Ok(bytes) = std::fs::read(path) {
        let mut i = 0;
        if let Some(root) = parse_kv(&bytes, &mut i) {
            walk_permissions(&root, 0, &mut out);
        }
    }
    out
}

enum Kv {
    Node(Vec<(String, Kv)>),
    Str(String),
    Int(i64),
    Other,
}

fn cstr(b: &[u8], i: &mut usize) -> Option<String> {
    let end = *i + b.get(*i..)?.iter().position(|&c| c == 0)?;
    let s = String::from_utf8_lossy(&b[*i..end]).into_owned();
    *i = end + 1;
    Some(s)
}

fn take<const N: usize>(b: &[u8], i: &mut usize) -> Option<[u8; N]> {
    let v = b.get(*i..*i + N)?.try_into().ok()?;
    *i += N;
    Some(v)
}

/// Parses entries until an end marker (8) or the end of the data.
fn parse_kv(b: &[u8], i: &mut usize) -> Option<Kv> {
    let mut items = Vec::new();
    while let Some(&t) = b.get(*i) {
        *i += 1;
        if t == 8 {
            break;
        }
        let key = cstr(b, i)?;
        let v = match t {
            0 => parse_kv(b, i)?,
            1 => Kv::Str(cstr(b, i)?),
            2 => Kv::Int(i32::from_le_bytes(take::<4>(b, i)?) as i64),
            3 | 4 | 6 => take::<4>(b, i).map(|_| Kv::Other)?,
            7 => Kv::Int(u64::from_le_bytes(take::<8>(b, i)?) as i64),
            10 => Kv::Int(i64::from_le_bytes(take::<8>(b, i)?)),
            _ => return None,
        };
        items.push((key, v));
    }
    Some(Kv::Node(items))
}

/// A stat's permission applies to the achievement bits under it.
fn walk_permissions(node: &Kv, inherited: i64, out: &mut HashMap<String, i64>) {
    let Kv::Node(items) = node else { return };
    let get = |k: &str| items.iter().find(|(key, _)| key.eq_ignore_ascii_case(k)).map(|(_, v)| v);
    let perm = match get("permission") {
        Some(Kv::Int(p)) => *p,
        _ => inherited,
    };
    if let Some(Kv::Str(name)) = get("name") {
        out.insert(name.clone(), perm);
    }
    for (_, v) in items {
        walk_permissions(v, perm, out);
    }
}
