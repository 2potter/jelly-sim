use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Config {
    pub token: String,
    /// Channel IDs to watch, separated by spaces / commas / new lines.
    pub channels: String,
    /// Button label keywords, comma separated (case-insensitive).
    pub keywords: String,
    pub delay_ms: u64,
    /// Backup REST polling interval. 0 = off (gateway only).
    pub poll_ms: u64,
    pub beep: bool,
    pub on_top: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            token: String::new(),
            channels: String::new(),
            keywords: "join".into(),
            delay_ms: 0,
            poll_ms: 0,
            beep: true,
            on_top: false,
        }
    }
}

fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("MCTiersSniper").join("config.json"))
}

impl Config {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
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

    pub fn channel_ids(&self) -> Vec<u64> {
        // Accepts raw IDs or pasted links (discord.com/channels/<guild>/<channel>):
        // for a link, the last number is the channel.
        let mut v: Vec<u64> = self
            .channels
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
        v.sort_unstable();
        v.dedup();
        v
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
