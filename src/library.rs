//! Finds the user's games from Steam's local files and fills in names from the store.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const SKIP: &[u32] = &[228980]; // Steamworks Common Redistributables

#[derive(Clone)]
pub struct Game {
    pub appid: u32,
    pub name: String,
    pub cover: Option<PathBuf>,
}

pub fn steam_dir() -> PathBuf {
    crate::win::reg_string(r"Software\Valve\Steam", "SteamPath")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\Steam"))
}

/// Value of the first `"key"  "value"` line in a VDF/ACF text file.
fn vdf_values<'a>(text: &'a str, key: &str) -> impl Iterator<Item = String> + 'a {
    let k = format!("\"{key}\"");
    text.lines().filter_map(move |l| {
        let rest = l.trim().strip_prefix(&k)?.trim();
        Some(rest.trim_matches('"').replace("\\\\", "\\"))
    })
}

fn find_file(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    for n in names {
        let direct = dir.join(n);
        if direct.exists() {
            return Some(direct);
        }
        for e in std::fs::read_dir(dir).ok()?.flatten() {
            let p = e.path().join(n);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

pub fn names_cache_path() -> PathBuf {
    crate::data_dir().join("names.json")
}

pub fn load_names() -> BTreeMap<u32, String> {
    std::fs::read_to_string(names_cache_path())
        .ok()
        .and_then(|s| serde_json::from_str::<BTreeMap<String, String>>(&s).ok())
        .map(|m| m.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect())
        .unwrap_or_default()
}

pub fn save_names(names: &BTreeMap<u32, String>) {
    let m: BTreeMap<String, &String> = names.iter().map(|(k, v)| (k.to_string(), v)).collect();
    let _ = std::fs::write(names_cache_path(), serde_json::to_string_pretty(&m).unwrap_or_default());
}

fn libraries(steam: &Path) -> Vec<PathBuf> {
    let folders = std::fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
    let mut libs: Vec<PathBuf> = vdf_values(&folders, "path").map(PathBuf::from).collect();
    libs.push(steam.to_path_buf());
    libs
}

/// Install folder of an installed game, from its appmanifest.
pub fn install_dir(appid: u32) -> Option<PathBuf> {
    libraries(&steam_dir()).into_iter().find_map(|lib| {
        let text = std::fs::read_to_string(lib.join(format!("steamapps/appmanifest_{appid}.acf"))).ok()?;
        let dir = vdf_values(&text, "installdir").next().filter(|d| !d.is_empty())?;
        Some(lib.join("steamapps/common").join(dir))
    })
}

pub fn scan(names: &BTreeMap<u32, String>) -> Vec<Game> {
    let steam = steam_dir();
    let mut found: BTreeMap<u32, String> = BTreeMap::new();

    for lib in libraries(&steam) {
        let Ok(rd) = std::fs::read_dir(lib.join("steamapps")) else { continue };
        for e in rd.flatten() {
            let f = e.file_name().to_string_lossy().to_string();
            if let Some(id) = f.strip_prefix("appmanifest_").and_then(|s| s.strip_suffix(".acf")).and_then(|s| s.parse().ok()) {
                let text = std::fs::read_to_string(e.path()).unwrap_or_default();
                found.insert(id, vdf_values(&text, "name").next().unwrap_or_default());
            }
        }
    }

    // Steam keeps artwork for every game in the library, installed or not.
    let cache = steam.join("appcache/librarycache");
    if let Ok(rd) = std::fs::read_dir(&cache) {
        for e in rd.flatten() {
            if let Ok(id) = e.file_name().to_string_lossy().parse::<u32>() {
                found.entry(id).or_default();
            }
        }
    }

    let mut games: Vec<Game> = found
        .into_iter()
        .filter(|(id, _)| !SKIP.contains(id))
        .filter_map(|(appid, local)| {
            let name = match names.get(&appid) {
                Some(n) if n.starts_with('\u{0}') => return None, // store says it is not a game
                Some(n) => n.clone(),
                None if !local.is_empty() => local,
                None => String::new(),
            };
            let cover = find_file(&cache.join(appid.to_string()), &["library_600x900.jpg", "library_capsule.jpg", "header.jpg"]);
            Some(Game { appid, name, cover })
        })
        .collect();
    games.sort_by_key(|g| g.name.to_lowercase());
    games
}

/// Store names in one request per batch. Non-games come back as "\0" so the list can hide them.
pub fn fetch_names(ids: &[u32]) -> Vec<(u32, String)> {
    let list: Vec<String> = ids.iter().map(|id| format!("{{\"appid\":{id}}}")).collect();
    let input = format!(
        "{{\"ids\":[{}],\"context\":{{\"language\":\"brazilian\",\"country_code\":\"BR\"}},\"data_request\":{{}}}}",
        list.join(",")
    );
    let body = ureq::get("https://api.steampowered.com/IStoreBrowseService/GetItems/v1/")
        .query("input_json", &input)
        .call()
        .ok()
        .and_then(|mut r| r.body_mut().read_to_string().ok())
        .unwrap_or_default();
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let Some(items) = v["response"]["store_items"].as_array() else { return Vec::new() };
    items
        .iter()
        .filter_map(|it| {
            let id = it["id"].as_u64()? as u32;
            // type 0 is a game; anything else (DLC, demo, tool, removed app) is hidden.
            let game = it["success"].as_u64() == Some(1) && it["type"].as_u64().unwrap_or(0) == 0;
            Some((id, if game { it["name"].as_str().unwrap_or_default().to_string() } else { "\u{0}".into() }))
        })
        .collect()
}

/// Downloads the cover from Steam's CDN when the local cache only has hashed file names.
pub fn download_cover(appid: u32) -> Option<PathBuf> {
    let dir = crate::data_dir().join("covers");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{appid}.jpg"));
    if path.exists() {
        return Some(path);
    }
    for file in ["library_600x900.jpg", "header.jpg"] {
        let url = format!("https://shared.cloudflare.steamstatic.com/store_item_assets/steam/apps/{appid}/{file}");
        let Ok(mut r) = ureq::get(&url).call() else { continue };
        let Ok(bytes) = r.body_mut().read_to_vec() else { continue };
        if std::fs::write(&path, bytes).is_ok() {
            return Some(path);
        }
    }
    None
}
