//! Discord gateway watcher + button clicker.
//!
//! Flow: validate token over REST -> resolve watched channels -> open gateway
//! (zlib-stream) -> on MESSAGE_CREATE / MESSAGE_UPDATE in a watched channel,
//! look for an enabled button whose label matches a keyword and fire the
//! interaction immediately over a pre-warmed HTTP/2 connection.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use flate2::{Decompress, FlushDecompress};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

const API: &str = "https://discord.com/api/v9";
const GATEWAY: &str = "wss://gateway.discord.gg/?v=9&encoding=json";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";
const BUILD: u64 = 380_000;

// ---------------------------------------------------------------- UI bridge

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Off,
    Connecting,
    Watching,
    Error,
}

pub enum Ev {
    Log(String),
    Status(Status, String),
    /// channel id, channel name, server name (both empty if not visible), visible?
    Chan(u64, String, String, bool),
    /// a join click went through in this channel (channel id, attempt number)
    Clicked(u64, u32),
    /// we're confirmed in the queue in this channel
    Joined(u64),
    /// queue is full in this channel: waiting for a free spot (true) or not (false)
    Waiting(u64, bool),
}

#[derive(Clone)]
pub struct Ui {
    pub tx: std::sync::mpsc::Sender<Ev>,
    pub ctx: eframe::egui::Context,
}

impl Ui {
    fn send(&self, e: Ev) {
        let _ = self.tx.send(e);
        self.ctx.request_repaint();
    }
    fn log(&self, s: impl Into<String>) {
        self.send(Ev::Log(s.into()));
    }
    fn status(&self, st: Status, s: impl Into<String>) {
        self.send(Ev::Status(st, s.into()));
    }
}

/// Channel IDs (as strings) that are switched on. Shared with the UI so
/// channels can be toggled while running.
pub type Enabled = Arc<Mutex<HashSet<String>>>;

pub struct Job {
    pub token: String,
    /// every channel in the list (on or off), resolved up front
    pub channels: Vec<u64>,
    pub enabled: Enabled,
    pub keywords: Vec<String>,
    pub delay_ms: u64,
    pub poll_ms: u64,
    /// keep clicking every N seconds until we're in the queue. 0 = click once.
    pub retry_s: f64,
    /// keep clicking while the queue shows full
    pub spam_full: bool,
    pub beep: bool,
    /// ntfy topic for phone notifications; empty = off
    pub ntfy_topic: String,
}

impl Job {
    fn push(&self, title: &str, msg: String, priority: u8, tags: &'static str) {
        if self.ntfy_topic.is_empty() {
            return;
        }
        let (topic, title) = (self.ntfy_topic.clone(), title.to_string());
        tokio::spawn(async move {
            let _ = crate::notify::send(&topic, &title, &msg, priority, tags).await;
        });
    }
}

/// One queue message with a join button.
#[derive(Clone)]
struct Target {
    guild: String,
    channel: String,
    app: String,
    flags: u64,
    custom_id: String,
    label: String,
    /// sticky until the button disappears (queue closed): never rejoin after a test or /leave
    joined: bool,
    tries: u32,
    last_click: Option<Instant>,
    inflight: bool,
    /// the queue message shows "Queue (N/M)" with N >= M
    full: bool,
    /// the bot just told us "queue is full": hold off until the next message update
    paused: bool,
}

impl Target {
    /// Retry interval actually used (never faster than 0.3 s).
    fn every(retry_s: f64) -> Option<Duration> {
        (retry_s > 0.0).then(|| Duration::from_secs_f64(retry_s.max(0.3)))
    }

    fn due(&self, retry_s: f64, spam: bool) -> bool {
        !self.joined
            && !self.inflight
            && (spam || (!self.full && !self.paused))
            && match self.last_click {
                None => true,
                Some(t) => Self::every(retry_s).is_some_and(|e| t.elapsed() >= e),
            }
    }
}

// ---------------------------------------------------------------- state

struct Shared {
    job: Job,
    ui: Ui,
    http: reqwest::Client,
    watched: HashSet<String>,
    /// channel id -> (guild id, channel name)
    chans: HashMap<String, (String, String)>,
    session: Mutex<Option<String>>,
    /// our own user id, to spot ourselves in the queue list
    me: String,
    /// message id -> queue message state; removed when the button disappears (re-arm)
    targets: Mutex<HashMap<String, Target>>,
    last_reply: Mutex<String>,
    /// nonces of our own clicks, to report INTERACTION_SUCCESS / FAILURE
    nonces: Mutex<HashSet<String>>,
    subs_ok: AtomicBool,
    /// zlib transport compression; switched off for good if inflating ever fails
    zlib_ok: AtomicBool,
}

impl Shared {
    fn is_on(&self, ch: &str) -> bool {
        self.watched.contains(ch) && self.job.enabled.lock().unwrap().contains(ch)
    }
    fn armed_count(&self) -> usize {
        self.watched.iter().filter(|c| self.is_on(c)).count()
    }
}

enum Stop {
    Fatal(String),
    Retry(String),
}

// ---------------------------------------------------------------- entry

pub async fn run(job: Job, ui: Ui) {
    ui.status(Status::Connecting, "starting");
    let token = job.token.clone();
    let http = match build_http(&token) {
        Ok(h) => h,
        Err(e) => {
            ui.log(format!("http init failed: {e}"));
            ui.status(Status::Error, "error");
            return;
        }
    };

    // Validate token + warm up the TLS/HTTP2 connection to discord.com.
    let mut me = String::new();
    match http.get(format!("{API}/users/@me")).send().await {
        Ok(r) if r.status().is_success() => {
            let v: Value = r.json().await.unwrap_or_default();
            me = v["id"].as_str().unwrap_or("").to_string();
            let name = v["global_name"]
                .as_str()
                .or(v["username"].as_str())
                .unwrap_or("?");
            ui.log(format!("logged in as {name}"));
        }
        Ok(r) if r.status() == 401 => {
            job.push("Sniper stopped", "Discord token rejected - grab a fresh one".into(), 4, "warning");
            ui.log("token rejected (401). grab a fresh one.");
            ui.status(Status::Error, "bad token");
            return;
        }
        Ok(r) => ui.log(format!("users/@me -> {}", r.status())),
        Err(e) => {
            ui.log(format!("can't reach discord: {e}"));
            ui.status(Status::Error, "offline");
            return;
        }
    }

    // Resolve all channels -> guild ids, in parallel.
    let lookups = job.channels.iter().map(|&id| {
        let http = &http;
        async move {
            let r = http.get(format!("{API}/channels/{id}")).send().await;
            (id, r)
        }
    });
    let mut found: Vec<(u64, String, String)> = Vec::new(); // (channel, guild id, name)
    for (id, r) in futures_util::future::join_all(lookups).await {
        match r {
            Ok(r) if r.status().is_success() => {
                let v: Value = r.json().await.unwrap_or_default();
                let gid = v["guild_id"].as_str().unwrap_or("").to_string();
                let name = v["name"].as_str().unwrap_or("?").to_string();
                found.push((id, gid, name));
            }
            Ok(r) => {
                ui.log(format!("can't see channel {id} ({})", r.status()));
                ui.send(Ev::Chan(id, String::new(), String::new(), false));
            }
            Err(e) => ui.log(format!("channel {id}: {e}")),
        }
    }
    // Server names, so the five "#waitlist-eu" channels can be told apart.
    let mut gids: Vec<&String> = found.iter().map(|f| &f.1).filter(|g| !g.is_empty()).collect();
    gids.sort();
    gids.dedup();
    let guild_reqs = gids.into_iter().map(|gid| {
        let http = &http;
        async move {
            let name = match http.get(format!("{API}/guilds/{gid}")).send().await {
                Ok(r) if r.status().is_success() => r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["name"].as_str().map(str::to_string))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            (gid.clone(), name)
        }
    });
    let servers: HashMap<String, String> = futures_util::future::join_all(guild_reqs).await.into_iter().collect();
    let mut chans = HashMap::new();
    for (id, gid, name) in found {
        let server = servers.get(&gid).cloned().unwrap_or_default();
        ui.send(Ev::Chan(id, name.clone(), server.clone(), true));
        // label used in the log and notifications: "waitlist-eu · MCTiers Sword"
        let label = if server.is_empty() { name } else { format!("{name} · {server}") };
        chans.insert(id.to_string(), (gid, label));
    }
    if chans.is_empty() {
        ui.log("no usable channels. add the queue channel link(s).");
        ui.status(Status::Error, "no channels");
        return;
    }
    ui.log(format!("found {}/{} channels", chans.len(), job.channels.len()));

    let sh = Arc::new(Shared {
        watched: chans.keys().cloned().collect(),
        chans,
        job,
        ui,
        http,
        session: Mutex::new(None),
        me,
        targets: Mutex::new(HashMap::new()),
        last_reply: Mutex::new(String::new()),
        nonces: Mutex::new(HashSet::new()),
        subs_ok: AtomicBool::new(true),
        zlib_ok: AtomicBool::new(true),
    });

    let mut backoff = 1u64;
    loop {
        sh.ui.status(Status::Connecting, "connecting");
        let started = Instant::now();
        match gateway(&sh).await {
            Stop::Fatal(why) => {
                sh.job.push("Sniper stopped", why.clone(), 4, "warning");
                sh.ui.log(why);
                sh.ui.status(Status::Error, "stopped");
                return;
            }
            Stop::Retry(why) => {
                *sh.session.lock().unwrap() = None;
                if started.elapsed() > Duration::from_secs(60) {
                    backoff = 1;
                }
                sh.ui.log(format!("{why}, reconnecting in {backoff}s"));
                sh.ui.status(Status::Connecting, "reconnecting");
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(30);
            }
        }
    }
}

fn super_props() -> String {
    let p = props();
    base64::engine::general_purpose::STANDARD.encode(p.to_string())
}

fn props() -> Value {
    json!({
        "os": "Windows",
        "browser": "Chrome",
        "device": "",
        "system_locale": "en-US",
        "browser_user_agent": UA,
        "browser_version": "134.0.0.0",
        "os_version": "10",
        "referrer": "",
        "referring_domain": "",
        "referrer_current": "",
        "referring_domain_current": "",
        "release_channel": "stable",
        "client_build_number": BUILD,
        "client_event_source": null
    })
}

fn build_http(token: &str) -> Result<reqwest::Client, String> {
    use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
    let mut h = HeaderMap::new();
    h.insert(
        AUTHORIZATION,
        HeaderValue::from_str(token).map_err(|_| "token has invalid characters".to_string())?,
    );
    h.insert("X-Super-Properties", HeaderValue::from_str(&super_props()).unwrap());
    h.insert("X-Discord-Locale", HeaderValue::from_static("en-US"));
    h.insert("Origin", HeaderValue::from_static("https://discord.com"));
    reqwest::Client::builder()
        .user_agent(UA)
        .default_headers(h)
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(20))
        .pool_idle_timeout(None)
        .http2_keep_alive_interval(Duration::from_secs(15))
        .http2_keep_alive_while_idle(true)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- gateway

#[derive(Deserialize)]
struct Frame<'a> {
    op: u8,
    #[serde(default)]
    s: Option<u64>,
    #[serde(default, borrow)]
    t: Option<&'a str>,
    #[serde(default, borrow)]
    d: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ChanOnly<'a> {
    #[serde(borrow)]
    channel_id: Option<&'a str>,
}

struct Inflater {
    z: Decompress,
    buf: Vec<u8>,
    out: Vec<u8>,
}

impl Inflater {
    fn new() -> Self {
        Self { z: Decompress::new(true), buf: Vec::new(), out: Vec::with_capacity(1 << 16) }
    }
    /// Feed one binary frame. Returns a full JSON payload once the zlib flush suffix arrives.
    fn push(&mut self, data: &[u8]) -> Result<Option<&str>, String> {
        self.buf.extend_from_slice(data);
        if self.buf.len() < 4 || self.buf[self.buf.len() - 4..] != [0, 0, 0xff, 0xff] {
            return Ok(None);
        }
        self.out.clear();
        let mut input: &[u8] = &self.buf;
        loop {
            if self.out.capacity() - self.out.len() < 64 * 1024 {
                self.out.reserve(input.len().max(64 * 1024) * 4);
            }
            let (in0, out0) = (self.z.total_in(), self.z.total_out());
            self.z
                .decompress_vec(input, &mut self.out, FlushDecompress::Sync)
                .map_err(|e| e.to_string())?;
            let used = (self.z.total_in() - in0) as usize;
            let made = self.z.total_out() - out0;
            input = &input[used..];
            let room_left = self.out.len() < self.out.capacity();
            // Done once all input is consumed and the decoder had room to flush everything.
            if input.is_empty() && room_left {
                break;
            }
            // No progress at all even with free space: corrupt / truncated data.
            if used == 0 && made == 0 && room_left {
                self.buf.clear();
                return Err("inflate stalled".into());
            }
        }
        self.buf.clear();
        std::str::from_utf8(&self.out).map(Some).map_err(|e| e.to_string())
    }
}

async fn gateway(sh: &Arc<Shared>) -> Stop {
    let cfg = WebSocketConfig::default()
        .max_message_size(Some(512 << 20))
        .max_frame_size(Some(512 << 20));
    let zlib_on = sh.zlib_ok.load(Ordering::Relaxed);
    let url = if zlib_on { format!("{GATEWAY}&compress=zlib-stream") } else { GATEWAY.to_string() };
    let ws = match tokio_tungstenite::connect_async_with_config(url.as_str(), Some(cfg), true).await {
        Ok((ws, _)) => ws,
        Err(e) => return Stop::Retry(format!("gateway connect failed: {e}")),
    };
    let (mut tx, mut rx) = ws.split();
    let mut zlib = Inflater::new();
    let mut seq: Option<u64> = None;
    let mut acked = true;
    let mut sent_subs = false;

    let far = Duration::from_secs(86_400 * 365);
    let mut hb = tokio::time::interval_at(tokio::time::Instant::now() + far, far);
    let poll_every = Duration::from_millis(sh.job.poll_ms.max(1000));
    let mut poll = tokio::time::interval(poll_every);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let polling = sh.job.poll_ms > 0;
    let mut retry = tokio::time::interval(Duration::from_millis(100));
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let retrying = sh.job.retry_s > 0.0;

    loop {
        tokio::select! {
            _ = hb.tick() => {
                if !acked {
                    return Stop::Retry("heartbeat not acked".into());
                }
                acked = false;
                if tx.send(Message::text(json!({"op":1,"d":seq}).to_string())).await.is_err() {
                    return Stop::Retry("send failed".into());
                }
            }
            _ = retry.tick(), if retrying => {
                if sh.session.lock().unwrap().is_some() {
                    fire_due(sh);
                }
            }
            _ = poll.tick(), if polling => {
                if sh.session.lock().unwrap().is_some() {
                    let sh = sh.clone();
                    tokio::spawn(async move { scan(&sh, 5, false).await });
                }
            }
            msg = rx.next() => {
                let t0 = Instant::now();
                let msg = match msg {
                    None => return Stop::Retry("gateway closed".into()),
                    Some(Err(e)) => return Stop::Retry(format!("gateway error: {e}")),
                    Some(Ok(m)) => m,
                };
                let text: &str = match &msg {
                    Message::Binary(b) if zlib_on => match zlib.push(b) {
                        Ok(Some(s)) => s,
                        Ok(None) => continue,
                        Err(e) => {
                            sh.zlib_ok.store(false, Ordering::Relaxed);
                            return Stop::Retry(format!("inflate error ({e}), switching compression off"));
                        }
                    },
                    Message::Binary(b) => match std::str::from_utf8(b) {
                        Ok(s) => s,
                        Err(_) => continue,
                    },
                    Message::Text(t) => t.as_str(),
                    Message::Close(f) => {
                        let (code, reason) = f
                            .as_ref()
                            .map(|f| (u16::from(f.code), f.reason.to_string()))
                            .unwrap_or((0, String::new()));
                        return match code {
                            4004 => Stop::Fatal("token rejected by gateway (4004)".into()),
                            4002 if sent_subs => {
                                sh.subs_ok.store(false, Ordering::Relaxed);
                                Stop::Retry("gateway rejected guild subscribe".into())
                            }
                            _ => Stop::Retry(format!("gateway closed {code} {reason}")),
                        };
                    }
                    _ => continue,
                };
                let Ok(f) = serde_json::from_str::<Frame>(text) else { continue };
                if let Some(s) = f.s {
                    seq = Some(s);
                }
                match f.op {
                    0 => {
                        let d = f.d.map(|d| d.get()).unwrap_or("null");
                        match f.t.unwrap_or("") {
                            "MESSAGE_CREATE" | "MESSAGE_UPDATE" => on_message(sh, d, t0),
                            "READY" => {
                                #[derive(Deserialize)]
                                struct Ready { session_id: String }
                                if let Ok(r) = serde_json::from_str::<Ready>(d) {
                                    *sh.session.lock().unwrap() = Some(r.session_id);
                                }
                                // Make sure Discord streams message events for these guilds.
                                if sh.subs_ok.load(Ordering::Relaxed) {
                                    let mut subs = serde_json::Map::new();
                                    for (gid, _) in sh.chans.values() {
                                        if !gid.is_empty() {
                                            subs.insert(gid.clone(), json!({"typing": true, "threads": true, "activities": false, "member_updates": false}));
                                        }
                                    }
                                    if !subs.is_empty() {
                                        sent_subs = true;
                                        let _ = tx.send(Message::text(json!({"op":37,"d":{"subscriptions":subs}}).to_string())).await;
                                    }
                                }
                                let n = sh.armed_count();
                                sh.ui.log(format!("gateway ready, armed on {n} channel{}", if n == 1 { "" } else { "s" }));
                                sh.ui.status(Status::Watching, "watching");
                                // Queue might already be open: check the latest messages once.
                                let sh2 = sh.clone();
                                tokio::spawn(async move { scan(&sh2, 10, true).await });
                            }
                            "INTERACTION_SUCCESS" | "INTERACTION_FAILURE" => {
                                let ok = f.t == Some("INTERACTION_SUCCESS");
                                let nonce = serde_json::from_str::<Value>(d)
                                    .ok()
                                    .and_then(|v| v["nonce"].as_str().map(str::to_string));
                                if let Some(n) = nonce {
                                    if sh.nonces.lock().unwrap().remove(&n) {
                                        sh.ui.log(if ok { "bot accepted the click" } else { "bot rejected the click" });
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    10 => {
                        #[derive(Deserialize)]
                        struct Hello { heartbeat_interval: u64 }
                        let iv = f
                            .d
                            .and_then(|d| serde_json::from_str::<Hello>(d.get()).ok())
                            .map(|h| h.heartbeat_interval)
                            .unwrap_or(41_250);
                        let iv = Duration::from_millis(iv);
                        hb = tokio::time::interval_at(tokio::time::Instant::now() + iv / 3, iv);
                        let ident = json!({"op":2,"d":{
                            "token": sh.job.token,
                            "capabilities": 16381,
                            "properties": props(),
                            "presence": {"status":"unknown","since":0,"activities":[],"afk":false},
                            "compress": false,
                            "client_state": {"guild_versions":{}}
                        }});
                        if tx.send(Message::text(ident.to_string())).await.is_err() {
                            return Stop::Retry("identify failed".into());
                        }
                    }
                    11 => acked = true,
                    1 => {
                        let _ = tx.send(Message::text(json!({"op":1,"d":seq}).to_string())).await;
                    }
                    7 => return Stop::Retry("discord asked to reconnect".into()),
                    9 => return Stop::Retry("session invalidated".into()),
                    _ => {}
                }
            }
        }
    }
}

// ---------------------------------------------------------------- matching

fn on_message(sh: &Arc<Shared>, d: &str, t0: Instant) {
    // Cheap pre-filter: only fully parse messages from watched channels.
    let Ok(c) = serde_json::from_str::<ChanOnly>(d) else { return };
    let Some(ch) = c.channel_id else { return };
    if !sh.is_on(ch) {
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(d) else { return };
    handle_message(sh, &v, d, t0, true);
}

fn handle_message(sh: &Arc<Shared>, v: &Value, raw: &str, t0: Instant, live: bool) {
    let Some(ch) = v["channel_id"].as_str() else { return };
    let Some(mid) = v["id"].as_str() else { return };
    let flags = v["flags"].as_u64().unwrap_or(0);

    // Ephemeral reply from the bot (e.g. "you joined the queue"): show it, and
    // treat clear "you're in" replies as joined.
    if flags & 64 != 0 {
        if live {
            let s = summary(v);
            if !s.is_empty() {
                let mut last = sh.last_reply.lock().unwrap();
                if *last != s {
                    sh.ui.log(format!("> {s}"));
                    *last = s.clone();
                }
                drop(last);
                if reply_means_joined(&s) {
                    mark_joined(sh, |t| t.channel == ch);
                } else if reply_means_full(&s) {
                    // Don't click again into a full queue: wait for the next update.
                    let mut any = false;
                    for t in sh.targets.lock().unwrap().values_mut() {
                        if t.channel == ch && !t.joined && !t.paused {
                            t.paused = true;
                            any = true;
                        }
                    }
                    if any {
                        sh.ui.send(Ev::Waiting(ch.parse().unwrap_or(0), true));
                    }
                }
            }
        }
        return;
    }
    // Partial MESSAGE_UPDATE without components: nothing to decide.
    let Some(comps) = v.get("components") else { return };

    let Some((custom_id, label)) = find_button(comps, &sh.job.keywords) else {
        // Button gone (queue closed) -> re-arm for when it comes back.
        sh.targets.lock().unwrap().remove(mid);
        return;
    };
    let in_list = !sh.me.is_empty()
        && (raw.contains(&format!("<@{}>", sh.me)) || raw.contains(&format!("<@!{}>", sh.me)));

    let fire = {
        let mut map = sh.targets.lock().unwrap();
        let t = map.entry(mid.to_string()).or_insert_with(|| Target {
            guild: v["guild_id"]
                .as_str()
                .map(str::to_string)
                .or_else(|| sh.chans.get(ch).map(|c| c.0.clone()))
                .unwrap_or_default(),
            channel: ch.to_string(),
            app: v["application_id"]
                .as_str()
                .or(v["author"]["id"].as_str())
                .unwrap_or_default()
                .to_string(),
            flags,
            custom_id: custom_id.clone(),
            label: label.clone(),
            joined: false,
            tries: 0,
            last_click: None,
            inflight: false,
            full: false,
            paused: false,
        });
        t.custom_id = custom_id;
        t.label = label;
        t.flags = flags;

        // "Queue (20/20)": full -> don't click (each click would only get "queue is full").
        let waiting_before = t.full || t.paused;
        let now_full = matches!(queue_count(raw), Some((n, m)) if m > 0 && n >= m);
        let opened = t.full && !now_full;
        t.full = now_full;
        if live {
            // fresh update from the bot: its earlier "full" reply no longer applies
            t.paused = false;
        }
        if opened {
            t.last_click = None; // spot just opened: click right now
        }
        let waiting_after = t.full || t.paused;
        if waiting_before != waiting_after && !t.joined && !in_list {
            let name = sh.chans.get(ch).map(|c| c.1.as_str()).unwrap_or("?");
            if waiting_after && sh.job.spam_full {
                sh.ui.log(format!("queue full in #{name}, spamming join until a spot opens"));
            } else if waiting_after {
                sh.ui.log(format!("queue full in #{name}, waiting for a free spot"));
            } else if opened {
                sh.ui.log(format!("spot opened in #{name}, clicking"));
            }
            sh.ui.send(Ev::Waiting(ch.parse().unwrap_or(0), waiting_after));
        }
        if in_list && !t.joined {
            t.joined = true;
            drop(map);
            announce_joined(sh, ch, "you're in the list");
            return;
        }
        if t.due(sh.job.retry_s, sh.job.spam_full) {
            t.inflight = true;
            t.tries += 1;
            t.last_click = Some(Instant::now());
            Some(t.clone())
        } else {
            None
        }
    };
    if let Some(t) = fire {
        let sh = sh.clone();
        let mid = mid.to_string();
        tokio::spawn(async move { click(&sh, t, mid, t0).await });
    }
}

/// Retry ticker: click every queue message we're not in yet whose retry time has come.
fn fire_due(sh: &Arc<Shared>) {
    let due: Vec<(String, Target)> = {
        let mut map = sh.targets.lock().unwrap();
        map.iter_mut()
            .filter(|(_, t)| sh.is_on(&t.channel) && t.due(sh.job.retry_s, sh.job.spam_full))
            .map(|(mid, t)| {
                t.inflight = true;
                t.tries += 1;
                t.last_click = Some(Instant::now());
                (mid.clone(), t.clone())
            })
            .collect()
    };
    for (mid, t) in due {
        let sh = sh.clone();
        tokio::spawn(async move { click(&sh, t, mid, Instant::now()).await });
    }
}

fn mark_joined(sh: &Arc<Shared>, pick: impl Fn(&Target) -> bool) {
    let mut newly = Vec::new();
    for t in sh.targets.lock().unwrap().values_mut() {
        if pick(t) && !t.joined {
            t.joined = true;
            newly.push(t.channel.clone());
        }
    }
    newly.dedup();
    for ch in newly {
        announce_joined(sh, &ch, "bot confirmed");
    }
}

fn announce_joined(sh: &Arc<Shared>, ch: &str, how: &str) {
    let name = sh.chans.get(ch).map(|c| c.1.as_str()).unwrap_or("?");
    sh.ui.log(format!("IN QUEUE in #{name} ({how}) - stopped clicking"));
    sh.ui.send(Ev::Joined(ch.parse().unwrap_or(0)));
    sh.job.push(&format!("{}: joined", crate::brand::B.name), format!("You're in the queue in #{name}"), 5, "white_check_mark");
    if sh.job.beep && sh.job.retry_s > 0.0 {
        crate::brand::sound();
    }
}

fn reply_means_full(s: &str) -> bool {
    let l = s.to_lowercase();
    l.contains("full") || l.contains("try again later")
}

/// Find "Queue (20/20)" (any case, markdown around it is fine) in the raw message JSON.
fn queue_count(raw: &str) -> Option<(u32, u32)> {
    let b = raw.as_bytes();
    let mut i = 0;
    while i + 5 <= b.len() {
        if b[i..i + 5].eq_ignore_ascii_case(b"queue") {
            // look for "(N/M)" shortly after the word
            let end = (i + 5 + 24).min(b.len());
            let mut j = i + 5;
            while j < end {
                if b[j] == b'(' {
                    if let Some(c) = parse_count(&b[j + 1..]) {
                        return Some(c);
                    }
                }
                j += 1;
            }
            i += 5;
        } else {
            i += 1;
        }
    }
    None
}

/// Parse "N/M)" at the start of `b`.
fn parse_count(b: &[u8]) -> Option<(u32, u32)> {
    let num = |b: &[u8]| -> Option<(u32, usize)> {
        let n = b.iter().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 || n > 4 {
            return None;
        }
        Some((std::str::from_utf8(&b[..n]).ok()?.parse().ok()?, n))
    };
    let (a, la) = num(b)?;
    if b.get(la) != Some(&b'/') {
        return None;
    }
    let (m, lm) = num(&b[la + 1..])?;
    (b.get(la + 1 + lm) == Some(&b')')).then_some((a, m))
}

/// Does an ephemeral bot reply say we're in? Errors / full / cooldown don't count.
fn reply_means_joined(s: &str) -> bool {
    let l = s.to_lowercase();
    let good = ["joined", "added to", "already in", "you are now in", "you're now in", "your position"];
    let bad = ["full", "not ", "cannot", "can't", "unable", "failed", "error", "cooldown", "wait ", "must "];
    good.iter().any(|g| l.contains(g)) && !bad.iter().any(|b| l.contains(b))
}

/// Depth-first search for an enabled, non-link button whose label matches a keyword.
/// Handles action rows as well as components-v2 containers / sections.
fn find_button(v: &Value, kws: &[String]) -> Option<(String, String)> {
    match v {
        Value::Array(a) => a.iter().find_map(|c| find_button(c, kws)),
        Value::Object(o) => {
            if o.get("type").and_then(Value::as_u64) == Some(2)
                && !o.get("disabled").and_then(Value::as_bool).unwrap_or(false)
            {
                if let Some(cid) = o.get("custom_id").and_then(Value::as_str) {
                    let label = o.get("label").and_then(Value::as_str).unwrap_or("");
                    let low = label.to_lowercase();
                    if kws.iter().any(|k| low.contains(k.as_str())) {
                        return Some((cid.to_string(), label.to_string()));
                    }
                }
            }
            o.get("components")
                .and_then(|c| find_button(c, kws))
                .or_else(|| o.get("accessory").and_then(|c| find_button(c, kws)))
        }
        _ => None,
    }
}

fn summary(v: &Value) -> String {
    let mut s = v["content"].as_str().unwrap_or("").to_string();
    if s.is_empty() {
        if let Some(e) = v["embeds"].get(0) {
            s = e["description"]
                .as_str()
                .or(e["title"].as_str())
                .unwrap_or("")
                .to_string();
        }
    }
    let s = s.replace('\n', " ");
    if s.chars().count() > 90 {
        format!("{}...", s.chars().take(90).collect::<String>())
    } else {
        s
    }
}

// ---------------------------------------------------------------- actions

fn snowflake() -> String {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    ((ms - 1_420_070_400_000) << 22).to_string()
}

async fn click(sh: &Arc<Shared>, t: Target, message: String, t0: Instant) {
    if sh.job.delay_ms > 0 && t.tries == 1 {
        tokio::time::sleep(Duration::from_millis(sh.job.delay_ms)).await;
    }
    let done = |sh: &Arc<Shared>| {
        if let Some(x) = sh.targets.lock().unwrap().get_mut(&message) {
            x.inflight = false;
        }
    };
    let Some(session) = sh.session.lock().unwrap().clone() else {
        if let Some(x) = sh.targets.lock().unwrap().get_mut(&message) {
            x.inflight = false;
            x.last_click = None;
            x.tries = x.tries.saturating_sub(1);
        }
        return;
    };
    let nonce = snowflake();
    let mut body = json!({
        "type": 3,
        "nonce": nonce,
        "channel_id": t.channel,
        "message_flags": t.flags,
        "message_id": message,
        "application_id": t.app,
        "session_id": session,
        "data": {"component_type": 2, "custom_id": t.custom_id}
    });
    if !t.guild.is_empty() {
        body["guild_id"] = json!(t.guild);
    }
    let first = t.tries == 1;
    if first {
        sh.nonces.lock().unwrap().insert(nonce);
    }
    let name = sh.chans.get(&t.channel).map(|c| c.1.as_str()).unwrap_or("?");
    let chan_id: u64 = t.channel.parse().unwrap_or(0);

    for _ in 0..3 {
        match sh.http.post(format!("{API}/interactions")).json(&body).send().await {
            Ok(r) if r.status().is_success() => {
                if first {
                    let ms = t0.elapsed().as_millis();
                    sh.ui.log(format!("CLICKED \"{}\" in #{name} - {ms} ms", t.label));
                    if sh.job.beep && sh.job.retry_s <= 0.0 {
                        crate::brand::sound();
                    }
                } else if t.tries % 10 == 0 {
                    sh.ui.log(format!("not in yet, still clicking #{name} (x{})", t.tries));
                }
                sh.ui.send(Ev::Clicked(chan_id, t.tries));
                done(sh);
                return;
            }
            Ok(r) if r.status() == 429 => {
                let v: Value = r.json().await.unwrap_or_default();
                let wait = v["retry_after"].as_f64().unwrap_or(0.5).min(5.0);
                if first {
                    sh.ui.log(format!("rate limited, retry in {wait:.2}s"));
                }
                tokio::time::sleep(Duration::from_secs_f64(wait)).await;
            }
            Ok(r) => {
                let st = r.status();
                if first || t.tries % 10 == 0 {
                    let txt = r.text().await.unwrap_or_default();
                    let txt: String = txt.chars().take(120).collect();
                    sh.ui.log(format!("click failed {st}: {txt}"));
                }
                done(sh);
                return;
            }
            Err(e) => {
                if first {
                    sh.ui.log(format!("click error: {e}"));
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
    }
    done(sh);
}

/// Fetch the latest messages of every watched channel and run them through the matcher.
async fn scan(sh: &Arc<Shared>, limit: u8, verbose: bool) {
    let on: Vec<&String> = sh.watched.iter().filter(|c| sh.is_on(c)).collect();
    let reads = on.into_iter().map(|ch| {
        let t0 = Instant::now();
        let req = sh.http.get(format!("{API}/channels/{ch}/messages?limit={limit}")).send();
        async move { (t0, req.await) }
    });
    for (t0, r) in futures_util::future::join_all(reads).await {
        match r {
            Ok(r) if r.status().is_success() => {
                if let Ok(Value::Array(msgs)) = r.json::<Value>().await {
                    for m in msgs.iter() {
                        let raw = serde_json::to_string(m).unwrap_or_default();
                        handle_message(sh, m, &raw, t0, false);
                    }
                }
            }
            Ok(r) if verbose => sh.ui.log(format!("read history failed ({})", r.status())),
            Err(e) if verbose => sh.ui.log(format!("read history: {e}")),
            _ => {}
        }
    }
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_join_in_action_row() {
        let v = json!([{"type":1,"components":[
            {"type":2,"style":4,"label":"Leave Queue","custom_id":"leave"},
            {"type":2,"style":3,"label":"Join Queue","custom_id":"join_q"}
        ]}]);
        let k = vec!["join".to_string()];
        assert_eq!(find_button(&v, &k).unwrap().0, "join_q");
    }

    #[test]
    fn skips_disabled_and_link_buttons() {
        let v = json!([{"type":1,"components":[
            {"type":2,"style":3,"label":"Join Queue","custom_id":"x","disabled":true},
            {"type":2,"style":5,"label":"Join site","url":"https://x"}
        ]}]);
        assert!(find_button(&v, &["join".to_string()]).is_none());
    }

    #[test]
    fn finds_v2_section_accessory() {
        let v = json!([{"type":17,"components":[
            {"type":9,"components":[{"type":10,"content":"Queue open"}],
             "accessory":{"type":2,"style":1,"label":"JOIN","custom_id":"v2"}}
        ]}]);
        assert_eq!(find_button(&v, &["join".to_string()]).unwrap().0, "v2");
    }

    #[test]
    fn reads_bot_replies() {
        assert!(reply_means_joined("You have joined the queue!"));
        assert!(reply_means_joined("You are already in the waitlist."));
        assert!(!reply_means_joined("The queue is full, you have not joined."));
        assert!(!reply_means_joined("You cannot join while on cooldown"));
    }

    #[test]
    fn retry_timing() {
        let mut t = Target {
            guild: String::new(), channel: String::new(), app: String::new(), flags: 0,
            custom_id: String::new(), label: String::new(),
            joined: false, tries: 0, last_click: None, inflight: false, full: false, paused: false,
        };
        assert!(t.due(0.0, false) && t.due(3.0, false));
        t.last_click = Some(Instant::now());
        assert!(!t.due(0.0, false) && !t.due(3.0, false));
        t.last_click = Some(Instant::now() - Duration::from_secs(4));
        assert!(!t.due(0.0, false) && t.due(3.0, false));
        // full queue: quiet mode waits, spam mode keeps clicking
        t.full = true;
        assert!(!t.due(3.0, false) && t.due(3.0, true));
        t.last_click = Some(Instant::now() - Duration::from_millis(600));
        assert!(t.due(0.5, true) && !t.due(1.0, true));
        t.joined = true;
        assert!(!t.due(3.0, true));
    }

    fn test_shared(retry_s: f64) -> Arc<Shared> {
        test_shared_with(retry_s, false)
    }

    fn test_shared_with(retry_s: f64, spam_full: bool) -> Arc<Shared> {
        let (tx, _rx) = std::sync::mpsc::channel();
        let enabled: Enabled = Arc::new(Mutex::new(["900".to_string()].into_iter().collect()));
        Arc::new(Shared {
            job: Job {
                token: "t".into(), channels: vec![900], enabled, keywords: vec!["join".into()],
                delay_ms: 0, poll_ms: 0, retry_s, spam_full, beep: false, ntfy_topic: String::new(),
            },
            ui: Ui { tx, ctx: eframe::egui::Context::default() },
            http: reqwest::Client::new(),
            watched: ["900".to_string()].into_iter().collect(),
            chans: [("900".to_string(), ("1".to_string(), "waitlist-eu · Sword".to_string()))].into_iter().collect(),
            session: Mutex::new(Some("sess".into())),
            me: "555".into(),
            targets: Mutex::new(HashMap::new()),
            last_reply: Mutex::new(String::new()),
            nonces: Mutex::new(HashSet::new()),
            subs_ok: AtomicBool::new(true),
            zlib_ok: AtomicBool::new(true),
        })
    }

    /// Shaped like the MCTiers waitlist message: embed listing the queue + Join Queue button.
    fn queue_msg(members: &[&str]) -> Value {
        let list: String = members.iter().enumerate().map(|(i, m)| format!("{}. <@{m}>\n", i + 1)).collect();
        json!({
            "id": "777", "channel_id": "900", "guild_id": "1", "author": {"id": "42"}, "flags": 0,
            "embeds": [{"description": format!("Queue ({}/20):\n{list}", members.len())}],
            "components": [{"type":1,"components":[{"type":2,"style":1,"label":"Join Queue","custom_id":"join-queue"}]}]
        })
    }

    #[tokio::test(flavor = "current_thread")]
    async fn keeps_trying_until_in_list_then_stops() {
        rustls::crypto::ring::default_provider().install_default().ok();
        let sh = test_shared(3.0);
        let full: Vec<&str> = (0..19).map(|_| "111").collect(); // 19/20: room left
        let m = queue_msg(&full);
        let raw = m.to_string();
        // Queue already open on start, we're not in it -> click.
        handle_message(&sh, &m, &raw, Instant::now(), false);
        {
            let map = sh.targets.lock().unwrap();
            let t = &map["777"];
            assert_eq!(t.tries, 1);
            assert!(!t.joined);
        }
        // Pretend the click finished 4s ago -> the next 10s update must click again.
        {
            let mut map = sh.targets.lock().unwrap();
            let t = map.get_mut("777").unwrap();
            t.inflight = false;
            t.last_click = Some(Instant::now() - Duration::from_secs(4));
        }
        handle_message(&sh, &m, &raw, Instant::now(), true);
        assert_eq!(sh.targets.lock().unwrap()["777"].tries, 2);
        // We show up in the list -> joined, no more clicks even after the interval.
        let mut with_me = full.clone();
        with_me[5] = "555";
        let m2 = queue_msg(&with_me);
        {
            let mut map = sh.targets.lock().unwrap();
            let t = map.get_mut("777").unwrap();
            t.inflight = false;
            t.last_click = Some(Instant::now() - Duration::from_secs(10));
        }
        handle_message(&sh, &m2, &m2.to_string(), Instant::now(), true);
        assert!(sh.targets.lock().unwrap()["777"].joined);
        // After our test we drop off the list: must NOT rejoin.
        handle_message(&sh, &m, &raw, Instant::now(), true);
        let t = sh.targets.lock().unwrap()["777"].clone();
        assert!(t.joined);
        assert_eq!(t.tries, 2);
        // Queue closes (button gone) -> re-armed for next time.
        let mut closed = m.clone();
        closed["components"] = json!([]);
        handle_message(&sh, &closed, &closed.to_string(), Instant::now(), true);
        assert!(sh.targets.lock().unwrap().is_empty());
    }

    #[test]
    fn parses_queue_count() {
        assert_eq!(queue_count(r#"The queue updates every 10 seconds.\n__**Queue** (20/20)__:\n1."#), Some((20, 20)));
        assert_eq!(queue_count("queue (7/20)"), Some((7, 20)));
        assert_eq!(queue_count("Join Queue"), None);
        assert!(reply_means_full("The queue is full. Try again later."));
        assert!(!reply_means_joined("The queue is full. Try again later."));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn full_queue_waits_then_clicks_when_spot_opens() {
        rustls::crypto::ring::default_provider().install_default().ok();
        let sh = test_shared(3.0);
        let twenty: Vec<&str> = (0..20).map(|_| "111").collect();
        let m = queue_msg(&twenty);
        // Full on start: no click.
        handle_message(&sh, &m, &m.to_string(), Instant::now(), false);
        assert_eq!(sh.targets.lock().unwrap()["777"].tries, 0);
        // Retry ticker must not click a full queue either.
        sh.targets.lock().unwrap().get_mut("777").unwrap().last_click = Some(Instant::now() - Duration::from_secs(60));
        fire_due(&sh);
        assert_eq!(sh.targets.lock().unwrap()["777"].tries, 0);
        // Update shows 19/20 -> click immediately.
        let m2 = queue_msg(&twenty[..19]);
        handle_message(&sh, &m2, &m2.to_string(), Instant::now(), true);
        assert_eq!(sh.targets.lock().unwrap()["777"].tries, 1);
        // Bot says "full" (we lost the race) -> paused, no retry spam.
        {
            let mut map = sh.targets.lock().unwrap();
            let t = map.get_mut("777").unwrap();
            t.inflight = false;
            t.last_click = Some(Instant::now() - Duration::from_secs(60));
        }
        let reply = json!({"id":"888","channel_id":"900","flags":64,"content":"The queue is full. Try again later."});
        handle_message(&sh, &reply, &reply.to_string(), Instant::now(), true);
        fire_due(&sh);
        assert_eq!(sh.targets.lock().unwrap()["777"].tries, 1);
        // Next live update still shows a free spot -> one more try.
        handle_message(&sh, &m2, &m2.to_string(), Instant::now(), true);
        assert_eq!(sh.targets.lock().unwrap()["777"].tries, 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn spam_mode_clicks_while_full_until_in() {
        rustls::crypto::ring::default_provider().install_default().ok();
        let sh = test_shared_with(1.0, true);
        let twenty: Vec<&str> = (0..20).map(|_| "111").collect();
        let m = queue_msg(&twenty);
        // Full on start: spam mode clicks anyway.
        handle_message(&sh, &m, &m.to_string(), Instant::now(), false);
        assert_eq!(sh.targets.lock().unwrap()["777"].tries, 1);
        // Bot says "full": spam mode doesn't pause; next tick after 1 s clicks again.
        let reply = json!({"id":"888","channel_id":"900","flags":64,"content":"The queue is full. Try again later."});
        handle_message(&sh, &reply, &reply.to_string(), Instant::now(), true);
        {
            let mut map = sh.targets.lock().unwrap();
            let t = map.get_mut("777").unwrap();
            t.inflight = false;
            t.last_click = Some(Instant::now() - Duration::from_millis(1100));
        }
        fire_due(&sh);
        assert_eq!(sh.targets.lock().unwrap()["777"].tries, 2);
        // Not again before the interval.
        sh.targets.lock().unwrap().get_mut("777").unwrap().inflight = false;
        fire_due(&sh);
        assert_eq!(sh.targets.lock().unwrap()["777"].tries, 2);
        // We appear in the list -> stop for good.
        let mut with_me = twenty.clone();
        with_me[19] = "555";
        let m2 = queue_msg(&with_me);
        handle_message(&sh, &m2, &m2.to_string(), Instant::now(), true);
        sh.targets.lock().unwrap().get_mut("777").unwrap().last_click = Some(Instant::now() - Duration::from_secs(60));
        fire_due(&sh);
        let t = sh.targets.lock().unwrap()["777"].clone();
        assert!(t.joined);
        assert_eq!(t.tries, 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn already_in_queue_on_start_does_not_click() {
        rustls::crypto::ring::default_provider().install_default().ok();
        let sh = test_shared(3.0);
        let m = queue_msg(&["111", "555"]);
        handle_message(&sh, &m, &m.to_string(), Instant::now(), false);
        let t = sh.targets.lock().unwrap()["777"].clone();
        assert!(t.joined);
        assert_eq!(t.tries, 0);
    }

    #[test]
    fn inflates_zlib_stream_across_frames() {
        use flate2::{Compress, Compression, FlushCompress};
        let mut c = Compress::new(Compression::default(), true);
        let mut inf = Inflater::new();
        for msg in [r#"{"op":10,"d":{"heartbeat_interval":41250}}"#, r#"{"op":11}"#] {
            let mut out = Vec::with_capacity(1024);
            c.compress_vec(msg.as_bytes(), &mut out, FlushCompress::Sync).unwrap();
            let (a, b) = out.split_at(out.len() / 2);
            assert!(inf.push(a).unwrap().is_none());
            assert_eq!(inf.push(b).unwrap().unwrap(), msg);
        }
    }
}

#[cfg(test)]
mod inflate_big {
    use super::*;
    #[test]
    fn big_ready_then_small_events() {
        use flate2::{Compress, Compression, FlushCompress};
        let mut c = Compress::new(Compression::default(), true);
        let mut inf = Inflater::new();
        let mut big = String::from("{\"op\":0,\"t\":\"READY\",\"d\":{\"x\":\"");
        let mut seed = 12345u64;
        while big.len() < 6_000_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            big.push_str(&format!("{:x}guild{}", seed, seed % 97));
        }
        big.push_str("\"}}");
        let msgs = vec![r#"{"op":10}"#.to_string(), big, r#"{"op":11}"#.to_string(), r#"{"op":0,"t":"MESSAGE_CREATE"}"#.to_string()];
        for m in &msgs {
            let mut out = Vec::with_capacity(m.len() + 1024);
            let before = c.total_in();
            c.compress_vec(m.as_bytes(), &mut out, FlushCompress::Sync).unwrap();
            assert_eq!((c.total_in() - before) as usize, m.len(), "compressor consumed all input");
            // websocket messages of up to 64KiB, suffix only on the last one
            let chunks: Vec<&[u8]> = out.chunks(65536).collect();
            let n = chunks.len();
            for (i, ch) in chunks.into_iter().enumerate() {
                let r = inf.push(ch).unwrap();
                if i + 1 < n { assert!(r.is_none()); } else { let got = r.unwrap(); assert_eq!(got.len(), m.len(), "len"); assert!(got == m.as_str(), "content"); }
            }
        }
    }
}
