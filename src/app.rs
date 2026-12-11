use crate::library::{self, Game};
use crate::steam::Achievement;
use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, Vec2};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
use crate::quiet;
use crate::win::{self, HIDE_TOASTS};

fn hide_toasts_flag() -> std::path::PathBuf {
    crate::data_dir().join("hide_toasts")
}
const MAX_IDLE: usize = 32; // Steam only counts 32 games at once
const BG: Color32 = Color32::from_rgb(13, 15, 20);
const PANEL: Color32 = Color32::from_rgb(21, 24, 31);
const CARD: Color32 = Color32::from_rgb(28, 32, 41);
const ACCENT: Color32 = Color32::from_rgb(92, 214, 160);
const MUTED: Color32 = Color32::from_rgb(130, 138, 155);
const DANGER: Color32 = Color32::from_rgb(235, 100, 100);

enum Msg {
    Name(u32, String),
    IdleFailed(u32, String),
    Achievements(u32, Result<Vec<Achievement>, String>),
    Applied(u32, Result<String, String>),
    Cover(u32, Option<egui::ColorImage>),
    UnlockedAll(u32, Result<String, String>),
    Bulk { done: usize, total: usize, unlocked: u64, failed: usize },
}

struct Idle {
    child: Option<Child>,         // None while Steam has stopped it (paused)
    since: Instant,
    paused: Option<Instant>,      // when the idle stopped without us
    game_seen: Option<Instant>,   // last time the real game was running
    game_dir: Option<String>,     // install folder, to spot the real game
    resumed: bool,
}

const RESUME_AFTER: u64 = 20;
const GAME_GONE_FOR: u64 = 10;

enum AchState {
    Loading,
    Failed(String),
    Ready { list: Vec<Achievement>, wanted: Vec<bool> },
}

pub struct App {
    games: Vec<Game>,
    names: BTreeMap<u32, String>,
    idling: HashMap<u32, Idle>,
    selected: Option<u32>,
    ach: Option<(u32, AchState)>,
    applying: bool,
    search: String,
    add_id: String,
    toast: Option<(String, bool, Instant)>,
    confirm_bulk: bool,
    close_apps: Option<Vec<(quiet::OpenApp, bool)>>,
    awake: bool,
    last_watch: Instant,
    bulk: Option<(usize, usize, u64, usize)>, // done, total, unlocked, failed
    covers: HashMap<u32, Option<egui::TextureHandle>>, // None = decoding
    cover_tx: Sender<(u32, Option<std::path::PathBuf>)>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
}

fn child(mode: &str, appid: u32) -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .arg(mode)
        .env("SteamAppId", appid.to_string())
        .env("SteamGameId", appid.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
}

/// Runs a short-lived child, feeds it `input`, returns its stdout lines or its ERR text.
fn run_once(mode: &str, appid: u32, input: String) -> Result<Vec<String>, String> {
    let mut c = child(mode, appid).map_err(|e| e.to_string())?;
    let mut stdin = c.stdin.take().unwrap();
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    let out = c.wait_with_output().map_err(|e| e.to_string())?;
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect();
    match lines.iter().find_map(|l| l.strip_prefix("ERR\t")) {
        Some(e) => Err(e.to_string()),
        None => Ok(lines),
    }
}

fn fmt_dur(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

fn fmt_date(unix: u32) -> String {
    // Civil date from days since 1970 (Howard Hinnant's algorithm), UTC.
    let z = unix as i64 / 86400 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{d:02}/{m:02}/{y}")
}

pub fn run() {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1180.0, 760.0]).with_min_inner_size([820.0, 520.0]).with_title("SteamFarm"),
        ..Default::default()
    };
    let _ = eframe::run_native("SteamFarm", options, Box::new(|cc| Ok(Box::new(App::new(cc)))));
}

impl App {
    fn new(cc: &eframe::CreationContext) -> App {
        style(&cc.egui_ctx);
        HIDE_TOASTS.store(hide_toasts_flag().exists(), std::sync::atomic::Ordering::Relaxed);
        win::start_toast_hider();
        quiet::set_cpu_cap(false); // undo a cap left by a crash
        let (tx, rx) = channel();
        let names = library::load_names();
        let games = library::scan(&names);
        let cover_tx = cover_worker(tx.clone(), cc.egui_ctx.clone());
        let app = App {
            games,
            names,
            idling: HashMap::new(),
            selected: None,
            ach: None,
            applying: false,
            search: String::new(),
            add_id: String::new(),
            toast: None,
            confirm_bulk: false,
            close_apps: None,
            awake: false,
            last_watch: Instant::now(),
            bulk: None,
            covers: HashMap::new(),
            cover_tx,
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
        };
        app.fetch_missing_names();
        app
    }

    fn fetch_missing_names(&self) {
        let missing: Vec<u32> = self.games.iter().filter(|g| g.name.is_empty()).map(|g| g.appid).collect();
        if missing.is_empty() {
            return;
        }
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            for chunk in missing.chunks(50) {
                for (id, n) in library::fetch_names(chunk) {
                    let _ = tx.send(Msg::Name(id, n));
                }
                ctx.request_repaint();
            }
        });
    }

    fn notify(&mut self, text: impl Into<String>, ok: bool) {
        self.toast = Some((text.into(), ok, Instant::now()));
    }

    fn start_idle(&mut self, appid: u32) {
        if self.idling.contains_key(&appid) {
            return;
        }
        if self.idling.len() >= MAX_IDLE {
            return self.notify(format!("Steam counts at most {MAX_IDLE} games at once"), false);
        }
        match self.spawn_idle(appid) {
            Ok(c) => {
                let game_dir = library::install_dir(appid).map(|p| p.to_string_lossy().to_lowercase().replace('/', "\\") + "\\");
                self.idling.insert(appid, Idle { child: Some(c), since: Instant::now(), paused: None, game_seen: None, game_dir, resumed: false });
            }
            Err(e) => self.notify(format!("Could not start: {e}"), false),
        }
    }

    fn spawn_idle(&self, appid: u32) -> std::io::Result<Child> {
        let mut c = child("--idle", appid)?;
        let out = c.stdout.take().unwrap();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = BufReader::new(out).read_line(&mut line);
            if !line.starts_with("OK") {
                let e = line.strip_prefix("ERR\t").unwrap_or("process exited").trim().to_string();
                let _ = tx.send(Msg::IdleFailed(appid, e));
                ctx.request_repaint();
            }
        });
        Ok(c)
    }

    fn stop_idle(&mut self, appid: u32) {
        if let Some(mut i) = self.idling.remove(&appid) {
            if let Some(mut c) = i.child.take() {
                drop(c.stdin.take()); // child exits on stdin EOF
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    /// Steam stops an idle when you press Stop or launch the real game. Notice that,
    /// wait until the game is closed, then idle again.
    fn watch_idles(&mut self) {
        if self.last_watch.elapsed().as_secs() < 2 || self.idling.is_empty() {
            return;
        }
        self.last_watch = Instant::now();
        let mut procs: Option<Vec<String>> = None;
        let mut resume = Vec::new();
        for (&appid, i) in self.idling.iter_mut() {
            if let Some(c) = i.child.as_mut() {
                if matches!(c.try_wait(), Ok(Some(_))) {
                    i.child = None;
                    i.paused = Some(Instant::now());
                }
                continue;
            }
            let Some(paused) = i.paused else { continue };
            if let Some(dir) = &i.game_dir {
                if procs.get_or_insert_with(win::process_paths).iter().any(|p| p.starts_with(dir.as_str())) {
                    i.game_seen = Some(Instant::now());
                    continue;
                }
            }
            // Give the game time to start after Stop, and Steam time to see it closed.
            if paused.elapsed().as_secs() >= RESUME_AFTER && i.game_seen.is_none_or(|t| t.elapsed().as_secs() >= GAME_GONE_FOR) {
                resume.push(appid);
            }
        }
        for appid in resume {
            match self.spawn_idle(appid) {
                Ok(c) => {
                    if let Some(i) = self.idling.get_mut(&appid) {
                        *i = Idle { child: Some(c), since: Instant::now(), paused: None, game_seen: None, game_dir: i.game_dir.take(), resumed: true };
                    }
                }
                Err(_) => {
                    if let Some(i) = self.idling.get_mut(&appid) {
                        i.paused = Some(Instant::now()); // try again later
                    }
                }
            }
        }
    }

    fn load_achievements(&mut self, appid: u32) {
        self.ach = Some((appid, AchState::Loading));
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = run_once("--ach-list", appid, String::new()).map(|l| l.iter().filter_map(|l| Achievement::from_line(l)).collect());
            let _ = tx.send(Msg::Achievements(appid, r));
            ctx.request_repaint();
        });
    }

    fn apply(&mut self) {
        let Some((appid, AchState::Ready { list, wanted })) = &self.ach else { return };
        let input: String = list
            .iter()
            .zip(wanted)
            .filter(|(a, w)| a.unlocked != **w)
            .map(|(a, w)| format!("{} {}\n", *w as u8, a.api))
            .collect();
        if input.is_empty() {
            return self.notify("Nothing to change", true);
        }
        self.applying = true;
        win::expect_toasts();
        let (appid, tx, ctx) = (*appid, self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = run_once("--ach-apply", appid, input).map(|l| l.iter().find_map(|l| l.strip_prefix("OK\t")).unwrap_or("0").to_string());
            let _ = tx.send(Msg::Applied(appid, r));
            ctx.request_repaint();
        });
    }

    fn handle_messages(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Cover(id, img) => {
                    if let Some(i) = img {
                        let tex = self.ctx.load_texture(format!("cover{id}"), i, egui::TextureOptions::LINEAR);
                        self.covers.insert(id, Some(tex));
                    }
                }
                Msg::Name(id, n) => {
                    self.names.insert(id, n.clone());
                    library::save_names(&self.names);
                    if n.starts_with('\u{0}') {
                        if self.selected != Some(id) {
                            self.games.retain(|g| g.appid != id);
                        }
                    } else if let Some(g) = self.games.iter_mut().find(|g| g.appid == id) {
                        g.name = n;
                    }
                    self.games.sort_by_key(|g| (g.name.is_empty(), g.name.to_lowercase()));
                }
                Msg::IdleFailed(id, e) => match self.idling.get_mut(&id).filter(|i| i.resumed) {
                    // An automatic restart failed (Steam busy or offline): stay paused and retry.
                    Some(i) => {
                        if let Some(mut c) = i.child.take() {
                            let _ = c.kill();
                            let _ = c.wait();
                        }
                        i.paused = Some(Instant::now());
                    }
                    None => {
                        self.stop_idle(id);
                        self.notify(format!("{id}: {e}"), false);
                    }
                },
                Msg::Achievements(id, r) => {
                    if self.ach.as_ref().is_some_and(|(a, _)| *a == id) {
                        self.ach = Some((
                            id,
                            match r {
                                Ok(list) => AchState::Ready { wanted: list.iter().map(|a| a.unlocked).collect(), list },
                                Err(e) => AchState::Failed(e),
                            },
                        ));
                    }
                }
                Msg::UnlockedAll(id, r) => {
                    self.applying = false;
                    match r {
                        Ok(n) => self.notify(format!("{n} achievement(s) unlocked"), true),
                        Err(e) => self.notify(e, false),
                    }
                    if self.selected == Some(id) {
                        self.load_achievements(id);
                    }
                }
                Msg::Bulk { done, total, unlocked, failed } => {
                    if done == total {
                        self.bulk = None;
                        self.notify(format!("{unlocked} achievement(s) unlocked across {total} games ({failed} without achievements or failed)"), true);
                        if let Some(id) = self.selected {
                            self.load_achievements(id);
                        }
                    } else {
                        self.bulk = Some((done, total, unlocked, failed));
                    }
                }
                Msg::Applied(id, r) => {
                    self.applying = false;
                    match r {
                        Ok(n) => self.notify(format!("{n} achievement(s) changed"), true),
                        Err(e) => self.notify(e, false),
                    }
                    self.load_achievements(id);
                }
            }
        }
    }

    fn name_of(&self, appid: u32) -> String {
        self.games.iter().find(|g| g.appid == appid).map(|g| g.name.clone()).filter(|n| !n.is_empty()).unwrap_or(format!("App {appid}"))
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        // Row 1: brand and credits on the left, search and add on the right.
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new("SteamFarm").size(22.0).strong().color(ACCENT));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(RichText::new("by").size(11.0).color(MUTED));
                    ui.label(RichText::new("mzeera").size(11.0).strong().color(Color32::from_gray(210)));
                    ui.label(RichText::new("   Discord").size(11.0).color(MUTED));
                    ui.label(RichText::new("8gwg").size(11.0).strong().color(Color32::from_gray(210)));
                });
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let add = ui.button("Add").clicked();
                ui.add(egui::TextEdit::singleline(&mut self.add_id).hint_text("AppID").desired_width(80.0));
                ui.add_space(8.0);
                let w = ui.available_width().clamp(120.0, 320.0);
                ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search games").desired_width(w));
                if add {
                    match self.add_id.trim().parse::<u32>() {
                        Ok(id) if !self.games.iter().any(|g| g.appid == id) => {
                            self.games.insert(0, Game { appid: id, name: String::new(), cover: None });
                            self.fetch_missing_names();
                            self.selected = Some(id);
                            self.add_id.clear();
                        }
                        Ok(id) => self.selected = Some(id),
                        Err(_) => self.notify("Invalid AppID", false),
                    }
                }
            });
        });
        ui.add_space(8.0);
        // Row 2: actions, left to right, wrapping instead of overlapping on narrow windows.
        ui.horizontal_wrapped(|ui| {
            let color = if self.idling.is_empty() { MUTED } else { ACCENT };
            ui.label(RichText::new(format!("Idling {}/{MAX_IDLE}", self.idling.len())).color(color));
            if ui.button("Idle all").clicked() {
                self.idle_all();
            }
            if ui.add_enabled(!self.idling.is_empty(), egui::Button::new(RichText::new("Stop all").color(DANGER))).clicked() {
                self.stop_all();
            }
            ui.separator();
            if ui.add_enabled(self.bulk.is_none(), egui::Button::new("Unlock achievements in every game")).clicked() {
                self.confirm_bulk = true;
            }
            if let Some((done, total, _, _)) = self.bulk {
                ui.spinner();
                ui.label(RichText::new(format!("Unlocking {done}/{total}")).color(ACCENT));
            }
            ui.separator();
            ui.menu_button("Quiet mode", |ui| {
                let mut cap = quiet::cpu_capped();
                if ui.checkbox(&mut cap, format!("Limit CPU to {}% (slower fans)", quiet::CPU_CAP)).changed() && !quiet::set_cpu_cap(cap) {
                    self.notify("Could not change the power plan", false);
                }
                if ui.button("Close other apps...").clicked() {
                    self.close_apps = Some(quiet::open_apps().into_iter().map(|a| (a, true)).collect());
                    ui.close();
                }
                if ui.button("Turn screen off").clicked() {
                    quiet::screen_off();
                    ui.close();
                }
                ui.label(RichText::new("While games idle, the PC does not go to sleep.").size(11.0).color(MUTED));
            });
            let mut hide = HIDE_TOASTS.load(std::sync::atomic::Ordering::Relaxed);
            if ui.checkbox(&mut hide, "Hide achievement popups").changed() {
                HIDE_TOASTS.store(hide, std::sync::atomic::Ordering::Relaxed);
                let _ = if hide { std::fs::write(hide_toasts_flag(), "") } else { std::fs::remove_file(hide_toasts_flag()) };
            }
        });
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
        let q = self.search.to_lowercase();
        let shown: Vec<Game> = self
            .games
            .iter()
            .filter(|g| q.is_empty() || g.name.to_lowercase().contains(&q) || g.appid.to_string().contains(&q))
            .cloned()
            .collect();
        let card = Vec2::new(132.0, 236.0);
        let cols = ((ui.available_width() + 12.0) / (card.x + 12.0)).floor().max(1.0) as usize;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for row in shown.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    for g in row {
                        self.card(ui, g, card);
                    }
                });
                ui.add_space(12.0);
            }
            if shown.is_empty() {
                ui.label(RichText::new("No games found. Add one by AppID.").color(MUTED));
            }
        });
    }

    fn card(&mut self, ui: &mut egui::Ui, g: &Game, size: Vec2) {
        let idle = self.idling.get(&g.appid).map(|i| i.since.elapsed().as_secs());
        let paused = self.idling.get(&g.appid).is_some_and(|i| i.child.is_none());
        let selected = self.selected == Some(g.appid);
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
        let painter = ui.painter_at(rect);
        let hovered = resp.hovered();
        let border = if selected { ACCENT } else if hovered { MUTED } else { Color32::TRANSPARENT };
        painter.rect_filled(rect, CornerRadius::same(10), CARD);
        let cover = egui::Rect::from_min_size(rect.min, Vec2::new(size.x, size.x * 1.5));
        if !self.covers.contains_key(&g.appid) {
            self.covers.insert(g.appid, None);
            let _ = self.cover_tx.send((g.appid, g.cover.clone()));
        }
        match self.covers.get(&g.appid) {
            Some(Some(tex)) => {
                egui::Image::from_texture(tex)
                    .corner_radius(CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 })
                    .paint_at(ui, cover);
            }
            _ => {
                painter.rect_filled(cover, CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, PANEL);
                painter.text(cover.center(), egui::Align2::CENTER_CENTER, g.appid.to_string(), egui::FontId::monospace(13.0), MUTED);
            }
        }
        if let Some(secs) = idle {
            let badge = egui::Rect::from_min_size(cover.min + Vec2::new(6.0, 6.0), Vec2::new(78.0, 20.0));
            let (fill, text) = if paused { (MUTED, "PAUSED".to_string()) } else { (ACCENT, fmt_dur(secs)) };
            painter.rect_filled(badge, CornerRadius::same(6), fill);
            painter.text(badge.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::monospace(12.0), BG);
        }
        let name = if g.name.is_empty() { format!("App {}", g.appid) } else { g.name.clone() };
        let text_rect = egui::Rect::from_min_max(egui::pos2(rect.min.x + 8.0, cover.max.y + 6.0), rect.max - Vec2::new(8.0, 4.0));
        let galley = painter.layout(name, egui::FontId::proportional(13.0), Color32::from_gray(225), text_rect.width());
        painter.with_clip_rect(text_rect).galley(text_rect.min, galley, Color32::WHITE);
        painter.rect_stroke(rect, CornerRadius::same(10), Stroke::new(2.0, border), egui::StrokeKind::Inside);
        if resp.clicked() {
            self.selected = Some(g.appid);
            if !self.ach.as_ref().is_some_and(|(a, _)| *a == g.appid) {
                self.load_achievements(g.appid);
            }
        }
        if resp.double_clicked() {
            if idle.is_some() { self.stop_idle(g.appid) } else { self.start_idle(g.appid) }
        }
    }

    fn details(&mut self, ui: &mut egui::Ui, appid: u32) {
        ui.add_space(8.0);
        ui.label(RichText::new(self.name_of(appid)).size(22.0).strong());
        ui.label(RichText::new(format!("AppID {appid}")).color(MUTED));
        ui.add_space(10.0);

        let idle = self.idling.get(&appid).map(|i| i.since.elapsed().as_secs());
        let paused = self.idling.get(&appid).is_some_and(|i| i.child.is_none());
        let (label, fill) = match idle {
            Some(_) if paused => ("Stop idling   (paused)".to_string(), DANGER),
            Some(s) => (format!("Stop idling   {}", fmt_dur(s)), DANGER),
            None => ("Idle this game".to_string(), ACCENT),
        };
        let btn = egui::Button::new(RichText::new(label).size(16.0).color(BG).strong()).fill(fill).corner_radius(8);
        if ui.add_sized([ui.available_width(), 40.0], btn).clicked() {
            if idle.is_some() { self.stop_idle(appid) } else { self.start_idle(appid) }
        }
        if paused {
            ui.label(RichText::new("Steam stopped this idle, or the game is running. It starts again by itself after the game is closed.").color(MUTED));
        }
        ui.add_space(14.0);
        ui.separator();

        let mut reload = false;
        let mut apply = false;
        let mut unlock_all = false;
        let applying = self.applying;
        match self.ach.as_mut().filter(|(a, _)| *a == appid).map(|(_, s)| s) {
            None => {
                if ui.button("Load achievements").clicked() {
                    reload = true;
                }
            }
            Some(AchState::Loading) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading achievements...");
                });
            }
            Some(AchState::Failed(e)) => {
                ui.label(RichText::new(format!("Error: {e}")).color(DANGER));
                reload = ui.button("Retry").clicked();
            }
            Some(AchState::Ready { list, wanted }) if list.is_empty() => {
                ui.label(RichText::new("This game has no achievements.").color(MUTED));
                let _ = wanted;
            }
            Some(AchState::Ready { list, wanted }) => {
                let done = list.iter().filter(|a| a.unlocked).count();
                let locked_protected = list.iter().filter(|a| a.protected && !a.unlocked).count();
                let unlockable = list.len() - done - locked_protected;
                let pending = list.iter().zip(wanted.iter()).filter(|(a, w)| a.unlocked != **w).count();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Achievements").size(16.0).strong());
                    ui.label(RichText::new(format!("{done}/{}", list.len())).color(ACCENT));
                });
                ui.add(egui::ProgressBar::new(done as f32 / list.len() as f32).fill(ACCENT).desired_height(6.0));
                ui.add_space(6.0);
                if locked_protected > 0 {
                    ui.label(
                        RichText::new(format!("{locked_protected} locked achievement(s) are protected: Steam only lets the game itself unlock them."))
                            .size(12.0)
                            .color(DANGER),
                    );
                    ui.add_space(4.0);
                }
                if unlockable > 0 {
                    let b = egui::Button::new(RichText::new(format!("Unlock all {unlockable} remaining")).color(BG).strong()).fill(ACCENT).corner_radius(6);
                    if ui.add_enabled_ui(!applying, |ui| ui.add_sized([ui.available_width(), 30.0], b)).inner.clicked() {
                        unlock_all = true;
                    }
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    if ui.button("Check all").clicked() {
                        wanted.iter_mut().zip(list.iter()).filter(|(_, a)| !a.protected).for_each(|(w, _)| *w = true);
                    }
                    if ui.button("Uncheck all").clicked() {
                        wanted.iter_mut().zip(list.iter()).filter(|(_, a)| !a.protected).for_each(|(w, _)| *w = false);
                    }
                    if ui.button("Reset").clicked() {
                        wanted.iter_mut().zip(list.iter()).for_each(|(w, a)| *w = a.unlocked);
                    }
                });
                let text = if applying { "Applying...".to_string() } else { format!("Apply {pending} change(s)") };
                let fill = if pending > 0 { ACCENT } else { CARD };
                let b = egui::Button::new(RichText::new(text).color(if pending > 0 { BG } else { MUTED }).strong()).fill(fill).corner_radius(6);
                if ui.add_enabled_ui(pending > 0 && !applying, |ui| ui.add_sized([ui.available_width(), 30.0], b)).inner.clicked() {
                    apply = true;
                }
                ui.add_space(6.0);
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    for (a, w) in list.iter().zip(wanted.iter_mut()) {
                        let changed = a.unlocked != *w;
                        let frame = egui::Frame::new()
                            .fill(if changed { Color32::from_rgb(30, 48, 42) } else { CARD })
                            .corner_radius(6)
                            .inner_margin(8);
                        frame.show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.add_enabled(!a.protected, egui::Checkbox::without_text(w));
                                ui.vertical(|ui| {
                                    let title = if a.title.is_empty() { &a.api } else { &a.title };
                                    let hidden = if a.hidden { "  (hidden)" } else { "" };
                                    ui.label(RichText::new(format!("{title}{hidden}")).strong().color(if *w { Color32::WHITE } else { MUTED }));
                                    if !a.desc.is_empty() {
                                        ui.label(RichText::new(&a.desc).size(12.0).color(MUTED));
                                    }
                                    if a.protected {
                                        ui.label(RichText::new("Protected").size(11.0).color(DANGER));
                                    }
                                    if a.unlocked && a.time > 0 {
                                        ui.label(RichText::new(format!("Unlocked {}", fmt_date(a.time))).size(11.0).color(ACCENT));
                                    }
                                });
                            });
                        });
                        ui.add_space(4.0);
                    }
                });
            }
        }
        if reload {
            self.load_achievements(appid);
        }
        if apply {
            self.apply();
        }
        if unlock_all {
            self.unlock_all(appid);
        }
    }

    fn stop_all(&mut self) {
        let ids: Vec<u32> = self.idling.keys().copied().collect();
        ids.into_iter().for_each(|id| self.stop_idle(id));
    }

    fn idle_all(&mut self) {
        let ids: Vec<u32> = self.games.iter().map(|g| g.appid).filter(|id| !self.idling.contains_key(id)).collect();
        let room = MAX_IDLE - self.idling.len();
        ids.iter().take(room).for_each(|&id| self.start_idle(id));
        if ids.len() > room {
            self.notify(format!("Steam counts at most {MAX_IDLE} games at once; idling the first {MAX_IDLE}"), true);
        }
    }

    fn unlock_all(&mut self, appid: u32) {
        self.applying = true;
        win::expect_toasts();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = run_once("--ach-unlock-all", appid, String::new()).map(|l| l.iter().find_map(|l| l.strip_prefix("OK\t")).unwrap_or("0").to_string());
            let _ = tx.send(Msg::UnlockedAll(appid, r));
            ctx.request_repaint();
        });
    }

    /// One game at a time: each needs its own Steam process, and running them in
    /// parallel would show dozens of games as "playing" for no gain.
    fn unlock_everything(&mut self) {
        let ids: Vec<u32> = self.games.iter().map(|g| g.appid).collect();
        let total = ids.len();
        self.bulk = Some((0, total, 0, 0));
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let (mut unlocked, mut failed) = (0u64, 0usize);
            for (i, id) in ids.into_iter().enumerate() {
                win::expect_toasts();
                match run_once("--ach-unlock-all", id, String::new()) {
                    Ok(l) => unlocked += l.iter().find_map(|l| l.strip_prefix("OK\t")?.parse::<u64>().ok()).unwrap_or(0),
                    Err(_) => failed += 1,
                }
                let _ = tx.send(Msg::Bulk { done: i + 1, total, unlocked, failed });
                ctx.request_repaint();
            }
        });
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let resp = egui::Modal::new(egui::Id::unique("confirm_bulk")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("Unlock every achievement?").size(18.0).strong());
            ui.add_space(6.0);
            ui.label(format!(
                "This unlocks all achievements in all {} games in the list. Unlocks show on your public profile, and achievement sites can flag mass unlocks. You can relock them per game later, but the original unlock dates are kept only for achievements you already had.",
                self.games.len()
            ));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let go = ui.add(egui::Button::new(RichText::new("Unlock everything").color(BG).strong()).fill(DANGER)).clicked();
                let cancel = ui.button("Cancel").clicked();
                (go, cancel)
            })
            .inner
        });
        let (go, cancel) = resp.inner;
        if go {
            self.confirm_bulk = false;
            self.unlock_everything();
        } else if cancel || resp.should_close() {
            self.confirm_bulk = false;
        }
    }

    fn close_apps_dialog(&mut self, ctx: &egui::Context) {
        let Some(apps) = self.close_apps.as_mut() else { return };
        let resp = egui::Modal::new(egui::Id::unique("close_apps")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new("Close other apps").size(18.0).strong());
            ui.add_space(4.0);
            ui.label(RichText::new("Each app closes as if you clicked X, so it can still ask to save. Steam keeps running.").color(MUTED));
            ui.add_space(8.0);
            if apps.is_empty() {
                ui.label("No other apps are open.");
            }
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for (a, on) in apps.iter_mut() {
                    ui.checkbox(on, format!("{}  -  {}", a.exe.trim_end_matches(".exe"), a.title));
                }
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let n = apps.iter().filter(|(_, on)| *on).count();
                let go = ui.add_enabled(n > 0, egui::Button::new(RichText::new(format!("Close {n} app(s)")).color(BG).strong()).fill(DANGER)).clicked();
                (go, ui.button("Cancel").clicked())
            })
            .inner
        });
        let (go, cancel) = resp.inner;
        if go {
            let wins: Vec<isize> = apps.iter().filter(|(_, on)| *on).flat_map(|(a, _)| a.windows.clone()).collect();
            quiet::close(&wins);
            self.close_apps = None;
        } else if cancel || resp.should_close() {
            self.close_apps = None;
        }
    }
}

/// Decodes covers off the UI thread, shrunk to card size so 100+ games stay light on memory.
fn cover_worker(tx: Sender<Msg>, ctx: egui::Context) -> Sender<(u32, Option<std::path::PathBuf>)> {
    let (req_tx, req_rx) = channel::<(u32, Option<std::path::PathBuf>)>();
    std::thread::spawn(move || {
        for (id, local) in req_rx {
            let decoded = local.and_then(|p| image::open(p).ok());
            let img = decoded.or_else(|| library::download_cover(id).and_then(|p| image::open(p).ok())).map(|i| {
                let rgba = i.resize_to_fill(264, 396, image::imageops::FilterType::Triangle).to_rgba8();
                egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], &rgba)
            });
            let _ = tx.send(Msg::Cover(id, img));
            ctx.request_repaint();
        }
    });
    req_tx
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.extreme_bg_color = BG;
    v.text_edit_bg_color = Some(CARD);
    v.selection.bg_fill = ACCENT.linear_multiply(0.5);
    v.widgets.inactive.corner_radius = CornerRadius::same(6);
    v.widgets.hovered.corner_radius = CornerRadius::same(6);
    v.widgets.active.corner_radius = CornerRadius::same(6);
    v.widgets.inactive.weak_bg_fill = CARD;
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(40, 46, 58);
    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = Vec2::new(10.0, 5.0);
        s.spacing.item_spacing = Vec2::new(8.0, 6.0);
    });
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.handle_messages();
        self.watch_idles();
        if !self.idling.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
        egui::Panel::top("top").frame(egui::Frame::new().fill(BG).inner_margin(12)).show(ui, |ui| self.top_bar(ui));
        if let Some(id) = self.selected {
            egui::Panel::right("details")
                .exact_size(380.0)
                .frame(egui::Frame::new().fill(PANEL).inner_margin(14))
                .show(ui, |ui| self.details(ui, id));
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(14)).show(ui, |ui| self.grid(ui));
        if self.confirm_bulk {
            self.confirm_dialog(ctx);
        }
        self.close_apps_dialog(ctx);
        if self.awake != !self.idling.is_empty() {
            self.awake = !self.idling.is_empty();
            quiet::keep_awake(self.awake);
        }

        if let Some((text, ok, at)) = &self.toast {
            if at.elapsed().as_secs() < 4 {
                egui::Area::new(egui::Id::unique("toast")).anchor(egui::Align2::CENTER_BOTTOM, [0.0, -24.0]).show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(if *ok { ACCENT } else { DANGER })
                        .corner_radius(8)
                        .inner_margin(egui::Margin::symmetric(16, 10))
                        .show(ui, |ui| ui.label(RichText::new(text).color(BG).strong()));
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            } else {
                self.toast = None;
            }
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        win::restore_audio_now();
        quiet::set_cpu_cap(false);
        let ids: Vec<u32> = self.idling.keys().copied().collect();
        ids.into_iter().for_each(|id| self.stop_idle(id));
    }
}
