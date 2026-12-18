#![windows_subsystem = "windows"]

mod config;
mod discord;

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, channel};

use config::Config;
use discord::{Ev, Status};
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, Stroke, TextEdit,
    TextStyle, Theme, Vec2, ViewportCommand, WindowLevel,
};

const W: f32 = 320.0;
const H: f32 = 430.0;

const BG: Color32 = Color32::from_rgb(0, 0, 0);
const FIELD: Color32 = Color32::from_rgb(14, 14, 14);
const LINE: Color32 = Color32::from_rgb(42, 42, 42);
const DIM: Color32 = Color32::from_rgb(120, 120, 120);
const FG: Color32 = Color32::from_rgb(235, 235, 235);

fn main() -> eframe::Result {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cfg = Config::load();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MCTiers Sniper")
            .with_inner_size([W, H])
            .with_min_inner_size([W, 340.0])
            .with_max_inner_size([520.0, 900.0])
            .with_icon(icon())
            .with_window_level(if cfg.on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal }),
        ..Default::default()
    };
    eframe::run_native(
        "MCTiers Sniper",
        opts,
        Box::new(move |cc| {
            style(&cc.egui_ctx);
            Ok(Box::new(App::new(cfg)))
        }),
    )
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
}

impl App {
    fn new(cfg: Config) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let (tx, rx) = channel();
        let mut logs = VecDeque::new();
        logs.push_back(stamp("ready. paste token + queue channel id, hit START."));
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
        self.cfg.channels = "https://discord.com/channels/1000000000000000000/1100000000000000000".into();
        self.logs.clear();
        self.task = Some(self.rt.spawn(std::future::pending::<()>()));
        self.status = Status::Watching;
        self.status_text = "watching".into();
        let mut lines = vec![
            "logged in as steve",
            "watching #sword-queue",
            "gateway ready, armed on 1 channel",
        ];
        if mode == "clicked" {
            lines.extend([
                "CLICKED \"Join Queue\" in #sword-queue - 61 ms",
                "bot accepted the click",
                "> You have joined the queue. Position: 1",
            ]);
            self.clicks = 1;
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
        let channels = self.cfg.channel_ids();
        if token.is_empty() {
            self.push("no token.");
            return;
        }
        if channels.is_empty() {
            self.push("no channel id.");
            return;
        }
        let job = discord::Job {
            token,
            channels,
            keywords: {
                let k = self.cfg.keyword_list();
                if k.is_empty() { vec!["join".into()] } else { k }
            },
            delay_ms: self.cfg.delay_ms,
            poll_ms: self.cfg.poll_ms,
            beep: self.cfg.beep,
        };
        let ui = discord::Ui { tx: self.tx.clone(), ctx: ctx.clone() };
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

    fn push(&mut self, s: &str) {
        self.logs.push_back(stamp(s));
        while self.logs.len() > 300 {
            self.logs.pop_front();
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Ev::Log(s) => self.push(&s),
                Ev::Status(st, s) => {
                    self.status = st;
                    self.status_text = s;
                }
                Ev::Clicked => self.clicks += 1,
            }
        }
        if self.task.is_some() && !self.running() && self.status != Status::Error {
            self.task = None;
            self.status = Status::Off;
            self.status_text = "idle".into();
        }
        let running = self.running();

        egui::Frame::new().fill(BG).inner_margin(Margin::same(12)).show(ui, |ui| {
            ui.set_min_size(ui.available_size());

            // ---- header
            ui.horizontal(|ui| {
                ui.label(RichText::new("MCTIERS SNIPER").strong().size(13.0).color(FG));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (dot, txt) = match self.status {
                        Status::Off => (Color32::from_gray(70), DIM),
                        Status::Connecting => (Color32::from_gray(150), DIM),
                        Status::Watching => (Color32::WHITE, FG),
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

            // ---- settings
            ui.add_enabled_ui(!running, |ui| {
                caption(ui, "DISCORD TOKEN");
                ui.horizontal(|ui| {
                    let bw = 40.0;
                    let w = ui.available_width() - bw - ui.spacing().item_spacing.x;
                    ui.add_sized(
                        [w, 24.0],
                        TextEdit::singleline(&mut self.cfg.token)
                            .password(!self.show_token)
                            .hint_text("paste token"),
                    );
                    let eye = if self.show_token { "hide" } else { "show" };
                    if ui.add_sized([bw, 24.0], egui::Button::new(RichText::new(eye).size(10.0))).clicked() {
                        self.show_token = !self.show_token;
                    }
                });
                ui.add_space(6.0);
                caption(ui, "QUEUE CHANNEL ID(S) / LINKS");
                ui.add_sized(
                    [ui.available_width(), 24.0],
                    TextEdit::singleline(&mut self.cfg.channels).hint_text("123456789012345678, ..."),
                );
                ui.add_space(6.0);
                ui.columns(3, |c| {
                    caption(&mut c[0], "BUTTON TEXT");
                    c[0].add_sized([c[0].available_width(), 24.0], TextEdit::singleline(&mut self.cfg.keywords));
                    caption(&mut c[1], "DELAY MS");
                    c[1].add_sized([c[1].available_width(), 24.0], egui::DragValue::new(&mut self.cfg.delay_ms).range(0..=5000).speed(5));
                    caption(&mut c[2], "POLL MS");
                    c[2].add_sized([c[2].available_width(), 24.0], egui::DragValue::new(&mut self.cfg.poll_ms).range(0..=60000).speed(50))
                        .on_hover_text("backup polling, 0 = off. use 1500+ if live events don't come through");
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.cfg.beep, RichText::new("beep").size(11.5));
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
                ("START", Color32::WHITE, Color32::BLACK)
            };
            let btn = egui::Button::new(RichText::new(text).strong().size(13.0).color(fg))
                .fill(fill)
                .stroke(Stroke::new(1.0, Color32::WHITE))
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
                    ui.set_min_size(ui.available_size());
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for l in &self.logs {
                                let c = if l.contains("CLICKED") { Color32::WHITE } else { Color32::from_gray(165) };
                                ui.label(RichText::new(l).monospace().size(10.5).color(c));
                            }
                        });
                });
        });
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
        v.selection.bg_fill = Color32::from_gray(70);
        v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        v.text_edit_bg_color = Some(FIELD);

        let r = CornerRadius::same(3);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = BG;
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, FG);
        for (st, bg, line, fg) in [
            (&mut w.inactive, FIELD, LINE, Color32::from_gray(200)),
            (&mut w.hovered, Color32::from_gray(24), Color32::from_gray(150), Color32::WHITE),
            (&mut w.active, Color32::from_gray(40), Color32::WHITE, Color32::WHITE),
            (&mut w.open, Color32::from_gray(24), Color32::from_gray(150), Color32::WHITE),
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
            let px = if on { 255 } else { 0 };
            rgba[i..i + 4].copy_from_slice(&[px, px, px, if on || bg { 255 } else { 0 }]);
        }
    }
    egui::IconData { rgba, width: n as u32, height: n as u32 }
}
