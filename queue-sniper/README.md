# MCTiers Sniper

A small black-and-white Windows app that watches any number of MCTiers queue channels on Discord and clicks the **Join** button the moment it shows up.

![screenshot](dist/screenshot.png)

**Download:** [`dist/MCTiersSniper.exe`](dist/MCTiersSniper.exe). It's one file with nothing to install. Windows SmartScreen may warn you because it isn't signed: click *More info → Run anyway*.

> ⚠️ This logs in with your Discord account token (it's a self-bot). That's against Discord's ToS, and MCTiers can blacklist you for queue sniping. Use it at your own risk. Your token stays on your PC in `%APPDATA%\MCTiersSniper\config.json` and is only ever sent to discord.com.

## Use

1. **Token**: get it from Discord in a browser: press F12, open the Network tab, click any channel, open any request to `discord.com/api`, and copy the `Authorization` header.
2. **Queue channels**: right-click each MCTiers queue channel you want (sword, axe, crystal, ...), choose *Copy Link*, paste it into the channel box and press **+** or Enter. You can paste several links at once.
3. Press **START**. The status dot turns white and the status reads `WATCHING`.

Every channel in the list is watched at the same time. Tick or untick a channel to switch it on or off, even while it's running, with no restart needed. Each row shows how many times that channel was clicked. Channels your account can't see are marked *(no access)*. Use **x** to remove a channel (stop first).

When a message or edit in that channel has an enabled button whose label contains the **Button text** (default `join`), it gets clicked immediately. The log then shows `CLICKED "Join Queue" in #channel - 63 ms`, followed by the bot's reply.

| Setting | What it does |
|---|---|
| Button text | Comma-separated keywords matched against the button label (case-insensitive). |
| Delay ms | Waits this long before clicking. Leave it at 0 for the fastest click. |
| Poll ms | Backup: also re-reads the channel every N ms (min 1000). Leave it at 0 unless live events don't come through. |
| beep / on top | Beeps on click / keeps the window above other windows. |

After clicking a message, the app re-arms on its own: once the Join button disappears (queue closed), it clicks again the next time the button comes back.

## Why it's fast

- Written in Rust with a native egui window. It uses almost no CPU while idle because it only redraws when something happens.
- Uses a live Discord gateway websocket (zlib-compressed), so it doesn't poll.
- The HTTP/2 connection to discord.com is opened at START and kept warm, so the click doesn't wait for a TLS handshake.
- It checks the latest messages on START, in case the queue is already open.

## Build

```sh
# Windows exe from Linux
rustup target add x86_64-pc-windows-gnu   # + mingw-w64 gcc
cargo build --release --target x86_64-pc-windows-gnu

# or natively on Windows
cargo build --release
```
