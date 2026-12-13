use crate::config::{discord_db_path, Msg, Notifier, DISCORD_DB_URL, UA};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT_ENCODING};
use serde_json::Value;
use std::{fs, thread, time::Duration};

const EMBEDDED_DB: &str = include_str!("../assets/discord_db.json");

#[derive(Clone)]
pub struct Game {
    pub name: String,
    pub exes: Vec<String>,
    pub lname: String,
    pub adult: bool,
}

#[cfg(windows)]
const TARGET_OS: &str = "win32";
#[cfg(target_os = "macos")]
const TARGET_OS: &str = "darwin";
#[cfg(all(unix, not(target_os = "macos")))]
const TARGET_OS: &str = "linux";

#[cfg(windows)]
pub fn normalize_rel(s: &str) -> String {
    s.to_string()
}

#[cfg(not(windows))]
pub fn normalize_rel(s: &str) -> String {
    s.replace('\\', "/")
}

fn collect_exes(list: &[Value], os: &str) -> Vec<(bool, String)> {
    list.iter()
        .filter(|e| e["os"] == os)
        .filter_map(|e| {
            let n = e["name"]
                .as_str()?
                .trim_start_matches('>')
                .trim_start_matches(['/', '\\']);
            let n = normalize_rel(n);
            if n.is_empty() || n.contains("..") || n.contains(':') {
                return None;
            }
            Some((e["is_launcher"] == true, n))
        })
        .collect()
}

fn exes_for_app(app: &Value) -> Vec<String> {
    let list = match app["executables"].as_array() {
        Some(l) => l,
        None => return vec![],
    };
    let mut c = collect_exes(list, TARGET_OS);
    if c.is_empty() {
        c = collect_exes(list, "win32");
    }
    c.sort();
    c.dedup_by(|a, b| a.1 == b.1);
    let non: Vec<String> = c.iter().filter(|x| !x.0).map(|x| x.1.clone()).collect();
    (if non.is_empty() {
        c.into_iter().map(|x| x.1).collect()
    } else {
        non
    })
    .into_iter()
    .take(3)
    .collect()
}

const ADULT_THEMES: &[&str] = &["erotic", "adult", "mature", "nsfw", "18+"];
fn is_adult(app: &Value) -> bool {
    app["themes"]
        .as_array()
        .map(|t| {
            t.iter().filter_map(|x| x.as_str()).any(|x| {
                let x = x.to_lowercase();
                ADULT_THEMES.iter().any(|a| x.contains(a))
            })
        })
        .unwrap_or(false)
}

fn build_games(apps: &[Value]) -> Vec<Game> {
    let mut out: Vec<Game> = apps
        .iter()
        .filter_map(|a| {
            let name = a["name"].as_str()?.to_string();
            let exes = exes_for_app(a);
            if exes.is_empty() {
                return None;
            }
            Some(Game {
                lname: name.to_lowercase(),
                adult: is_adult(a),
                name,
                exes,
            })
        })
        .collect();
    out.sort_by(|a, b| a.lname.cmp(&b.lname));
    out
}

fn safe_json_parse(resp: reqwest::blocking::Response) -> Result<(Value, String), String> {
    let status = resp.status();
    let text = resp.text().map_err(|e| format!("read body: {e}"))?;
    let trimmed = text.trim_start();

    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        let preview: String = trimmed.chars().take(160).collect();
        return Err(format!(
            "HTTP {status}, unexpected body (likely HTML/Cloudflare): {preview}"
        ));
    }
    let val = serde_json::from_str(&text).map_err(|e| format!("json parse: {e}"))?;
    Ok((val, text))
}

fn ensure_cache_file() {
    let p = discord_db_path();
    if !p.exists() {
        let _ = fs::write(p, EMBEDDED_DB);
    }
}

fn save_cache(text: &str) -> Result<(), String> {
    let path = discord_db_path();
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text).map_err(|e| format!("write tmp: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("rename: {e}"))
}

fn load_cache() -> Result<Vec<Game>, String> {
    let text = fs::read_to_string(discord_db_path()).map_err(|e| format!("read: {e}"))?;
    let val: Value = serde_json::from_str(&text).map_err(|e| format!("json: {e}"))?;
    let apps = val.as_array().ok_or("invalid JSON (not an array)")?;
    Ok(build_games(apps))
}

fn fetch_online() -> Result<(Vec<Game>, String), String> {
    let mut h = HeaderMap::new();
    h.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    let client = reqwest::blocking::Client::builder()
        .user_agent(UA)
        .default_headers(h)
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| format!("client error: {e}"))?;
    let r = client
        .get(DISCORD_DB_URL)
        .send()
        .map_err(|e| format!("no network: {e}"))?;
    if !r.status().is_success() {
        return Err(format!("HTTP error: {}", r.status()));
    }
    let (val, text) = safe_json_parse(r)?;
    let apps = val.as_array().ok_or("invalid JSON (not an array)")?;
    Ok((build_games(apps), text))
}

fn fetch(n: Notifier) {
    ensure_cache_file();
    match fetch_online() {
        Ok((games, text)) => {
            if let Err(e) = save_cache(&text) {
                n.send(Msg::Log(format!("Discord DB: cache not saved: {e}")));
            }
            n.send(Msg::DiscordGames(games));
        }
        Err(e) => {
            n.send(Msg::Log(format!(
                "Discord DB online failed ({e}), trying offline"
            )));
            match load_cache() {
                Ok(games) => {
                    n.send(Msg::Log("Discord DB: using offline discord_db.json".into()));
                    n.send(Msg::DiscordGames(games));
                }
                Err(e2) => n.send(Msg::Log(format!("Discord DB offline failed: {e2}"))),
            }
        }
    }
}

pub fn spawn_refresh(n: &Notifier) {
    let n = n.clone();
    thread::spawn(move || fetch(n));
}
