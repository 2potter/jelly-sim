//! Look & feel of each build. Default: MCTiers Sniper (black & white).
//! `--features kraken`: Kraken Sniper (dark blue + light blue, meow sound).

use eframe::egui::Color32;

pub struct Brand {
    pub name: &'static str,
    pub header: &'static str,
    pub cfg_dir: &'static str,
    pub topic_prefix: &'static str,
    pub sound_label: &'static str,
    pub bg: Color32,
    pub field: Color32,
    pub line: Color32,
    pub dim: Color32,
    pub fg: Color32,
    /// START button fill, status dot, focus outlines
    pub accent: Color32,
    /// text on the accent color
    pub on_accent: Color32,
    /// joined channel / IN QUEUE
    pub hit: Color32,
    /// CLICKED log lines
    pub bright: Color32,
    /// normal log lines
    pub log: Color32,
    pub hover_bg: Color32,
    pub active_bg: Color32,
    pub hover_line: Color32,
    pub selection: Color32,
    /// icon: foreground, background
    pub icon: ([u8; 3], [u8; 3]),
    /// CSS custom properties for the phone page
    pub css: &'static str,
}

#[cfg(not(feature = "kraken"))]
pub const B: Brand = Brand {
    name: "MCTiers Sniper",
    header: "MCTIERS SNIPER",
    cfg_dir: "MCTiersSniper",
    topic_prefix: "mcts-",
    sound_label: "beep",
    bg: Color32::from_rgb(0, 0, 0),
    field: Color32::from_rgb(14, 14, 14),
    line: Color32::from_rgb(42, 42, 42),
    dim: Color32::from_rgb(120, 120, 120),
    fg: Color32::from_rgb(235, 235, 235),
    accent: Color32::WHITE,
    on_accent: Color32::BLACK,
    hit: Color32::from_rgb(255, 59, 59),
    bright: Color32::WHITE,
    log: Color32::from_gray(165),
    hover_bg: Color32::from_gray(24),
    active_bg: Color32::from_gray(40),
    hover_line: Color32::from_gray(150),
    selection: Color32::from_gray(70),
    icon: ([255, 255, 255], [0, 0, 0]),
    css: "--bg:#000;--fg:#ebebeb;--dim:#787878;--line:#2a2a2a;--field:#0e0e0e;--hit:#ff3b3b;--acc:#fff;--on-acc:#000;--bright:#fff;--log:#a5a5a5;--sw:#777",
};

#[cfg(feature = "kraken")]
pub const B: Brand = Brand {
    name: "Kraken Sniper",
    header: "KRAKEN SNIPER",
    cfg_dir: "KrakenSniper",
    topic_prefix: "kraken-",
    sound_label: "meow",
    bg: Color32::from_rgb(6, 16, 38),
    field: Color32::from_rgb(11, 28, 60),
    line: Color32::from_rgb(29, 58, 102),
    dim: Color32::from_rgb(110, 140, 182),
    fg: Color32::from_rgb(224, 241, 255),
    accent: Color32::from_rgb(110, 205, 255),
    on_accent: Color32::from_rgb(6, 16, 38),
    hit: Color32::from_rgb(110, 205, 255),
    bright: Color32::from_rgb(190, 232, 255),
    log: Color32::from_rgb(150, 176, 210),
    hover_bg: Color32::from_rgb(17, 40, 80),
    active_bg: Color32::from_rgb(24, 54, 104),
    hover_line: Color32::from_rgb(110, 205, 255),
    selection: Color32::from_rgb(30, 80, 140),
    icon: ([110, 205, 255], [6, 16, 38]),
    css: "--bg:#061026;--fg:#e0f1ff;--dim:#6e8cb6;--line:#1d3a66;--field:#0b1c3c;--hit:#6ecdff;--acc:#6ecdff;--on-acc:#061026;--bright:#bee8ff;--log:#96b0d2;--sw:#4f78ad",
};

/// Play the join sound (non-blocking).
#[cfg(all(windows, not(feature = "kraken")))]
pub fn sound() {
    std::thread::spawn(|| unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::Beep(1400, 90);
        windows_sys::Win32::System::Diagnostics::Debug::Beep(1900, 120);
    });
}

#[cfg(all(windows, feature = "kraken"))]
pub fn sound() {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    static MEOW: &[u8] = include_bytes!("../assets/meow.wav");
    unsafe {
        PlaySoundW(MEOW.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

#[cfg(not(windows))]
pub fn sound() {}
