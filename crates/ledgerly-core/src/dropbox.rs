//! Dropbox, as Ledgerly's sync uses it: the files of one app folder (Apps/Ledgerly Finance), reached
//! with the user's own sign-in. The sign-in is OAuth with PKCE, so no client secret is needed
//! (or published): the browser opens Dropbox's page, Dropbox sends the code back to a one-off
//! listener on 127.0.0.1, and the refresh token it is traded for goes to the keyring.
//!
//! `Remote` is what the sync rules need from Dropbox; `Http` is the real thing and
//! `crate::sync::Memory` stands in for it in tests.

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The app registered on the Dropbox App Console, "Ledgerly Finance" (App folder access, public
/// client with PKCE). It is not a secret: PKCE needs none. A build can use another app with
/// LEDGERLY_DROPBOX_APP_KEY, or none (an empty one leaves Dropbox off).
pub const APP_KEY: &str = match option_env!("LEDGERLY_DROPBOX_APP_KEY") {
    Some(k) => k,
    None => "y2lexpq6zhx95k6",
};

/// Where Dropbox sends the browser back to after the sign-in; registered with the app.
pub const PORT: u16 = 53682;
pub const REDIRECT: &str = "http://127.0.0.1:53682/oauth";

/// A file in the app folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    /// Lower-case, from the app folder's root: "/ledgerly.db".
    pub path: String,
    /// Changes with every upload.
    pub rev: String,
    pub size: u64,
    /// When Dropbox stored this version, by Dropbox's clock.
    pub modified: DateTime<Utc>,
}

/// How an upload treats a file already there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteMode {
    /// Only if there is no file yet.
    Add,
    /// Only if the file is still at this revision.
    Update(String),
    Overwrite,
}

/// An upload refused because the file changed (or appeared) since it was last read.
#[derive(Debug)]
pub struct Conflict;

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the file in Dropbox changed in the meantime")
    }
}

impl std::error::Error for Conflict {}

pub fn is_conflict(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Conflict>().is_some()
}

/// What the sync needs from Dropbox.
pub trait Remote: Send + Sync {
    fn metadata(&self, path: &str) -> Result<Option<FileMeta>>;
    fn download(&self, path: &str) -> Result<Option<(Vec<u8>, FileMeta)>>;
    /// Fails with `Conflict` when `mode` does not allow it.
    fn upload(&self, path: &str, bytes: &[u8], mode: WriteMode) -> Result<FileMeta>;
    /// Every file under `folder` ("" for the root), at any depth.
    fn list(&self, folder: &str) -> Result<Vec<FileMeta>>;
    /// A cursor for `wait`: "now", for the root folder.
    fn cursor(&self) -> Result<String>;
    /// Waits up to `seconds` (30 to 480) for a change after `cursor`; true if there was one.
    fn wait(&self, cursor: &str, seconds: u64) -> Result<bool>;
    /// The signed-in account's name and e-mail, to show in Settings.
    fn account(&self) -> Result<String>;
}

// ---- Sign-in ----

/// A PKCE sign-in in progress: the URL to open, and what checks Dropbox's answer.
pub struct Pkce {
    pub verifier: String,
    pub state: String,
    pub url: String,
}

fn random_text(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| anyhow!("no randomness: {e}"))?;
    Ok(base64url(&buf))
}

/// Base64 for URLs, without padding (RFC 4648 §5).
pub fn base64url(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len() * 4 / 3 + 3);
    for chunk in data.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        let chars = chunk.len() + 1;
        for i in 0..chars {
            out.push(ABC[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    Ok(b) => out.push(b),
                    Err(_) => out.extend_from_slice(&bytes[i..i + 3]),
                }
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Pkce {
    pub fn new(app_key: &str) -> Result<Self> {
        use sha2::{Digest, Sha256};
        let verifier = random_text(48)?;
        let state = random_text(16)?;
        let challenge = base64url(&Sha256::digest(verifier.as_bytes()));
        let url = format!(
            "https://www.dropbox.com/oauth2/authorize?client_id={}&response_type=code&code_challenge={challenge}&code_challenge_method=S256&token_access_type=offline&redirect_uri={}&state={state}",
            encode(app_key),
            encode(REDIRECT)
        );
        Ok(Self { verifier, state, url })
    }
}

/// Listens where Dropbox sends the browser back: bound before the browser opens, so the
/// answer cannot arrive first.
pub fn listen() -> Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", PORT)).with_context(|| format!("port {PORT} on this computer is taken by another program"))
}

/// Waits for Dropbox's answer on `listener` and returns the code, after checking `state`.
/// The browser tab is told it can be closed.
pub fn wait_for_code(listener: &TcpListener, state: &str, timeout: Duration) -> Result<String> {
    listener.set_nonblocking(true)?;
    let until = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line)?;
                // "GET /oauth?code=…&state=… HTTP/1.1"
                let target = line.split_whitespace().nth(1).unwrap_or("");
                let Some(query) = target.strip_prefix("/oauth?") else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                };
                let param = |name: &str| query.split('&').find_map(|kv| kv.strip_prefix(&format!("{name}=")[..]).map(decode));
                let (body, result) = match (param("code"), param("state"), param("error_description").or_else(|| param("error"))) {
                    (Some(code), Some(s), _) if s == state => ("Ledgerly is connected to Dropbox. You can close this tab.", Ok(code)),
                    (_, _, Some(error)) => ("Dropbox did not connect Ledgerly. You can close this tab.", Err(anyhow!("Dropbox said: {error}"))),
                    _ => ("This answer was not for Ledgerly. You can close this tab.", Err(anyhow!("an answer that did not match the sign-in"))),
                };
                let page = format!("<!doctype html><meta charset=utf-8><title>Ledgerly</title><p style=\"font:16px sans-serif;margin:40px\">{body}</p>");
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
                return result;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() > until {
                    bail!("no answer from Dropbox: the sign-in was not finished");
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(600))).build().into()
}

/// Trades the sign-in's code for a refresh token.
pub fn finish_sign_in(app_key: &str, code: &str, verifier: &str) -> Result<String> {
    let mut resp = agent()
        .post("https://api.dropboxapi.com/oauth2/token")
        .send_form([("grant_type", "authorization_code"), ("code", code), ("client_id", app_key), ("code_verifier", verifier), ("redirect_uri", REDIRECT)])
        .context("Dropbox sign-in")?;
    let status = resp.status().as_u16();
    let v: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
    if status != 200 {
        bail!("Dropbox refused the sign-in ({status}): {}", v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("no reason given"));
    }
    v["refresh_token"].as_str().map(str::to_string).context("Dropbox gave no refresh token")
}

// ---- The real API ----

/// Dropbox's HTTP API, signed in with a refresh token.
pub struct Http {
    app_key: String,
    refresh: String,
    access: Mutex<Option<(String, Instant)>>,
    agent: ureq::Agent,
}

/// Dropbox-API-Arg must be ASCII: anything else is written as \uXXXX.
fn api_arg(v: &Value) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

pub fn meta(v: &Value) -> Option<FileMeta> {
    Some(FileMeta {
        path: v["path_lower"].as_str()?.to_string(),
        rev: v["rev"].as_str()?.to_string(),
        size: v["size"].as_u64().unwrap_or(0),
        modified: v["server_modified"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or_default(),
    })
}

/// The error_summary of a 409, such as "path/not_found/..".
fn summary(v: &Value) -> String {
    v["error_summary"].as_str().unwrap_or("").to_string()
}

const LIMIT: u64 = 1 << 30;

impl Http {
    pub fn new(app_key: &str, refresh_token: &str) -> Self {
        Self { app_key: app_key.to_string(), refresh: refresh_token.trim().to_string(), access: Mutex::new(None), agent: agent() }
    }

    fn token(&self, renew: bool) -> Result<String> {
        let mut access = self.access.lock().map_err(|_| anyhow!("Dropbox token lock poisoned"))?;
        if !renew && let Some((t, until)) = access.as_ref() && Instant::now() < *until {
            return Ok(t.clone());
        }
        let mut resp = self
            .agent
            .post("https://api.dropboxapi.com/oauth2/token")
            .send_form([("grant_type", "refresh_token"), ("refresh_token", self.refresh.as_str()), ("client_id", self.app_key.as_str())])
            .context("reaching Dropbox")?;
        let status = resp.status().as_u16();
        let v: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        if status != 200 {
            bail!("Dropbox refused the saved sign-in ({status}): connect Dropbox again in Settings");
        }
        let token = v["access_token"].as_str().context("Dropbox gave no access token")?.to_string();
        let life = v["expires_in"].as_u64().unwrap_or(14_400).saturating_sub(300);
        *access = Some((token.clone(), Instant::now() + Duration::from_secs(life)));
        Ok(token)
    }

    /// An RPC call: JSON in, JSON out. Ok(Err(summary)) for a 409 (Dropbox's "it did not work"
    /// for reasons such as a missing file).
    fn rpc(&self, endpoint: &str, arg: &Value) -> Result<std::result::Result<Value, String>> {
        for attempt in 0..2 {
            let token = self.token(attempt > 0)?;
            let mut resp = self
                .agent
                .post(&format!("https://api.dropboxapi.com/2/{endpoint}"))
                .header("Authorization", &format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .send(arg.to_string().as_bytes())
                .with_context(|| format!("Dropbox {endpoint}"))?;
            let status = resp.status().as_u16();
            let text = resp.body_mut().with_config().limit(LIMIT).read_to_string().unwrap_or_default();
            match status {
                200 => return Ok(Ok(serde_json::from_str(&text)?)),
                401 if attempt == 0 => continue,
                409 => return Ok(Err(summary(&serde_json::from_str(&text).unwrap_or(Value::Null)))),
                _ => bail!("Dropbox {endpoint} failed ({status}): {}", text.chars().take(300).collect::<String>()),
            }
        }
        bail!("Dropbox refused the sign-in: connect Dropbox again in Settings")
    }
}

impl Remote for Http {
    fn metadata(&self, path: &str) -> Result<Option<FileMeta>> {
        match self.rpc("files/get_metadata", &json!({ "path": path }))? {
            Ok(v) => Ok(meta(&v)),
            Err(s) if s.contains("not_found") => Ok(None),
            Err(s) => bail!("Dropbox: {s}"),
        }
    }

    fn download(&self, path: &str) -> Result<Option<(Vec<u8>, FileMeta)>> {
        for attempt in 0..2 {
            let token = self.token(attempt > 0)?;
            let mut resp = self
                .agent
                .post("https://content.dropboxapi.com/2/files/download")
                .header("Authorization", &format!("Bearer {token}"))
                .header("Dropbox-API-Arg", &api_arg(&json!({ "path": path })))
                .send_empty()
                .with_context(|| format!("downloading {path} from Dropbox"))?;
            let status = resp.status().as_u16();
            let result = resp.headers().get("Dropbox-API-Result").and_then(|h| h.to_str().ok()).map(str::to_string);
            let body = resp.body_mut().with_config().limit(LIMIT).read_to_vec()?;
            match status {
                200 => {
                    let m = result.and_then(|r| serde_json::from_str::<Value>(&r).ok()).and_then(|v| meta(&v)).context("Dropbox sent no file details")?;
                    return Ok(Some((body, m)));
                }
                401 if attempt == 0 => continue,
                409 => {
                    let s = summary(&serde_json::from_slice(&body).unwrap_or(Value::Null));
                    if s.contains("not_found") {
                        return Ok(None);
                    }
                    bail!("Dropbox: {s}");
                }
                _ => bail!("downloading {path} failed ({status})"),
            }
        }
        bail!("Dropbox refused the sign-in: connect Dropbox again in Settings")
    }

    fn upload(&self, path: &str, bytes: &[u8], mode: WriteMode) -> Result<FileMeta> {
        let mode = match mode {
            WriteMode::Add => json!("add"),
            WriteMode::Overwrite => json!("overwrite"),
            WriteMode::Update(rev) => json!({ ".tag": "update", "update": rev }),
        };
        let arg = api_arg(&json!({ "path": path, "mode": mode, "autorename": false, "mute": true, "strict_conflict": true }));
        for attempt in 0..2 {
            let token = self.token(attempt > 0)?;
            let mut resp = self
                .agent
                .post("https://content.dropboxapi.com/2/files/upload")
                .header("Authorization", &format!("Bearer {token}"))
                .header("Dropbox-API-Arg", &arg)
                .header("Content-Type", "application/octet-stream")
                .send(bytes)
                .with_context(|| format!("uploading {path} to Dropbox"))?;
            let status = resp.status().as_u16();
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            match status {
                200 => return meta(&v).context("Dropbox sent no file details"),
                401 if attempt == 0 => continue,
                409 if summary(&v).contains("conflict") => return Err(anyhow!(Conflict)),
                _ => bail!("uploading {path} failed ({status}): {}", text.chars().take(300).collect::<String>()),
            }
        }
        bail!("Dropbox refused the sign-in: connect Dropbox again in Settings")
    }

    fn list(&self, folder: &str) -> Result<Vec<FileMeta>> {
        let mut out = Vec::new();
        let mut page = match self.rpc("files/list_folder", &json!({ "path": folder, "recursive": true }))? {
            Ok(v) => v,
            Err(s) if s.contains("not_found") => return Ok(out),
            Err(s) => bail!("Dropbox: {s}"),
        };
        loop {
            out.extend(page["entries"].as_array().into_iter().flatten().filter(|e| e[".tag"] == "file").filter_map(meta));
            if page["has_more"] != true {
                return Ok(out);
            }
            let cursor = page["cursor"].as_str().context("no cursor")?.to_string();
            page = self.rpc("files/list_folder/continue", &json!({ "cursor": cursor }))?.map_err(|s| anyhow!("Dropbox: {s}"))?;
        }
    }

    fn cursor(&self) -> Result<String> {
        let v = self.rpc("files/list_folder/get_latest_cursor", &json!({ "path": "", "recursive": false }))?.map_err(|s| anyhow!("Dropbox: {s}"))?;
        v["cursor"].as_str().map(str::to_string).context("Dropbox gave no cursor")
    }

    fn wait(&self, cursor: &str, seconds: u64) -> Result<bool> {
        // No sign-in on this one, by Dropbox's design.
        let mut resp = self
            .agent
            .post("https://notify.dropboxapi.com/2/files/list_folder/longpoll")
            .header("Content-Type", "application/json")
            .send(json!({ "cursor": cursor, "timeout": seconds.clamp(30, 480) }).to_string().as_bytes())
            .context("waiting for Dropbox")?;
        let status = resp.status().as_u16();
        let v: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        if status != 200 {
            bail!("waiting for Dropbox failed ({status})");
        }
        if let Some(backoff) = v["backoff"].as_u64() {
            std::thread::sleep(Duration::from_secs(backoff.min(300)));
        }
        Ok(v["changes"] == true)
    }

    fn account(&self) -> Result<String> {
        let v = self.rpc("users/get_current_account", &Value::Null)?.map_err(|s| anyhow!("Dropbox: {s}"))?;
        let name = v["name"]["display_name"].as_str().unwrap_or("");
        let email = v["email"].as_str().unwrap_or("");
        Ok(if email.is_empty() { name.to_string() } else { format!("{name} ({email})") })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_matches_rfc_4648() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(b"foob"), "Zm9vYg");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn the_pkce_challenge_is_the_verifiers_sha256() {
        // RFC 7636 appendix B.
        use sha2::{Digest, Sha256};
        assert_eq!(base64url(&Sha256::digest(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let p = Pkce::new("abc").unwrap();
        assert!(p.url.contains("client_id=abc") && p.url.contains("code_challenge_method=S256") && p.url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A53682%2Foauth"));
    }

    #[test]
    fn the_answer_is_read_from_the_browser() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let browser = std::thread::spawn(move || {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(b"GET /oauth?code=a%2Bb_c&state=xyz HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut page = String::new();
            std::io::Read::read_to_string(&mut s, &mut page).unwrap();
            page
        });
        assert_eq!(wait_for_code(&listener, "xyz", Duration::from_secs(5)).unwrap(), "a+b_c");
        assert!(browser.join().unwrap().contains("connected to Dropbox"));
    }

    #[test]
    fn api_arg_is_ascii() {
        assert_eq!(api_arg(&json!({ "path": "/Café" })), r#"{"path":"/Caf\u00e9"}"#);
    }
}
