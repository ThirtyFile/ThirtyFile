//! Signing in through the browser (`tfile auth login` in a terminal, #754): the server gives a code to show and a
//! secret to wait with; the person opens the page, signs in as usual, checks the code, chooses what the API token may do
//! and approves; then the token comes here. It is the device authorization grant of OAuth (RFC 8628).

use std::{process::Stdio, time::Duration};

use serde_json::json;

use crate::{
    client::{Client, Request},
    config::Connection,
    error::{Error, Exit, Result},
};

/// What this program is called on the page: `tfile on <computer>`
fn device_name() -> String {
    let computer = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());
    match computer {
        Some(c) => format!("tfile on {c}"),
        None => "tfile".into(),
    }
}

/// Opens the page in the person's browser; when that can't be done, the address printed is enough
fn open(url: &str) {
    let mut command = if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    let _ = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// Waits for the person to approve in the browser; the answer is the API token
pub async fn sign_in(server: &str, browser: bool) -> Result<String> {
    let client = Client::new(&Connection { server: server.to_string(), token: None, profile: None, space: None, keyring: false })?;
    let started = client.json(&Request::post("/api/auth/device", json!({ "name": device_name() }))).await.map_err(|mut e| {
        if e.exit == Exit::NotFound {
            e.message = "This server can't sign in through the browser yet: paste an API token with --with-token".into();
        }
        e
    })?;
    let text = |key: &str| started[key].as_str().map(str::to_string).ok_or_else(|| Error::failed("The server's answer can't be read"));
    let (secret, code, page) = (text("device_code")?, text("user_code")?, text("verification_uri")?);
    let mut interval = started["interval"].as_u64().unwrap_or(5).max(1);
    let expires = started["expires_in"].as_u64().unwrap_or(600);
    let url = format!("{server}{page}?code={code}");
    eprintln!("Open {url}");
    eprintln!("and check that it shows the code {code}. Then choose what tfile may do, and approve.");
    if browser {
        open(&url);
    }
    let until = std::time::Instant::now() + Duration::from_secs(expires);
    loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        if std::time::Instant::now() > until {
            return Err(Error::new(Exit::Auth, "expired_token", "The sign-in wasn't approved in time: run tfile auth login again"));
        }
        match client.json(&Request::post("/api/auth/device/token", json!({ "device_code": secret }))).await {
            Ok(answer) => {
                return answer["token"].as_str().map(str::to_string).ok_or_else(|| Error::failed("The server's answer can't be read"));
            }
            Err(e) if e.code == "authorization_pending" => {}
            Err(e) if e.code == "slow_down" => interval += 5,
            // The connection broke for a moment: ask again
            Err(e) if e.status.is_none() || e.exit == Exit::Later => {}
            Err(mut e) => {
                if e.code == "access_denied" || e.code == "expired_token" {
                    e.exit = Exit::Auth;
                }
                return Err(e);
            }
        }
    }
}
