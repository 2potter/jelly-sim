#![windows_subsystem = "windows"]

mod brand;
mod config;
mod discord;
mod notify;
mod web;
mod xmas;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Receiver, Sender, channel};

use config::Config;
use discord::{Ev, Status};
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, Stroke, TextEdit,
    TextStyle, Theme, Vec2, ViewportCommand, WindowLevel,
};

const W: f32 = 320.0;
const H: f32 = 520.0;

use brand::B;
const BG: Color32 = B.bg;
const FIELD: Color32 = B.field;
const LINE: Color32 = B.line;
const DIM: Color32 = B.dim;
const FG: Color32 = B.fg;
const RED: Color32 = B.hit;

fn main() -> eframe::Result {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cfg = Config::load();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(B.name)
            .with_inner_size([W, H])
            .with_min_inner_size([W, 420.0])
            .with_max_inner_size([520.0, 900.0])
            .with_icon(icon())
            .with_window_level(if cfg.on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal }),
        ..Default::default()
    };
    eframe::run_native(
        B.name,
        opts,
        Box::new(move |cc| {
            style(&cc.egui_ctx);
            Ok(Box::new(App::new(cfg)))
        }),
    )
}

#[derive(Default, Clone, Copy)]
struct ChanRt {
    tries: u32,
    joined: bool,
    waiting: bool,
    visible: Option<bool>,
}

struct App {
    cfg: Config,
    rt: tokio::runtime::Runtime,
    task: Option<tokio::task::JoinHandle<()>>,
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
    logs: VecDeque<String>,
    status: Status,
    status_text: String,
    show_token: bool,
    clicks: u32,
    /// channels switched on; shared live with the sniper task
    enabled: discord::Enabled,
    /// per-channel runtime info
    chan_rt: HashMap<u64, ChanRt>,
    add_text: String,
    /// showing the PHONE page instead of the main page
    phone_page: bool,
    /// phone panel server
    web_task: Option<tokio::task::JoinHandle<()>>,
    web_snap: Arc<Mutex<web::Snap>>,
    cmd_tx: Sender<web::Cmd>,
    cmd_rx: Receiver<web::Cmd>,
    web_url: String,
    xmas: xmas::Xmas,
}

impl App {
    fn new(cfg: Config) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let (tx, rx) = channel();
        let (cmd_tx, cmd_rx) = channel();
        let mut logs = VecDeque::new();
        logs.push_back(stamp("ready. paste token + add queue channels, hit START."));
        #[allow(unused_mut)]
        let mut app = Self {
            cfg,
            rt,
            task: None,
            tx,
            rx,
            logs,
            status: Status::Off,
            status_text: "idle".into(),
            show_token: false,
            clicks: 0,
            enabled: Arc::new(Mutex::new(HashSet::new())),
            chan_rt: HashMap::new(),
            add_text: String::new(),
            phone_page: false,
            web_task: None,
            web_snap: Arc::new(Mutex::new(web::Snap::default())),
            cmd_tx,
            cmd_rx,
            web_url: String::new(),
            xmas: xmas::Xmas::new(),
        };
        #[cfg(feature = "demo")]
        app.demo();
        app
    }

    /// Screenshot-only: `cargo run --features demo` with MCTS_DEMO=watching|clicked.
    /// Never part of the release exe.
    #[cfg(feature = "demo")]
    fn demo(&mut self) {
        let mode = std::env::var("MCTS_DEMO").unwrap_or_default();
        if mode.is_empty() {
            return;
        }
        self.cfg.token = "x".repeat(72);
        for (i, (name, server, on)) in [
            ("waitlist-eu", "MCTiers | Sword", true),
            ("waitlist-eu", "MCTiers | Axe", true),
            ("waitlist-eu", "MCTiers | Netherite Pot", true),
            ("waitlist-eu", "MCTiers | Crystal", false),
        ]
            .into_iter()
            .enumerate()
        {
            let id = 1_100_000_000_000_000_000 + i as u64;
            self.cfg.chans.push(config::Chan { id, name: name.into(), server: server.into(), on });
            self.chan_rt.insert(id, ChanRt { visible: Some(true), ..Default::default() });
        }
        self.logs.clear();
        if !mode.contains("stopped") {
            self.task = Some(self.rt.spawn(std::future::pending::<()>()));
            self.status = Status::Watching;
            self.status_text = "watching".into();
        }
        let mut lines = vec![
            "logged in as steve",
            "found 4/4 channels",
            "gateway ready, armed on 3 channels",
        ];
        if mode.contains("many") {
            for (i, server) in ["MCTiers | Mace", "MCTiers | SMP", "MCTiers | UHC", "MCTiers | Diamond Pot"].iter().enumerate() {
                let id = 1_100_000_000_000_000_010 + i as u64;
                self.cfg.chans.push(config::Chan { id, name: "waitlist-eu".into(), server: (*server).into(), on: true });
            }
        }
        if mode.contains("phone") {
            self.phone_page = true;
        }
        if mode.contains("clicked") {
            lines.extend([
                "queue full in #waitlist-eu · MCTiers | Axe, spamming join until a spot opens",
                "spot opened in #waitlist-eu · MCTiers | Sword, clicking",
                "CLICKED \"Join Queue\" in #waitlist-eu · MCTiers | Sword - 61 ms",
                "IN QUEUE in #waitlist-eu · MCTiers | Sword (you're in the list) - stopped clicking",
            ]);
            self.clicks = 1;
            self.chan_rt.insert(1_100_000_000_000_000_000, ChanRt { tries: 1, joined: true, visible: Some(true), ..Default::default() });
            self.chan_rt.insert(1_100_000_000_000_000_001, ChanRt { tries: 14, waiting: true, visible: Some(true), ..Default::default() });
        }
        for l in lines {
            self.push(l);
        }
    }

    fn running(&self) -> bool {
        self.task.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.cfg.save();
        let token = self.cfg.clean_token();
        let channels: Vec<u64> = self.cfg.chans.iter().map(|c| c.id).collect();
        if token.is_empty() {
            self.push("no token.");
            return;
        }
        if self.cfg.enabled_ids().is_empty() {
            self.push("add a queue channel (and switch it on).");
            return;
        }
        // Fresh shared set each run, so an aborted old task can't see new toggles.
        self.enabled = Arc::new(Mutex::new(
            self.cfg.enabled_ids().iter().map(|id| id.to_string()).collect(),
        ));
        let job = discord::Job {
            token,
            channels,
            enabled: self.enabled.clone(),
            keywords: {
                let k = self.cfg.keyword_list();
                if k.is_empty() { vec!["join".into()] } else { k }
            },
            delay_ms: self.cfg.delay_ms,
            poll_ms: self.cfg.poll_ms,
            retry_s: self.cfg.retry_s,
            spam_full: self.cfg.spam_full,
            beep: self.cfg.beep,
            ntfy_topic: if self.cfg.push { self.cfg.ntfy_topic.clone() } else { String::new() },
        };
        let ui = discord::Ui { tx: self.tx.clone(), ctx: ctx.clone() };
        // New run: forget old per-channel results.
        for rt in self.chan_rt.values_mut() {
            rt.tries = 0;
            rt.joined = false;
            rt.waiting = false;
        }
        self.task = Some(self.rt.spawn(discord::run(job, ui)));
    }

    fn stop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        self.status = Status::Off;
        self.status_text = "idle".into();
        self.push("stopped.");
    }

    /// Channel list: add box, then one row per channel with on/off, clicks and remove.
    fn channels_ui(&mut self, ui: &mut egui::Ui, running: bool) {
        let on = self.cfg.chans.iter().filter(|c| c.on).count();
        ui.horizontal(|ui| {
            caption(ui, "QUEUE CHANNELS");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{on}/{} on", self.cfg.chans.len())).size(9.5).color(DIM));
            });
        });
        ui.add_enabled_ui(!running, |ui| {
            ui.horizontal(|ui| {
                let bw = 28.0;
                let w = ui.available_width() - bw - ui.spacing().item_spacing.x;
                let r = ui.add_sized(
                    [w, 24.0],
                    TextEdit::singleline(&mut self.add_text).hint_text("paste channel link or id"),
                );
                paste_menu(&r);
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let plus = ui.add_sized([bw, 24.0], egui::Button::new(RichText::new("+").size(14.0)));
                if (enter || plus.clicked()) && !self.add_text.trim().is_empty() {
                    let text = std::mem::take(&mut self.add_text);
                    if self.cfg.add_channels(&text) == 0 {
                        self.push("no new channel id found in that.");
                    }
                    self.cfg.save();
                }
            })
            .response
            .on_disabled_hover_text("stop to add channels");
        });

        let row_h = 20.0;
        let mut remove = None;
        let mut toggled: Option<(u64, bool)> = None;
        egui::Frame::new()
            .fill(FIELD)
            .stroke(Stroke::new(1.0, LINE))
            .corner_radius(CornerRadius::same(3))
            .inner_margin(Margin::symmetric(6, 3))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.cfg.chans.is_empty() {
                    ui.add_sized(
                        [ui.available_width(), row_h],
                        egui::Label::new(RichText::new("no channels yet").size(11.0).color(DIM)),
                    );
                    return;
                }
                // Scroll bar in its own lane on the right, never on top of the "x" buttons.
                ui.spacing_mut().scroll = egui::style::ScrollStyle {
                    bar_width: 5.0,
                    bar_inner_margin: 6.0,
                    dormant_handle_opacity: 0.5,
                    ..egui::style::ScrollStyle::solid()
                };
                egui::ScrollArea::vertical()
                    .id_salt("chan_list")
                    .max_height(row_h * 4.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.spacing_mut().interact_size.y = row_h;
                        for (i, c) in self.cfg.chans.iter_mut().enumerate() {
                            let rt = self.chan_rt.get(&c.id).copied().unwrap_or_default();
                            let vis = rt.visible;
                            ui.horizontal(|ui| {
                                let name = if c.name.is_empty() { c.id.to_string() } else { format!("#{}", c.name) };
                                let col = if rt.joined { RED } else if !c.on { DIM } else if vis == Some(false) { Color32::from_gray(150) } else { FG };
                                let name = if vis == Some(false) { format!("{name}  (no access)") } else { name };
                                // "#waitlist-eu · MCTiers Sword": channel bright, server dim, shortened to fit.
                                let busy = rt.joined || rt.waiting || rt.tries > 0;
                                let room = (if busy { 34usize } else { 46 }).saturating_sub(name.chars().count() + 3);
                                let server = short(&c.server, room);
                                let mut job = egui::text::LayoutJob::default();
                                let font = FontId::proportional(11.5);
                                job.append(&name, 0.0, egui::TextFormat::simple(font.clone(), col));
                                if !server.is_empty() {
                                    let scol = if rt.joined { RED.gamma_multiply(0.8) } else { DIM };
                                    job.append(&format!(" · {server}"), 0.0, egui::TextFormat::simple(FontId::proportional(10.5), scol));
                                }
                                let mut on = c.on;
                                let tip = if c.server.is_empty() { name.clone() } else { format!("{name} in {}", c.server) };
                                if ui.checkbox(&mut on, job).on_hover_text(tip).changed() {
                                    toggled = Some((c.id, on));
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let x = ui.add_enabled(
                                        !running,
                                        egui::Button::new(RichText::new("x").size(10.5).color(DIM)).frame(false),
                                    );
                                    if x.clicked() {
                                        remove = Some(i);
                                    }
                                    if rt.joined {
                                        ui.label(RichText::new("IN QUEUE").size(10.0).strong().color(RED));
                                    } else if rt.waiting && self.cfg.spam_full && running {
                                        ui.label(RichText::new(format!("full · spam x{}", rt.tries)).size(10.0).color(DIM));
                                    } else if rt.waiting {
                                        ui.label(RichText::new("full · waiting").size(10.0).color(DIM));
                                    } else if rt.tries > 0 {
                                        ui.label(RichText::new(format!("trying x{}", rt.tries)).size(10.0).color(DIM));
                                    }
                                });
                            });
                        }
                    });
            });
        if let Some(i) = remove {
            self.cfg.chans.remove(i);
            self.cfg.save();
        }
        if let Some((id, on)) = toggled {
            self.set_chan_on(id, on);
        }
    }

    /// Switch a channel on/off (from the PC list or the phone), live if running.
    fn set_chan_on(&mut self, id: u64, on: bool) {
        let Some(c) = self.cfg.chans.iter_mut().find(|c| c.id == id) else { return };
        c.on = on;
        {
            let mut set = self.enabled.lock().unwrap();
            if on { set.insert(id.to_string()); } else { set.remove(&id.to_string()); }
        }
        self.cfg.save();
        if self.running() {
            let n = self.enabled.lock().unwrap().len();
            self.push(&format!("armed on {n} channel{}", if n == 1 { "" } else { "s" }));
        }
    }

    fn start_web(&mut self, ctx: &egui::Context) {
        if self.web_task.is_some() {
            return;
        }
        let port = self.cfg.web_port;
        let ip = web::lan_ip().map(|i| i.to_string()).unwrap_or_else(|| "this-pc-ip".into());
        self.web_url = format!("http://{ip}:{port}/?k={}", self.cfg.web_key);
        let w = Arc::new(web::Web {
            snap: self.web_snap.clone(),
            cmd: self.cmd_tx.clone(),
            ctx: ctx.clone(),
            key: self.cfg.web_key.clone(),
        });
        let ui = discord::Ui { tx: self.tx.clone(), ctx: ctx.clone() };
        self.web_task = Some(self.rt.spawn(async move {
            if let Err(e) = web::serve(port, w).await {
                let _ = ui.tx.send(Ev::Log(format!("phone panel failed: {e}")));
                ui.ctx.request_repaint();
            }
        }));
    }

    fn stop_web(&mut self) {
        if let Some(t) = self.web_task.take() {
            t.abort();
        }
    }

    fn snapshot(&self) -> web::Snap {
        web::Snap {
            status: match self.status {
                Status::Off => "off",
                Status::Connecting => "connecting",
                Status::Watching => "watching",
                Status::Error => "error",
            }
            .into(),
            status_text: self.status_text.clone(),
            running: self.running(),
            clicks: self.clicks,
            spam: self.cfg.spam_full,
            xmas: self.cfg.xmas,
            chans: self
                .cfg
                .chans
                .iter()
                .map(|c| {
                    let rt = self.chan_rt.get(&c.id).copied().unwrap_or_default();
                    web::SnapChan {
                        id: c.id.to_string(),
                        name: c.name.clone(),
                        server: c.server.clone(),
                        on: c.on,
                        joined: rt.joined,
                        waiting: rt.waiting,
                        tries: rt.tries,
                        no_access: rt.visible == Some(false),
                    }
                })
                .collect(),
            logs: self.logs.iter().rev().take(150).rev().cloned().collect(),
        }
    }

    /// The PHONE page: phone panel (QR) + push notifications.
    fn phone_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // -- phone panel
        let mut web_on = self.cfg.phone_web;
        if ui.checkbox(&mut web_on, RichText::new("phone panel (same Wi-Fi)").size(12.0)).changed() {
            self.cfg.phone_web = web_on;
            self.cfg.save();
            if web_on { self.start_web(ctx) } else { self.stop_web() }
        }
        if self.cfg.phone_web {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                qr(ui, &self.web_url, 118.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new("scan with your phone camera").size(10.5).color(FG));
                    ui.label(RichText::new("then Share > Add to Home Screen").size(10.0).color(DIM));
                    ui.add_space(2.0);
                    ui.label(RichText::new("first time on PC: allow the Windows firewall popup (private networks)").size(10.0).color(DIM));
                    ui.add_space(4.0);
                    if ui.button(RichText::new("copy link").size(10.5)).clicked() {
                        ctx.copy_text(self.web_url.clone());
                        self.push("phone link copied.");
                    }
                });
            });
            ui.label(RichText::new(&self.web_url).monospace().size(9.0).color(DIM));
        }
        ui.add_space(8.0);
        thin_line(ui);
        ui.add_space(8.0);

        // -- push notifications
        if ui.checkbox(&mut self.cfg.push, RichText::new("notify my phone when it joins").size(12.0)).changed() {
            self.cfg.save();
            if self.running() {
                self.push("restart (STOP / START) to apply notifications.");
            }
        }
        ui.add_space(2.0);
        ui.label(RichText::new("1. install the free \"ntfy\" app (App Store / Play Store)").size(10.5).color(FG));
        ui.label(RichText::new("2. tap + and subscribe to this topic:").size(10.5).color(FG));
        ui.horizontal(|ui| {
            ui.label(RichText::new(&self.cfg.ntfy_topic).monospace().size(12.0).color(Color32::WHITE));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(RichText::new("copy").size(10.5)).clicked() {
                    ctx.copy_text(self.cfg.ntfy_topic.clone());
                    self.push("topic copied.");
                }
            });
        });
        ui.label(RichText::new("3. keep it secret: anyone with the topic sees your alerts").size(10.0).color(DIM));
        ui.add_space(6.0);
        let test = egui::Button::new(RichText::new("send test notification").size(11.5));
        if ui.add_sized([ui.available_width(), 26.0], test).clicked() {
            let topic = self.cfg.ntfy_topic.clone();
            let ui_tx = discord::Ui { tx: self.tx.clone(), ctx: ctx.clone() };
            self.push("sending test notification...");
            self.rt.spawn(async move {
                let r = notify::send(&topic, B.name, "Test: notifications work.", 4, "bell").await;
                let _ = ui_tx.tx.send(Ev::Log(match r {
                    Ok(()) => "test sent. check your phone.".into(),
                    Err(e) => format!("test failed: {e}"),
                }));
                ui_tx.ctx.request_repaint();
            });
        }
    }

    fn push(&mut self, s: &str) {
        self.logs.push_back(stamp(s));
        while self.logs.len() > 300 {
            self.logs.pop_front();
        }
    }
}

impl eframe::App for App {
    /// Runs even while the window is minimized: drain events, phone commands, refresh phone state.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.cfg.phone_web && self.web_task.is_none() {
            self.start_web(ctx);
        }
        while let Ok(c) = self.cmd_rx.try_recv() {
            match c {
                web::Cmd::Start => {
                    if !self.running() {
                        self.push("start (from phone)");
                        self.start(ctx);
                    }
                }
                web::Cmd::Stop => {
                    if self.running() {
                        self.stop();
                    }
                }
                web::Cmd::Toggle(id) => {
                    if let Some(on) = self.cfg.chans.iter().find(|c| c.id == id).map(|c| !c.on) {
                        self.set_chan_on(id, on);
                    }
                }
            }
        }
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Ev::Log(s) => self.push(&s),
                Ev::Status(st, s) => {
                    self.status = st;
                    self.status_text = s;
                }
                Ev::Chan(id, name, server, ok) => {
                    self.chan_rt.entry(id).or_default().visible = Some(ok);
                    if let Some(c) = self.cfg.chans.iter_mut().find(|c| c.id == id) {
                        if ok && !name.is_empty() && (c.name != name || (!server.is_empty() && c.server != server)) {
                            c.name = name;
                            if !server.is_empty() {
                                c.server = server;
                            }
                            self.cfg.save();
                        }
                    }
                }
                Ev::Clicked(id, n) => {
                    self.clicks += 1;
                    let rt = self.chan_rt.entry(id).or_default();
                    rt.tries = rt.tries.max(n);
                }
                Ev::Waiting(id, w) => {
                    self.chan_rt.entry(id).or_default().waiting = w;
                }
                Ev::Joined(id) => {
                    self.chan_rt.entry(id).or_default().joined = true;
                }
            }
        }
        if self.task.is_some() && !self.running() && self.status != Status::Error {
            self.task = None;
            self.status = Status::Off;
            self.status_text = "idle".into();
        }
        if self.web_task.is_some() {
            *self.web_snap.lock().unwrap() = self.snapshot();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let running = self.running();

        let full = ui.max_rect();
        let margin = if self.cfg.xmas { xmas::MARGIN } else { 12 };
        egui::Frame::new().fill(BG).inner_margin(Margin::same(margin)).show(ui, |ui| {
            ui.set_min_size(ui.available_size());

            // ---- header
            ui.horizontal(|ui| {
                let title = ui.label(RichText::new(B.header).strong().size(13.0).color(FG));
                if self.cfg.xmas {
                    xmas::hat(ui.painter(), title.rect);
                }
                let label = if self.phone_page { "< back" } else { "phone" };
                let b = egui::Button::new(RichText::new(label).size(10.0)).min_size(Vec2::new(0.0, 18.0));
                if ui.add(b).clicked() {
                    self.phone_page = !self.phone_page;
                }
                let snow = ui
                    .add(egui::Button::new("").min_size(Vec2::new(20.0, 18.0)))
                    .on_hover_text("christmas lights + snow on/off");
                xmas::snowflake(ui.painter(), snow.rect, if self.cfg.xmas { Color32::from_rgb(190, 225, 255) } else { DIM });
                if snow.clicked() {
                    self.cfg.xmas = !self.cfg.xmas;
                    self.cfg.save();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (dot, txt) = match self.status {
                        Status::Off => (Color32::from_gray(70), DIM),
                        Status::Connecting => (Color32::from_gray(150), DIM),
                        Status::Watching => (B.accent, FG),
                        Status::Error => (Color32::from_gray(70), FG),
                    };
                    let label = if self.status == Status::Error {
                        format!("! {}", self.status_text)
                    } else {
                        self.status_text.clone()
                    };
                    ui.label(RichText::new(label.to_uppercase()).size(10.5).color(txt));
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                    ui.painter().circle_filled(r.center(), 3.5, dot);
                    if self.status == Status::Watching {
                        ui.painter().circle_stroke(r.center(), 6.0, Stroke::new(1.0, Color32::from_gray(90)));
                    }
                });
            });
            ui.add_space(6.0);
            thin_line(ui);
            ui.add_space(8.0);

            if self.phone_page {
                self.phone_ui(ui, &ctx);
                return;
            }

            // ---- settings
            ui.add_enabled_ui(!running, |ui| {
                caption(ui, "DISCORD TOKEN");
                ui.horizontal(|ui| {
                    let bw = 40.0;
                    let w = ui.available_width() - bw - ui.spacing().item_spacing.x;
                    let r = ui.add_sized(
                        [w, 24.0],
                        TextEdit::singleline(&mut self.cfg.token)
                            .password(!self.show_token)
                            .hint_text("paste token (ctrl+v or right-click)"),
                    );
                    paste_menu(&r);
                    let eye = if self.show_token { "hide" } else { "show" };
                    if ui.add_sized([bw, 24.0], egui::Button::new(RichText::new(eye).size(10.0))).clicked() {
                        self.show_token = !self.show_token;
                    }
                });
                ui.add_space(6.0);
                ui.columns(4, |c| {
                    caption(&mut c[0], "BUTTON");
                    let r = c[0].add_sized([c[0].available_width(), 24.0], TextEdit::singleline(&mut self.cfg.keywords));
                    paste_menu(&r);
                    caption(&mut c[1], "DELAY MS");
                    c[1].add_sized([c[1].available_width(), 24.0], egui::DragValue::new(&mut self.cfg.delay_ms).range(0..=5000).speed(5));
                    caption(&mut c[2], "POLL MS");
                    c[2].add_sized([c[2].available_width(), 24.0], egui::DragValue::new(&mut self.cfg.poll_ms).range(0..=60000).speed(50))
                        .on_hover_text("backup polling, 0 = off. use 1500+ if live events don't come through");
                    caption(&mut c[3], "RETRY S");
                    c[3].add_sized([c[3].available_width(), 24.0], egui::DragValue::new(&mut self.cfg.retry_s).range(0.0..=120.0).speed(0.05).fixed_decimals(1))
                        .on_hover_text("click again every N seconds until you're in the queue (min 0.3). 0 = click once");
                });
            });
            ui.add_space(6.0);
            self.channels_ui(ui, running);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.cfg.beep, RichText::new(B.sound_label).size(11.5));
                ui.add_enabled_ui(!running, |ui| {
                    ui.checkbox(&mut self.cfg.spam_full, RichText::new("spam").size(11.5))
                        .on_hover_text("keep clicking while the queue shows full, every RETRY S seconds.\nfaster than waiting for the 10 s queue refresh, but the bot replies \"queue is full\" each time");
                });
                if ui.checkbox(&mut self.cfg.on_top, RichText::new("on top").size(11.5)).changed() {
                    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(if self.cfg.on_top {
                        WindowLevel::AlwaysOnTop
                    } else {
                        WindowLevel::Normal
                    }));
                    self.cfg.save();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("clicks {}", self.clicks)).size(11.0).color(DIM));
                });
            });
            ui.add_space(8.0);

            // ---- start / stop
            let (text, fill, fg) = if running {
                ("STOP", BG, FG)
            } else {
                ("START", B.accent, B.on_accent)
            };
            let btn = egui::Button::new(RichText::new(text).strong().size(13.0).color(fg))
                .fill(fill)
                .stroke(Stroke::new(1.0, B.accent))
                .corner_radius(CornerRadius::same(3));
            if ui.add_sized([ui.available_width(), 32.0], btn).clicked() {
                if running { self.stop() } else { self.start(&ctx) }
            }
            ui.add_space(10.0);

            // ---- log
            ui.horizontal(|ui| {
                caption(ui, "LOG");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(egui::Label::new(RichText::new("clear").size(10.0).color(DIM)).sense(egui::Sense::click())).clicked() {
                        self.logs.clear();
                    }
                });
            });
            egui::Frame::new()
                .fill(FIELD)
                .stroke(Stroke::new(1.0, LINE))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ui.set_min_size(ui.available_size().max(Vec2::new(0.0, 70.0)));
                    egui::ScrollArea::vertical()
                        .id_salt("log")
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for l in &self.logs {
                                let c = if l.contains("IN QUEUE") { RED } else if l.contains("CLICKED") { B.bright } else { B.log };
                                ui.label(RichText::new(l).monospace().size(10.5).color(c));
                            }
                        });
                });
        });
        if self.cfg.xmas {
            self.xmas.paint(&ctx, full);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.cfg.save();
    }
}

fn stamp(s: &str) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let local = secs as i64 + utc_offset_secs();
    let t = local.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02} {s}", t / 3600, (t / 60) % 60, t % 60)
}

#[cfg(windows)]
fn utc_offset_secs() -> i64 {
    use std::sync::OnceLock;
    static OFF: OnceLock<i64> = OnceLock::new();
    *OFF.get_or_init(|| {
        #[repr(C)]
        struct SystemTime { y: u16, m: u16, dow: u16, d: u16, h: u16, mi: u16, s: u16, ms: u16 }
        #[repr(C)]
        struct Tzi { bias: i32, sn: [u16; 32], sd: SystemTime, sb: i32, dn: [u16; 32], dd: SystemTime, db: i32 }
        unsafe extern "system" {
            fn GetTimeZoneInformation(tzi: *mut Tzi) -> u32;
        }
        let mut tzi: Tzi = unsafe { std::mem::zeroed() };
        let r = unsafe { GetTimeZoneInformation(&mut tzi) };
        let bias = tzi.bias + if r == 2 { tzi.db } else { tzi.sb };
        -(bias as i64) * 60
    })
}

#[cfg(not(windows))]
fn utc_offset_secs() -> i64 {
    0
}

/// Right-click menu on a text field: Paste / Clear.
fn paste_menu(r: &egui::Response) {
    r.context_menu(|ui| {
        if ui.button("Paste").clicked() {
            r.request_focus();
            ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste);
            ui.close();
        }
    });
}

/// Draw `text` as a QR code (black on white, with quiet zone).
fn qr(ui: &mut egui::Ui, text: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 2.0, Color32::WHITE);
    let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else { return };
    let w = code.width();
    let quiet = 2;
    let m = size / (w + quiet * 2) as f32;
    for y in 0..w {
        for x in 0..w {
            if code[(x, y)] == qrcode::Color::Dark {
                let min = rect.min + Vec2::new((x + quiet) as f32 * m, (y + quiet) as f32 * m);
                p.rect_filled(egui::Rect::from_min_size(min, Vec2::splat(m + 0.3)), 0.0, Color32::BLACK);
            }
        }
    }
}

/// Shorten `s` to at most `max` characters with an ellipsis.
fn short(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else if max <= 1 {
        String::new()
    } else {
        format!("{}…", s.chars().take(max - 1).collect::<String>().trim_end())
    }
}

fn caption(ui: &mut egui::Ui, s: &str) {
    ui.label(RichText::new(s).size(9.5).color(DIM));
}

fn thin_line(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 0.0, LINE);
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(Theme::Dark);
    ctx.style_mut_of(Theme::Dark, |s| {
        s.spacing.item_spacing = Vec2::new(6.0, 4.0);
        s.spacing.button_padding = Vec2::new(6.0, 3.0);
        s.spacing.interact_size.y = 22.0;
        s.text_styles.insert(TextStyle::Body, FontId::proportional(12.5));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(12.5));
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(11.0));

        let v = &mut s.visuals;
        v.dark_mode = true;
        v.panel_fill = BG;
        v.window_fill = BG;
        v.extreme_bg_color = FIELD;
        v.faint_bg_color = FIELD;
        v.override_text_color = None;
        v.weak_text_color = Some(Color32::from_gray(85));
        v.selection.bg_fill = B.selection;
        v.selection.stroke = Stroke::new(1.0, B.accent);
        v.text_edit_bg_color = Some(FIELD);

        let r = CornerRadius::same(3);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = BG;
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, FG);
        for (st, bg, line, fg) in [
            (&mut w.inactive, FIELD, LINE, FG.gamma_multiply(0.85)),
            (&mut w.hovered, B.hover_bg, B.hover_line, FG),
            (&mut w.active, B.active_bg, B.accent, FG),
            (&mut w.open, B.hover_bg, B.hover_line, FG),
        ] {
            st.bg_fill = bg;
            st.weak_bg_fill = bg;
            st.bg_stroke = Stroke::new(1.0, line);
            st.fg_stroke = Stroke::new(1.0, fg);
            st.corner_radius = r;
            st.expansion = 0.0;
        }
    });
}

/// 32x32 crosshair icon, white on black, generated at startup (no asset files).
fn icon() -> egui::IconData {
    let n = 32usize;
    let mut rgba = vec![0u8; n * n * 4];
    let c = (n as f32 - 1.0) / 2.0;
    for y in 0..n {
        for x in 0..n {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let d = (dx * dx + dy * dy).sqrt();
            let ring = (d - 11.0).abs() < 1.3;
            let cross = (dx.abs() < 1.0 && dy.abs() > 4.0 && dy.abs() < 15.0)
                || (dy.abs() < 1.0 && dx.abs() > 4.0 && dx.abs() < 15.0);
            let dot = d < 1.8;
            let i = (y * n + x) * 4;
            let on = ring || cross || dot;
            let bg = d < 15.5;
            let (fg, bgc) = B.icon;
            let c = if on { fg } else { bgc };
            rgba[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], if on || bg { 255 } else { 0 }]);
        }
    }
    egui::IconData { rgba, width: n as u32, height: n as u32 }
}
