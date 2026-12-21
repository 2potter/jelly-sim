use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone)]
pub struct Chan {
    pub id: u64,
    /// Resolved channel name, cached so the list looks right before START.
    #[serde(default)]
    pub name: String,
    /// Discord server the channel is in, cached like `name`.
    #[serde(default)]
    pub server: String,
    #[serde(default = "yes")]
    pub on: bool,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Config {
    pub token: String,
    /// Queue channels to watch.
    pub chans: Vec<Chan>,
    /// Old (v1.0) comma-separated channel field; migrated into `chans` on load.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub channels: String,
    /// Button label keywords, comma separated (case-insensitive).
    pub keywords: String,
    pub delay_ms: u64,
    /// Backup REST polling interval. 0 = off (gateway only).
    pub poll_ms: u64,
    /// Keep clicking every N seconds until we're in the queue. 0 = click once.
    pub retry_s: f64,
    /// keep clicking even while the queue shows full (beats the 10 s message refresh)
    pub spam_full: bool,
    pub beep: bool,
    pub on_top: bool,
    /// serve the phone panel on the local network
    pub phone_web: bool,
    pub web_port: u16,
    /// secret in the phone link / QR code
    pub web_key: String,
    /// push notification to the phone (ntfy) when joined
    pub push: bool,
    pub ntfy_topic: String,
    /// Christmas lights + snow
    pub xmas: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            token: String::new(),
            chans: Vec::new(),
            channels: String::new(),
            keywords: "join".into(),
            delay_ms: 0,
            poll_ms: 0,
            retry_s: 1.0,
            spam_full: true,
            beep: true,
            on_top: false,
            phone_web: false,
            web_port: 7777,
            web_key: String::new(),
            push: false,
            ntfy_topic: String::new(),
            xmas: true,
        }
    }
}

fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join(crate::brand::B.cfg_dir).join("config.json"))
}

impl Config {
    pub fn load() -> Self {
        let mut c: Self = path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if !c.channels.is_empty() {
            let old = std::mem::take(&mut c.channels);
            c.add_channels(&old);
        }
        if c.web_key.len() < 12 {
            c.web_key = crate::notify::random_id(16);
        }
        if c.ntfy_topic.is_empty() {
            c.ntfy_topic = format!("{}{}", crate::brand::B.topic_prefix, crate::notify::random_id(14));
        }
        if c.web_port == 0 {
            c.web_port = 7777;
        }
        c
    }

    pub fn save(&self) {
        if let Some(p) = path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(s) = serde_json::to_vec_pretty(self) {
                let _ = std::fs::write(p, s);
            }
        }
    }

    /// Add every channel ID / link found in `text`. Returns how many were new.
    pub fn add_channels(&mut self, text: &str) -> usize {
        let mut n = 0;
        for id in parse_ids(text) {
            if !self.chans.iter().any(|c| c.id == id) {
                self.chans.push(Chan { id, name: String::new(), server: String::new(), on: true });
                n += 1;
            }
        }
        n
    }

    pub fn enabled_ids(&self) -> Vec<u64> {
        self.chans.iter().filter(|c| c.on).map(|c| c.id).collect()
    }

    pub fn keyword_list(&self) -> Vec<String> {
        self.keywords
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }

    pub fn clean_token(&self) -> String {
        self.token.trim().trim_matches('"').trim().to_string()
    }
}

/// Accepts raw IDs or pasted links (discord.com/channels/<guild>/<channel>),
/// separated by spaces, commas or new lines. For a link, the last number is the channel.
pub fn parse_ids(text: &str) -> Vec<u64> {
    let mut v: Vec<u64> = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter_map(|piece| {
            piece
                .split(|c: char| !c.is_ascii_digit())
                .filter(|s| !s.is_empty())
                .last()?
                .parse()
                .ok()
        })
        .filter(|&id: &u64| id > 1_000_000)
        .collect();
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ids_and_links() {
        let v = parse_ids(
            "https://discord.com/channels/111111111111111111/222222222222222222, 333333333333333333\n444444444444444444",
        );
        assert_eq!(v, vec![222222222222222222, 333333333333333333, 444444444444444444]);
    }

    #[test]
    fn migrates_and_dedupes() {
        let mut c = Config::default();
        assert_eq!(c.add_channels("222222222222222222 333333333333333333"), 2);
        assert_eq!(c.add_channels("discord.com/channels/1/222222222222222222"), 0);
        assert_eq!(c.chans.len(), 2);
    }
}
