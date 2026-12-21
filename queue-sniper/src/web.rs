//! Tiny phone panel served over the local network (same Wi-Fi).
//! Every request must carry the secret key from the QR code / link (`?k=`).
//! The Discord token is never part of anything served here.

use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PAGE: &str = include_str!("phone.html");

/// The phone page with this build's name and colors.
fn page() -> &'static str {
    static P: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let b = &crate::brand::B;
    let bg = b.bg;
    P.get_or_init(|| {
        PAGE.replace("/*THEME*/", b.css)
            .replace("MCTIERS SNIPER", b.header)
            .replace("MCTiers Sniper", b.name)
            .replace("content=\"Sniper\"", &format!("content=\"{}\"", b.name))
            .replace("#000000", &format!("#{:02x}{:02x}{:02x}", bg.r(), bg.g(), bg.b()))
    })
}

#[derive(Serialize, Clone, Default)]
pub struct Snap {
    pub status: String,
    pub status_text: String,
    pub running: bool,
    pub clicks: u32,
    pub spam: bool,
    pub xmas: bool,
    pub chans: Vec<SnapChan>,
    pub logs: Vec<String>,
}

#[derive(Serialize, Clone)]
pub struct SnapChan {
    pub id: String,
    pub name: String,
    pub server: String,
    pub on: bool,
    pub joined: bool,
    pub waiting: bool,
    pub tries: u32,
    pub no_access: bool,
}

pub enum Cmd {
    Start,
    Stop,
    Toggle(u64),
}

pub struct Web {
    pub snap: Arc<Mutex<Snap>>,
    pub cmd: std::sync::mpsc::Sender<Cmd>,
    pub ctx: eframe::egui::Context,
    pub key: String,
}

pub async fn serve(port: u16, web: Arc<Web>) -> Result<(), String> {
    let l = TcpListener::bind(("0.0.0.0", port))
        .await
        .map_err(|e| format!("port {port}: {e}"))?;
    loop {
        let Ok((sock, _)) = l.accept().await else { continue };
        let web = web.clone();
        tokio::spawn(async move {
            let _ = handle(sock, &web).await;
        });
    }
}

async fn handle(mut sock: TcpStream, web: &Web) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    // Read the request head (we never need a body).
    loop {
        let n = tokio::time::timeout(std::time::Duration::from_secs(5), sock.read(&mut chunk))
            .await
            .map_err(|_| std::io::Error::other("timeout"))??;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 8192 {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let mut first = head.lines().next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("");
    let target = first.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let q = |name: &str| -> String {
        query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.to_string())
            .unwrap_or_default()
    };
    let authed = !web.key.is_empty() && q("k") == web.key;

    let (code, ctype, body): (&str, &str, String) = match (method, path, authed) {
        (_, _, false) => ("403 Forbidden", "text/plain", "wrong or old link: scan the QR code in the sniper again".into()),
        ("GET", "/", true) => ("200 OK", "text/html; charset=utf-8", page().to_string()),
        ("GET", "/api/state", true) => {
            let s = web.snap.lock().unwrap().clone();
            ("200 OK", "application/json", serde_json::to_string(&s).unwrap_or_default())
        }
        ("POST", "/api/cmd", true) => {
            let cmd = match q("do").as_str() {
                "start" => Some(Cmd::Start),
                "stop" => Some(Cmd::Stop),
                "toggle" => q("id").parse().ok().map(Cmd::Toggle),
                _ => None,
            };
            match cmd {
                Some(c) => {
                    let _ = web.cmd.send(c);
                    web.ctx.request_repaint();
                    ("200 OK", "text/plain", "ok".into())
                }
                None => ("400 Bad Request", "text/plain", "bad command".into()),
            }
        }
        _ => ("404 Not Found", "text/plain", "not found".into()),
    };
    let resp = format!(
        "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(resp.as_bytes()).await?;
    sock.shutdown().await
}

/// This PC's address on the local network (no packets are actually sent).
pub fn lan_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("8.8.8.8:80").ok()?;
    Some(s.local_addr().ok()?.ip())
}
