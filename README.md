<img src="assets/logo.png" align="right" width="160" alt="">

# Achieve Together

Play a Steam game to 100% as a group. When one person unlocks an achievement, it's done for everyone. The host gets a live board, and everyone's OBS recordings can be lined up in DaVinci Resolve afterwards.

## Features

- Host a room for a game, and up to 8 others join with a 6-character code. No accounts or port forwarding.
- Rooms start at 0%, or with everything players already have on Steam if you're replacing a room.
- Reads unlocks straight from Steam's files, with no API key or public profile.
- Board with who unlocked what, a "Still needed" filter, player stats, a log, and Rewind to replay the whole run.
- Optional view-only link to share the board, or save it as a single file.
- Follows OBS: adds a chapter marker for each of your unlocks, logs recordings, and warns you if you're playing without recording.
- Checks everyone's OBS: recording format, resolution, frame rate and disk space. One button fixes the settings and matches the host.
- Nothing is lost while the host is offline. Unlocks wait on each player's PC until the host has saved them.
- DaVinci Resolve script that puts a bin of footage on your timeline, synced and with unlock markers. Works a few hours at a time.
- Reset your own achievements for a game, to earn them again.
- Built-in updater

## Install

Download from [Releases](https://github.com/Sirsyorrz/achieve-together/releases).

- **Windows:** the `-setup.exe`. Unsigned, so SmartScreen warns: "More info" then "Run anyway".
- **Linux:** the `.AppImage`, `chmod +x`, run.

Recording needs OBS 30.2 or newer. Open OBS at least once before using the app. The Resolve script needs Resolve Studio.

## Build from source

Needs Rust, Node 22 and [Tauri's system packages](https://tauri.app/start/prerequisites/).

```
npm install
./run.sh
```

The relay that connects players is a Cloudflare Worker in `relay/`. To run your own, use `npm run deploy` there and change `RELAY_URL` in `src-tauri/src/lib.rs`.

## Stack

Tauri 2, Rust, React, SQLite, Cloudflare Workers with Durable Objects. The achievement reset uses interface layouts from [SteamAchievementManager](https://github.com/gibbed/SteamAchievementManager) (zlib licence). Audio matching comes from [resolve-pov-sync](https://github.com/Sirsyorrz/resolve-pov-sync).
