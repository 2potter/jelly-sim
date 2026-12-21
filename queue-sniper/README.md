# MCTiers Sniper

A small black-and-white Windows app that watches any number of MCTiers queue channels on Discord and clicks the **Join** button the moment it shows up.

![screenshot](dist/screenshot.png)

**Download:** [`dist/MCTiersSniper.exe`](dist/MCTiersSniper.exe). It's one file with nothing to install. Windows SmartScreen may warn you because it isn't signed: click *More info → Run anyway*.

> ⚠️ This logs in with your Discord account token (it's a self-bot). That's against Discord's ToS, and MCTiers can blacklist you for queue sniping. Use it at your own risk. Your token stays on your PC in `%APPDATA%\MCTiersSniper\config.json` and is only ever sent to discord.com.

## Kraken Sniper (second version)

[`dist/KrakenSniper.exe`](dist/KrakenSniper.exe) is the same sniper with a dark blue / light blue look and a **meow** instead of the beep when it joins. It keeps its own settings (`%APPDATA%\KrakenSniper`), so it can run next to MCTiers Sniper on the same PC.

![Kraken Sniper](dist/kraken.png)

Build it with `cargo build --release --features kraken`.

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
| Retry s | Clicks again every N seconds until you're in the queue (default 1.0, min 0.3). 0 = click once. |
| Poll ms | Backup: also re-reads the channel every N ms (min 1000). Leave it at 0 unless live events don't come through. |
| spam | On (default): keeps clicking every *Retry s* even while the queue shows full. The queue message only refreshes every 10 s, so this catches a free spot as fast as people spamming by hand. The bot replies "queue is full" each time: close Discord while sniping, or press Ctrl+R afterwards. Off: waits quietly and clicks when an update shows a free spot. |
| beep / on top | Beeps on click / keeps the window above other windows. |

**Retry until you're in.** If the queue is open when you press START, it clicks right away. While the queue message shows it full (e.g. `Queue (20/20)`), it doesn't click at all, so you don't get a pile of "The queue is full" messages. The row shows *full · waiting*, and it clicks the instant an update shows a free spot. If the bot still answers "queue is full", it waits for the next update instead of clicking again. If it can't read the count, it falls back to clicking every *Retry s* seconds. It stops as soon as you're in, which it detects in two ways: your name appears in the queue list in the bot's message, or the bot replies "joined" / "already in". The row then shows **IN QUEUE** and it beeps. It won't rejoin after your test or after `/leave`. It only re-arms when the Join button disappears (queue closed) and comes back. If you're already in the queue when you press START, it doesn't click.

## Phone

Press **phone** at the top of the app.

- **Phone panel (same Wi-Fi):** tick it and scan the QR code with your phone camera. You get the status, channel list (tap a channel to switch it on/off), START/STOP and the live log. Use *Share → Add to Home Screen* to open it like an app. The first time, Windows asks to allow the app on the network: allow it for **private networks**. The link has a secret key in it; without the key the page is blocked. Your token is never sent to the phone.
- **Notify my phone when it joins:** install the free **ntfy** app (App Store / Play Store), tap **+**, subscribe to the topic shown in the app, and press *send test notification*. You get a push notification the moment you're in a queue, and one if the sniper stops because of an error, such as an expired token. This works anywhere, even on mobile data.

A channel you've joined turns **red** in the list on the PC and on the phone.

## Christmas mode

Twinkling lights on a green cable around the window edges, softly falling snow and a Santa hat on the title. The phone page gets the lights and snow too. Click the **snowflake** button next to *phone* to turn it on or off. It animates at 30 fps, or 15 fps while another window such as Minecraft has focus; when it's off the app only redraws when something changes.

![Christmas mode](dist/xmas.png)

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
