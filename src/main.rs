#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod library;
mod quiet;
mod steam;
mod win;

use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join("SteamFarm");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn main() {
    if let Some(mode) = std::env::args().nth(1).filter(|a| a.starts_with("--")) {
        std::process::exit(steam::run_child(&mode));
    }
    app::run();
}

#[cfg(test)]
mod tests {
    use crate::steam::Achievement;

    #[test]
    fn achievement_line_roundtrip() {
        let a = Achievement { api: "ACH_1".into(), title: "Tab\there".into(), desc: "d".into(), hidden: true, unlocked: true, time: 42, protected: true };
        let b = Achievement::from_line(&a.to_line()).unwrap();
        assert_eq!((b.api.as_str(), b.title.as_str(), b.hidden, b.unlocked, b.time, b.protected), ("ACH_1", "Tab here", true, true, 42, true));
    }
}
