//! Phone push notifications through ntfy (https://ntfy.sh, free iOS/Android app).
//! Only the channel name and a short message are sent; never the token.

use std::sync::OnceLock;
use std::time::Duration;

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    // Separate client: must never carry the Discord Authorization header.
    C.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default()
    })
}

/// priority: 1 (min) .. 5 (urgent)
pub async fn send(topic: &str, title: &str, msg: &str, priority: u8, tags: &str) -> Result<(), String> {
    if topic.is_empty() {
        return Ok(());
    }
    let r = client()
        .post(format!("https://ntfy.sh/{topic}"))
        .header("Title", title)
        .header("Priority", priority.to_string())
        .header("Tags", tags)
        .body(msg.to_string())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if r.status().is_success() {
        Ok(())
    } else {
        Err(format!("ntfy answered {}", r.status()))
    }
}

/// Random lowercase id, e.g. for the ntfy topic or the phone page key.
pub fn random_id(len: usize) -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    const A: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut out = String::new();
    let mut n = 0u64;
    while out.len() < len {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(n);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        let mut v = h.finish();
        for _ in 0..6 {
            if out.len() < len {
                out.push(A[(v % A.len() as u64) as usize] as char);
                v /= A.len() as u64;
            }
        }
        n += 1;
    }
    out
}
