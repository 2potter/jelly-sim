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
const GATEWAY: &str = "wss://gateway.discord.gg/?v=9&encoding=json&compress=zlib-stream";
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
    /// channel id, resolved name (empty if not visible), visible?
    Chan(u64, String, bool),
    /// a join button was clicked in this channel
    Clicked(u64),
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
    pub beep: bool,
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
    /// message ids we already clicked; cleared when the button disappears (re-arm)
    clicked: Mutex<HashSet<String>>,
    /// nonces of our own clicks, to report INTERACTION_SUCCESS / FAILURE
    nonces: Mutex<HashSet<String>>,
    subs_ok: AtomicBool,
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
    match http.get(format!("{API}/users/@me")).send().await {
        Ok(r) if r.status().is_success() => {
            let v: Value = r.json().await.unwrap_or_default();
            let name = v["global_name"]
                .as_str()
                .or(v["username"].as_str())
                .unwrap_or("?");
            ui.log(format!("logged in as {name}"));
        }
        Ok(r) if r.status() == 401 => {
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
    let mut chans = HashMap::new();
    for (id, r) in futures_util::future::join_all(lookups).await {
        match r {
            Ok(r) if r.status().is_success() => {
                let v: Value = r.json().await.unwrap_or_default();
                let gid = v["guild_id"].as_str().unwrap_or("").to_string();
                let name = v["name"].as_str().unwrap_or("?").to_string();
                ui.send(Ev::Chan(id, name.clone(), true));
                chans.insert(id.to_string(), (gid, name));
            }
            Ok(r) => {
                ui.log(format!("can't see channel {id} ({})", r.status()));
                ui.send(Ev::Chan(id, String::new(), false));
            }
            Err(e) => ui.log(format!("channel {id}: {e}")),
        }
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
        clicked: Mutex::new(HashSet::new()),
        nonces: Mutex::new(HashSet::new()),
        subs_ok: AtomicBool::new(true),
    });

    let mut backoff = 1u64;
    loop {
        sh.ui.status(Status::Connecting, "connecting");
        let started = Instant::now();
        match gateway(&sh).await {
            Stop::Fatal(why) => {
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
            if self.out.capacity() - self.out.len() < 8192 {
                self.out.reserve(input.len().max(8192) * 4);
            }
            let before = self.z.total_in();
            self.z
                .decompress_vec(input, &mut self.out, FlushDecompress::Sync)
                .map_err(|e| e.to_string())?;
            let used = (self.z.total_in() - before) as usize;
            input = &input[used..];
            let full = self.out.len() == self.out.capacity();
            if input.is_empty() && !full {
                break;
            }
            if used == 0 && !full {
                break;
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
    let ws = match tokio_tungstenite::connect_async_with_config(GATEWAY, Some(cfg), true).await {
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
                    Message::Binary(b) => match zlib.push(b) {
                        Ok(Some(s)) => s,
                        Ok(None) => continue,
                        Err(e) => return Stop::Retry(format!("inflate error: {e}")),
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
    handle_message(sh, &v, t0, true);
}

fn handle_message(sh: &Arc<Shared>, v: &Value, t0: Instant, live: bool) {
    let Some(ch) = v["channel_id"].as_str() else { return };
    let Some(mid) = v["id"].as_str() else { return };
    let flags = v["flags"].as_u64().unwrap_or(0);

    // Ephemeral reply from the bot (e.g. "you joined the queue"): show it.
    if flags & 64 != 0 {
        if live {
            let s = summary(v);
            if !s.is_empty() {
                sh.ui.log(format!("> {s}"));
            }
        }
        return;
    }
    // Partial MESSAGE_UPDATE without components: nothing to decide.
    let Some(comps) = v.get("components") else { return };

    match find_button(comps, &sh.job.keywords) {
        None => {
            // Button gone (queue closed) -> re-arm for when it comes back.
            sh.clicked.lock().unwrap().remove(mid);
        }
        Some((custom_id, label)) => {
            if !sh.clicked.lock().unwrap().insert(mid.to_string()) {
                return;
            }
            let guild = v["guild_id"]
                .as_str()
                .map(str::to_string)
                .or_else(|| sh.chans.get(ch).map(|c| c.0.clone()))
                .unwrap_or_default();
            let app = v["application_id"]
                .as_str()
                .or(v["author"]["id"].as_str())
                .unwrap_or_default()
                .to_string();
            let sh = sh.clone();
            let ch = ch.to_string();
            let mid = mid.to_string();
            tokio::spawn(async move {
                click(&sh, guild, ch, mid, app, flags, custom_id, label, t0).await;
            });
        }
    }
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

#[allow(clippy::too_many_arguments)]
async fn click(
    sh: &Arc<Shared>,
    guild: String,
    channel: String,
    message: String,
    app: String,
    flags: u64,
    custom_id: String,
    label: String,
    t0: Instant,
) {
    if sh.job.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(sh.job.delay_ms)).await;
    }
    let Some(session) = sh.session.lock().unwrap().clone() else {
        sh.clicked.lock().unwrap().remove(&message);
        return;
    };
    let nonce = snowflake();
    let mut body = json!({
        "type": 3,
        "nonce": nonce,
        "channel_id": channel,
        "message_flags": flags,
        "message_id": message,
        "application_id": app,
        "session_id": session,
        "data": {"component_type": 2, "custom_id": custom_id}
    });
    if !guild.is_empty() {
        body["guild_id"] = json!(guild);
    }
    sh.nonces.lock().unwrap().insert(nonce);
    let name = sh.chans.get(&channel).map(|c| c.1.as_str()).unwrap_or("?");

    for _ in 0..3 {
        match sh.http.post(format!("{API}/interactions")).json(&body).send().await {
            Ok(r) if r.status().is_success() => {
                let ms = t0.elapsed().as_millis();
                sh.ui.log(format!("CLICKED \"{label}\" in #{name} - {ms} ms"));
                sh.ui.send(Ev::Clicked(channel.parse().unwrap_or(0)));
                if sh.job.beep {
                    beep();
                }
                return;
            }
            Ok(r) if r.status() == 429 => {
                let v: Value = r.json().await.unwrap_or_default();
                let wait = v["retry_after"].as_f64().unwrap_or(0.5).min(5.0);
                sh.ui.log(format!("rate limited, retry in {wait:.2}s"));
                tokio::time::sleep(Duration::from_secs_f64(wait)).await;
            }
            Ok(r) => {
                let st = r.status();
                let txt = r.text().await.unwrap_or_default();
                let txt: String = txt.chars().take(120).collect();
                sh.ui.log(format!("click failed {st}: {txt}"));
                return;
            }
            Err(e) => {
                sh.ui.log(format!("click error: {e}"));
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
    }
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
                        handle_message(sh, m, t0, false);
                    }
                }
            }
            Ok(r) if verbose => sh.ui.log(format!("read history failed ({})", r.status())),
            Err(e) if verbose => sh.ui.log(format!("read history: {e}")),
            _ => {}
        }
    }
}

#[cfg(windows)]
fn beep() {
    std::thread::spawn(|| unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::Beep(1400, 90);
        windows_sys::Win32::System::Diagnostics::Debug::Beep(1900, 120);
    });
}

#[cfg(not(windows))]
fn beep() {}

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
