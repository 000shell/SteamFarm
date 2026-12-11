# SteamFarm

Idle your Steam games to add playtime, and manage their achievements, from one small Windows app.

Made by **mzeera** (Discord: `8gwg`).

## Download

Get `SteamFarm.exe` from the [Releases](../../releases) page. It is a single file: no installer, no extra DLLs.

Requirements:

- Windows 10 or 11, 64-bit
- The Steam client open and logged in

## What it does

### Playtime (hour farming)

- **Idle this game**: Steam shows you as playing the game and adds the time to your hours, without launching the game.
- **Idle all**: idles up to 32 games at once. That is the most Steam counts at the same time.
- **Stop all**: stops every idling game.
- Each idling game shows a timer on its card. Closing SteamFarm stops all idling.
- **Play while farming**: if you press Stop in Steam to play a game you were idling, the card shows **PAUSED**. When you close the game, SteamFarm starts idling it again by itself. To stop for good, use **Stop idling** in SteamFarm.

The time is recorded by Steam itself, the same way as real play. For example, 4 minutes of idling Far Cry 3 added 4 minutes to its playtime.

### Achievements

- Click a game to see all its achievements, with unlock dates.
- **Unlock all N remaining**: unlocks every achievement you do not have yet in that game.
- **Check all / Uncheck all / Reset**: change the checkboxes, then press **Apply** to save them to Steam. **Reset** discards changes you have not applied. Unchecking an unlocked achievement and applying it locks it again.
- **Unlock all achievements in every game**: runs the unlock on every game in your library, one game at a time. It asks for confirmation first.
- **Protected** achievements are marked in red. Some games, many from Ubisoft for example, only allow their own servers to unlock achievements. Steam refuses any other tool, so SteamFarm shows them but cannot change them.

### Hide achievement popups

With this option on, SteamFarm hides the "achievement unlocked" notification and mutes Steam's sound while it unlocks achievements. Everything goes back to normal about 8 seconds after the last notification. Other Steam notifications that arrive in that short window are hidden too.

### Quiet mode

For farming overnight with less fan noise:

- **Limit CPU to 40%**: lowers the "maximum processor state" of your current power plan, which stops turbo boost and keeps the CPU cool. Your old value comes back when you turn it off or close SteamFarm.
- **Close other apps**: lists your open apps (Steam excluded) and closes the ones you pick, as if you clicked X. Apps can still ask to save.
- **Turn screen off**: turns the monitor off. Move the mouse to wake it up.
- While any game idles, SteamFarm stops Windows from going to sleep, because sleep would stop the hours from counting.

## How it works

- The library comes from your local Steam files (installed games plus Steam's library cache). Game names come from the Steam store.
- Steam only lets one process act as one game. So for every game, SteamFarm starts a hidden copy of itself with that game's AppID, using Valve's Steamworks API (`steam_api64.dll`, embedded in the exe):
  - `--idle` stays open while the game is being idled.
  - `--ach-list` reads the achievements.
  - `--ach-apply` sets or clears the achievements you picked.
  - `--ach-unlock-all` unlocks all of them.
- Achievement protection is read from Steam's cached stats schema (`appcache/stats`).
- Hiding the popups uses Windows APIs: a window event hook makes Steam's toast window transparent and hidden, and the Windows audio mixer mutes Steam for a moment.

Nothing is injected into any game, and no game is launched.

## Is it safe?

- **VAC**: VAC scans running games for cheats. SteamFarm never runs or touches a game process, so VAC has nothing to detect.
- **Your account**: idling and achievement tools like this have been around for years (Idle Master, Steam Achievement Manager, ArchiSteamFarm). Valve does not usually ban for them. Still, it is a gray area of the Steam rules, so use it at your own risk.
- **Achievements**: unlocks are public on your profile. Sites like AStats or Completionist can flag a game where everything was unlocked in the same second. Some games with their own anti-cheat or leaderboards may react to this too. Prefer single-player games.
- **Ranks and drops**: idled hours do not count toward ranks, drops or rewards.

## Build from source

You need Rust (stable). On the GNU toolchain, MinGW must also be on PATH, because the `windows` crates need `dlltool`.

```
cargo build --release
```

The exe is written to `target/release/steamfarm.exe`.

Project layout:

```
src/main.rs     entry point: starts the window, or runs a child mode
src/app.rs      the window (egui)
src/steam.rs    Steamworks calls, achievement list and protection
src/library.rs  finds your games, names and covers
src/win.rs      registry, popup hiding and Steam mute
assets/         steam_api64.dll from the Steamworks SDK redistributables
```

## Credits

Made by **mzeera**. Discord: `8gwg`.

Built with [egui](https://github.com/emilk/egui). Uses Valve's Steamworks API. Steam is a trademark of Valve Corporation. This project is not affiliated with or endorsed by Valve.

## License

MIT. See [LICENSE](LICENSE).
