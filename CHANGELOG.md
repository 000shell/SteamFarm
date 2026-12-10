# Changelog

## 1.1.0 - 2026-12-10

### Added
- **Quiet mode** menu, for farming overnight with less fan noise:
  - **Limit CPU to 40%**: lowers the maximum processor state of the current power plan. The old value comes back when you turn it off or close SteamFarm, or on the next start after a crash.
  - **Close other apps**: lists the open apps (Steam excluded) and closes the ones you pick, as if you clicked X. Apps can still ask to save.
  - **Turn screen off**: turns the monitor off.
- While any game idles, Windows no longer goes to sleep, because sleep would stop the hours from counting.

### Changed
- The top bar now has two rows, so the buttons no longer overlap on smaller windows.
- Cleaner credits under the title.
- The search and AppID fields have a visible background.

## 1.0.0 - 2026-12-09

First release.

- Idle one game, idle all (up to 32), stop all.
- Achievements: list, check and uncheck, apply, reset, unlock all remaining in a game, unlock all in every game.
- Protected achievements are detected and marked.
- Hide achievement popups: hides Steam's toast and mutes its sound while unlocking.
