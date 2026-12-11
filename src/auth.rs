//! Google sign-in the way desktop apps do it: the browser opens Google's own
//! login and consent page, and Google sends the answer back to a one-time
//! server on 127.0.0.1 (OAuth 2.0 for installed apps, with PKCE). The app never
//! sees the password.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Full Drive access: needed to show and sync every file, not only the ones
/// rust_cloud created.
pub const SCOPE: &str = "https://www.googleapis.com/auth/drive";

/// The app's registration in Google Cloud ("Desktop app" OAuth client). Google
/// documents that the secret of an installed app is not treated as a secret, so
/// it may ship with the source, as rclone does. Empty until the project has one.
const EMBEDDED_CLIENT_ID: &str = "";
const EMBEDDED_CLIENT_SECRET: &str = "";

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Deserialize)]
struct ClientFile {
    client_id: Option<String>,
    client_secret: Option<String>,
    /// The JSON Google Cloud Console downloads has everything under "installed".
    installed: Option<Box<ClientFile>>,
}

impl ClientConfig {
    /// Order: environment, `~/.config/rust_cloud/client.json` (own client, or the
    /// file downloaded from Google Cloud), then the client built into the app.
    pub fn load() -> Result<Self> {
        if let (Ok(id), Ok(secret)) = (
            std::env::var("RUST_CLOUD_CLIENT_ID"),
            std::env::var("RUST_CLOUD_CLIENT_SECRET"),
        ) {
            return Ok(Self {
                client_id: id,
                client_secret: secret,
            });
        }
        let path = crate::paths::config_dir().join("client.json");
        if let Ok(text) = std::fs::read_to_string(&path) {
            return Self::parse(&text).with_context(|| format!("reading {}", path.display()));
        }
        if !EMBEDDED_CLIENT_ID.is_empty() {
            return Ok(Self {
                client_id: EMBEDDED_CLIENT_ID.into(),
                client_secret: EMBEDDED_CLIENT_SECRET.into(),
            });
        }
        bail!(
            "no Google OAuth client configured.\n\
             Create a \"Desktop app\" OAuth client in Google Cloud Console and save its JSON as\n  {}\n\
             (or set RUST_CLOUD_CLIENT_ID and RUST_CLOUD_CLIENT_SECRET).",
            path.display()
        )
    }

    pub fn parse(text: &str) -> Result<Self> {
        let f: ClientFile = serde_json::from_str(text)?;
        let f = match f.installed {
            Some(inner) => *inner,
            None => f,
        };
        match (f.client_id, f.client_secret) {
            (Some(id), Some(secret)) if !id.is_empty() => Ok(Self {
                client_id: id,
                client_secret: secret,
            }),
            _ => bail!("client_id or client_secret missing"),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub expires_in: Option<u64>,
    pub refresh_token: Option<String>,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_b64(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// PKCE (RFC 7636): the verifier stays here, Google only sees its hash.
pub fn pkce_pair() -> Result<(String, String)> {
    let verifier = random_b64(32)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

pub fn auth_url(cfg: &ClientConfig, redirect: &str, challenge: &str, state: &str) -> String {
    url::Url::parse_with_params(
        AUTH_URL,
        &[
            ("client_id", cfg.client_id.as_str()),
            ("redirect_uri", redirect),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
            ("state", state),
            // A refresh token, so the login lasts.
            ("access_type", "offline"),
            ("prompt", "consent"),
        ],
    )
    .expect("static URL")
    .to_string()
}

/// What Google sent back to the loopback server, from the request line
/// (`GET /?code=…&state=… HTTP/1.1`). `None` for other requests (favicon).
pub fn parse_redirect(request_line: &str) -> Option<Result<(String, String)>> {
    let target = request_line.split_whitespace().nth(1)?;
    let url = url::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    if url.path() != "/" {
        return None;
    }
    let get = |k: &str| {
        url.query_pairs()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.into_owned())
    };
    if let Some(err) = get("error") {
        return Some(Err(anyhow!("Google refused the login: {err}")));
    }
    Some(match (get("code"), get("state")) {
        (Some(code), Some(state)) => Ok((code, state)),
        _ => Err(anyhow!("Google's answer had no code")),
    })
}

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build(),
    )
}

fn post_token(form: &[(&str, &str)]) -> Result<TokenResponse> {
    let mut resp = agent().post(TOKEN_URL).send_form(form.iter().copied())?;
    let status = resp.status();
    let body = resp.body_mut().read_to_string()?;
    if !status.is_success() {
        bail!("token request failed ({status}): {body}");
    }
    Ok(serde_json::from_str(&body)?)
}

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>rust_cloud</title>\
<body style=\"font-family:sans-serif;margin:4em\"><h2>rust_cloud is connected</h2>\
<p>You can close this tab. / Pode fechar esta aba.</p>";

/// Opens the browser at Google's login and waits for the answer.
/// Returns the tokens; the refresh token is what must be kept.
pub fn login(cfg: &ClientConfig) -> Result<TokenResponse> {
    let listener = TcpListener::bind("127.0.0.1:0").context("opening the local login port")?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let (verifier, challenge) = pkce_pair()?;
    let state = random_b64(16)?;
    let url = auth_url(cfg, &redirect, &challenge, &state);

    eprintln!("Opening the browser to sign in to Google. If it does not open, visit:\n\n{url}\n");
    let _ = std::process::Command::new("xdg-open")
        .arg(&url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();

    let (code, got_state) = loop {
        let (mut stream, _) = listener.accept()?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        match parse_redirect(&line) {
            None => {
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            }
            Some(result) => {
                let page = match &result {
                    Ok(_) => DONE_PAGE.to_string(),
                    Err(e) => format!("<!doctype html><meta charset=utf-8><p>{e}</p>"),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                    page.len()
                );
                break result?;
            }
        }
    };
    if got_state != state {
        bail!("login answer did not match this request (state mismatch)");
    }
    let tokens = post_token(&[
        ("code", &code),
        ("client_id", &cfg.client_id),
        ("client_secret", &cfg.client_secret),
        ("redirect_uri", &redirect),
        ("grant_type", "authorization_code"),
        ("code_verifier", &verifier),
    ])?;
    if tokens.refresh_token.is_none() {
        bail!("Google did not return a refresh token");
    }
    Ok(tokens)
}

pub fn refresh(cfg: &ClientConfig, refresh_token: &str) -> Result<TokenResponse> {
    post_token(&[
        ("refresh_token", refresh_token),
        ("client_id", &cfg.client_id),
        ("client_secret", &cfg.client_secret),
        ("grant_type", "refresh_token"),
    ])
}

/// Tells Google to forget the grant (logout).
pub fn revoke(token: &str) -> Result<()> {
    agent()
        .post("https://oauth2.googleapis.com/revoke")
        .send_form([("token", token)])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_sha256_of_verifier() {
        let (v, c) = pkce_pair().unwrap();
        assert_eq!(v.len(), 43);
        assert_eq!(c, URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes())));
    }

    #[test]
    fn rfc7636_example() {
        let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes())),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn redirect_parsing() {
        let ok = parse_redirect("GET /?state=abc&code=4%2F0xyz&scope=x HTTP/1.1").unwrap();
        assert_eq!(ok.unwrap(), ("4/0xyz".into(), "abc".into()));
        assert!(parse_redirect("GET /favicon.ico HTTP/1.1").is_none());
        assert!(
            parse_redirect("GET /?error=access_denied&state=a HTTP/1.1")
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn auth_url_has_pkce_and_offline() {
        let cfg = ClientConfig {
            client_id: "id".into(),
            client_secret: "s".into(),
        };
        let u = auth_url(&cfg, "http://127.0.0.1:5000", "ch", "st");
        assert!(u.starts_with(AUTH_URL));
        for part in [
            "code_challenge=ch",
            "code_challenge_method=S256",
            "access_type=offline",
            "state=st",
        ] {
            assert!(u.contains(part), "{part} missing in {u}");
        }
    }

    #[test]
    fn client_file_formats() {
        let flat = ClientConfig::parse(r#"{"client_id":"a","client_secret":"b"}"#).unwrap();
        assert_eq!(flat.client_id, "a");
        let google = ClientConfig::parse(
            r#"{"installed":{"client_id":"x.apps.googleusercontent.com","client_secret":"y","redirect_uris":["http://localhost"]}}"#,
        )
        .unwrap();
        assert_eq!(google.client_secret, "y");
        assert!(ClientConfig::parse(r#"{"client_id":""}"#).is_err());
    }
}
