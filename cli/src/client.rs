//! Talking to the server. Requests go to the connection's address only, and redirects aren't followed, so a token
//! never leaves for another one.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Method, Response, header};
use serde_json::Value;

use crate::{
    VERSION,
    config::Connection,
    error::{Error, Exit, Result},
};

/// What is left as it is in a part of a path
const PART: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

pub struct Client {
    http: reqwest::Client,
    pub server: String,
    token: Option<String>,
    /// The folder the API token is limited to, once asked (`token_folder`)
    folder: std::sync::OnceLock<Option<String>>,
}

/// A request to send, or to show with `--dry-run`
#[derive(Debug)]
pub struct Request {
    pub method: String,
    /// From `/api/` on, with the path's parameters filled in
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

#[derive(Debug)]
pub enum Body {
    None,
    Json(Value),
    Bytes(Vec<u8>, String),
}

impl Request {
    pub fn get(path: impl Into<String>) -> Request {
        Request { method: "GET".into(), path: path.into(), query: Vec::new(), headers: Vec::new(), body: Body::None }
    }

    pub fn post(path: impl Into<String>, body: Value) -> Request {
        Request { method: "POST".into(), body: Body::Json(body), ..Request::get(path) }
    }

    /// The whole address on `server`
    pub fn url(&self, server: &str) -> Result<reqwest::Url> {
        if !self.path.starts_with("/api/") {
            return Err(Error::failed("The server described a request outside its API"));
        }
        let mut url = reqwest::Url::parse(&format!("{server}{}", self.path)).map_err(|e| Error::failed(e.to_string()))?;
        if !self.query.is_empty() {
            url.query_pairs_mut().extend_pairs(&self.query);
        }
        Ok(url)
    }
}

/// A value as one part of a path
pub fn path_part(value: &str) -> Result<String> {
    // (a part of dots would walk up the path, written out or encoded)
    if value.is_empty() || value.chars().all(|c| c == '.') {
        return Err(Error::usage(format!("\"{value}\" can't be used here")));
    }
    Ok(utf8_percent_encode(value, PART).to_string())
}

impl Client {
    pub fn new(connection: &Connection) -> Result<Client> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!("tfile/{VERSION}"))
            .connect_timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|e| Error::failed(e.to_string()))?;
        let token = match (&connection.token, &connection.profile) {
            (None, Some(profile)) if connection.keyring => Some(crate::keyring::get(profile)?),
            (token, _) => token.clone(),
        };
        Ok(Client { http, server: connection.server.clone(), token, folder: std::sync::OnceLock::new() })
    }

    /// What it signs in with: an API token, an app password, or nothing (single-user mode)
    pub fn credential(&self) -> &'static str {
        match &self.token {
            Some(t) if t.starts_with("tft_") => "api_token",
            Some(_) => "app_password",
            None => "none",
        }
    }

    /// The folder the API token is limited to, where relative paths start; None for the whole account. Asked once
    pub async fn token_folder(&self) -> Result<Option<String>> {
        if let Some(folder) = self.folder.get() {
            return Ok(folder.clone());
        }
        // Only an API token can be limited to a folder
        let folder = match &self.token {
            Some(token) if token.starts_with("tft_") => {
                let me = self.json(&Request::get("/api/auth/me")).await?;
                me["token_folder"]["id"].as_str().map(str::to_string)
            }
            _ => None,
        };
        Ok(self.folder.get_or_init(|| folder).clone())
    }

    /// Sends a request and gives the answer of a success; anything else is the command's error
    pub async fn send(&self, request: &Request) -> Result<Response> {
        let method = Method::from_bytes(request.method.as_bytes()).map_err(|e| Error::failed(e.to_string()))?;
        let mut call = self.http.request(method, request.url(&self.server)?);
        if let Some(token) = &self.token {
            call = call.bearer_auth(token);
        }
        for (name, value) in &request.headers {
            call = call.header(name, value);
        }
        call = match &request.body {
            Body::None => call,
            Body::Json(value) => call.header(header::CONTENT_TYPE, "application/json").body(value.to_string()),
            Body::Bytes(bytes, kind) => call.header(header::CONTENT_TYPE, kind).body(bytes.clone()),
        };
        let answer = call.send().await.map_err(unreachable)?;
        let status = answer.status();
        if status.is_success() {
            return Ok(answer);
        }
        if status.is_redirection() {
            return Err(Error::failed("The server answered with a redirect: check the address of the profile"));
        }
        let body = answer.bytes().await.unwrap_or_default();
        Err(Error::answered(status.as_u16(), &body))
    }

    /// Sends a request whose answer is JSON (or nothing)
    pub async fn json(&self, request: &Request) -> Result<Value> {
        let answer = self.send(request).await?;
        let body = answer.bytes().await.map_err(unreachable)?;
        if body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&body).map_err(|_| Error::failed("The server's answer isn't JSON: is the address a ThirtyFile server?"))
    }
}

pub fn unreachable(e: reqwest::Error) -> Error {
    // The address may hold what was asked for: leave it out
    let e = e.without_url();
    let mut message = e.to_string();
    let mut cause = std::error::Error::source(&e);
    while let Some(next) = cause {
        message = format!("{message}: {next}");
        cause = next.source();
    }
    Error::new(Exit::Later, "unreachable", format!("The server can't be reached: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_stay_in_their_part_of_the_path() {
        assert_eq!(path_part("a1B-2_c").unwrap(), "a1B-2_c");
        assert_eq!(path_part("a/b?c#d %").unwrap(), "a%2Fb%3Fc%23d%20%25");
        for refused in ["", ".", "..", "..."] {
            assert!(path_part(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn requests_stay_inside_the_api_of_their_server() {
        let mut request = Request::get("/api/search");
        request.query.push(("q".into(), "a b&c".into()));
        assert_eq!(request.url("https://files.example.com").unwrap().as_str(), "https://files.example.com/api/search?q=a+b%26c");
        for refused in ["https://attacker.example.com/api/x", "//attacker.example.com/api/x", "/metrics"] {
            assert!(Request::get(refused).url("https://files.example.com").is_err(), "{refused}");
        }
    }
}
