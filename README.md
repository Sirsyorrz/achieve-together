<img src="assets/logo.png" align="right" width="160" alt="">

# Achieve Together

Play a Steam game to 100% as a group. When one person unlocks an achievement, it's done for everyone. The host gets a live board, and everyone's OBS recordings can be lined up in DaVinci Resolve afterwards.

## Features

- Host a room for a game, and up to 8 others join by pasting an invite. No accounts or port forwarding.
- Rooms start at 0%, or with everything players already have on Steam if you're replacing a room.
- Reads unlocks straight from Steam's files, with no API key or public profile.
- Board with who got each achievement first, a "Still needed" filter, player stats, a log, and Rewind to replay the whole run.
- In TCG Card Shop Simulator, reach big numbers like 1000 packs together, with a progress bar. Reads everyone's save and never changes it.
- Optional view-only link to share the board, or save it as a single file.
- Follows OBS: adds a chapter marker for each of your unlocks, logs recordings, and warns you if you're playing without recording.
- Checks everyone's OBS: recording format, resolution, frame rate and disk space. One button fixes the settings and matches the host.
- Splits everyone's recordings at the same moments and names them by hour. Works with the Source Record plugin too, for recording the game without your webcam.
- Nothing is lost while the host is offline. Unlocks wait on each player's PC until the host has saved them.
- DaVinci Resolve script that puts a bin of footage on your timeline, synced and with unlock markers. Works a few hours at a time, corrects clock drift, and can sync footage from outside a room by audio alone.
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

## Relay

Players connect through a relay, a Cloudflare Worker in `relay/`. The app doesn't come with one, so hosting needs a relay link. Joining only needs the host's invite.

To run your own, make up a long password of letters and numbers, then:

```
npm install
cd relay
npm install
npx wrangler login
npx wrangler secret put HOST_PASSWORD
npm run deploy
```

Your relay link is the address it prints, then `#` and the password: `https://achieve-together-relay.you.workers.dev#password`. Paste it under "Host a new room". Anyone with the link can host on your relay, so only give it to people you trust. Invites don't contain the password.

## Stack

Tauri 2, Rust, React, SQLite, Cloudflare Workers with Durable Objects. The achievement reset uses interface layouts from [SteamAchievementManager](https://github.com/gibbed/SteamAchievementManager) (zlib licence).
