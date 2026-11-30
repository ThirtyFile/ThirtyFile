//! Signing an MCP client in with OAuth 2.1 (#759), as the MCP authorization spec asks: the server describes itself
//! (`/.well-known/oauth-authorization-server`, `/.well-known/oauth-protected-resource`), a client registers itself
//! (`POST /oauth/register`, RFC 7591; public clients only), sends the person to `/oauth/authorize`, where they sign in
//! as usual and choose what the client's API token may do, in which folder and for how long, and approve with their
//! password; the client then exchanges the one-time code for the token (`POST /oauth/token`, with PKCE S256).
//!
//! The access token is an ordinary API token: it is listed under API tokens, removing it stops the client, and every
//! permission, folder limit and approval applies. Codes live in memory for two minutes and work once.

use std::{collections::HashMap, net::SocketAddr};

use axum::{
    Form, Json,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api_tokens::CreateReq,
    auth::{self, User, client_ip, limit_key_ip},
    error::{AppError, AppResult},
    state::AppState,
    util::{now, random_token, sha256_hex},
};

/// How long a code waits to be exchanged
const CODE_SECONDS: i64 = 120;
/// Clients one address may register in the sign-in window, and clients kept at most
const REGISTRATIONS_PER_ADDRESS: usize = 10;
const MAX_CLIENTS: i64 = 1000;
/// A client nobody signed in with for this long is removed
const UNUSED_DAYS: i64 = 90;

/// MCP is off until an administrator turns it on: until then none of it exists
pub fn enabled(st: &AppState) -> AppResult<()> {
    if st.system.read().mcp_enabled { Ok(()) } else { Err(AppError::not_found("Not found")) }
}

/// What the server says about itself as an OAuth authorization server (RFC 8414)
pub async fn authorization_server(State(st): State<AppState>, headers: HeaderMap) -> AppResult<Json<Value>> {
    enabled(&st)?;
    let base = crate::sso::base_url(&st, &headers);
    Ok(Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
    })))
}

/// What the server says about `/mcp` as a protected resource (RFC 9728)
pub async fn protected_resource(State(st): State<AppState>, headers: HeaderMap) -> AppResult<Json<Value>> {
    enabled(&st)?;
    let base = crate::sso::base_url(&st, &headers);
    Ok(Json(json!({ "resource": format!("{base}/mcp"), "authorization_servers": [base], "bearer_methods_supported": ["header"] })))
}

/// An address a sign-in may return to: https, or http to this computer only (where MCP clients wait for the code)
fn acceptable_redirect(uri: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(uri) else { return false };
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    url.fragment().is_none() && (url.scheme() == "https" || (url.scheme() == "http" && local)) && url.host_str().is_some()
}

#[derive(Deserialize)]
pub struct RegisterReq {
    #[serde(default)]
    redirect_uris: Vec<String>,
    #[serde(default)]
    client_name: Option<String>,
}

fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (status, Json(json!({ "error": error, "error_description": description }))).into_response()
}

/// `POST /oauth/register`: a client registers itself (public: no secret)
pub async fn register(State(st): State<AppState>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(req): Json<RegisterReq>) -> Response {
    if let Err(e) = enabled(&st) {
        return e.into_response();
    }
    let ip = client_ip(&st, addr, &headers);
    if !auth::begin_attempt(&st, &format!("oauth-register:{}", limit_key_ip(&ip)), REGISTRATIONS_PER_ADDRESS) {
        return oauth_error(StatusCode::TOO_MANY_REQUESTS, "invalid_request", "Too many clients registered from here: try again in 15 minutes");
    }
    if req.redirect_uris.is_empty() || req.redirect_uris.len() > 5 || !req.redirect_uris.iter().all(|u| u.len() <= 2000 && acceptable_redirect(u)) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri", "Give one to five redirect addresses: https, or http to localhost");
    }
    let name: String = req.client_name.unwrap_or_default().chars().filter(|c| !c.is_control()).take(60).collect();
    let name = if name.trim().is_empty() { "MCP client".to_string() } else { name.trim().to_string() };
    let id = format!("mcp_{}", random_token(24));
    let saved = async {
        let _w = st.write_lock.lock().await;
        let ts = now();
        sqlx::query("DELETE FROM oauth_clients WHERE COALESCE(last_used_at, created_at) < ?").bind(ts - UNUSED_DAYS * 86400).execute(&st.db).await?;
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM oauth_clients").fetch_one(&st.db).await?;
        if count >= MAX_CLIENTS {
            return Ok::<bool, sqlx::Error>(false);
        }
        sqlx::query("INSERT INTO oauth_clients (id, name, redirect_uris, created_at) VALUES (?, ?, ?, ?)")
            .bind(&id)
            .bind(&name)
            .bind(serde_json::to_string(&req.redirect_uris).unwrap_or_default())
            .bind(ts)
            .execute(&st.db)
            .await?;
        Ok(true)
    }
    .await;
    match saved {
        Ok(true) => (
            StatusCode::CREATED,
            Json(json!({
                "client_id": id,
                "client_name": name,
                "redirect_uris": req.redirect_uris,
                "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code"],
                "response_types": ["code"],
            })),
        )
            .into_response(),
        Ok(false) => oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable", "Too many clients are registered"),
        Err(e) => AppError::from(e).into_response(),
    }
}

/// A code waiting to be exchanged for its token (a part of `AppState`)
pub(super) struct Code {
    client_id: String,
    redirect_uri: String,
    /// The PKCE challenge (S256)
    challenge: String,
    /// The API token it gives
    token: String,
    expires_in: i64,
    pub(super) created_at: i64,
}

#[derive(Default)]
pub struct Memory {
    pub(super) codes: crate::sync::Mutex<HashMap<String, Code>>,
}

async fn client(st: &AppState, id: &str) -> AppResult<(String, Vec<String>)> {
    let row: Option<(String, String)> = sqlx::query_as("SELECT name, redirect_uris FROM oauth_clients WHERE id = ?").bind(id).fetch_optional(&st.db).await?;
    let (name, uris) = row.ok_or_else(|| AppError::bad_request("This MCP client isn't registered here: connect it again").with_code("invalid_client"))?;
    Ok((name, serde_json::from_str(&uris).unwrap_or_default()))
}

#[derive(Deserialize)]
pub struct AuthorizeQuery {
    client_id: String,
    redirect_uri: String,
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
    /// The client's own value, given back with the code
    #[serde(default)]
    state: Option<String>,
}

#[derive(Serialize, Debug)]
pub struct AuthorizeInfo {
    /// What the client calls itself, and where the sign-in returns to: for the person to check
    pub(super) client_name: String,
    pub(super) redirect_host: String,
}

/// Checks a sign-in the page is about to show or approve: a registered client, a redirect it registered, a code
/// response with an S256 challenge
async fn checked(st: &AppState, q: &AuthorizeQuery) -> AppResult<AuthorizeInfo> {
    enabled(st)?;
    let (name, uris) = client(st, &q.client_id).await?;
    if !uris.contains(&q.redirect_uri) {
        return Err(AppError::bad_request("This address isn't one the MCP client registered").with_code("invalid_redirect_uri"));
    }
    if q.response_type != "code" || q.code_challenge_method != "S256" || q.code_challenge.len() < 43 || q.code_challenge.len() > 128 {
        return Err(AppError::bad_request("The MCP client asked for a sign-in this server doesn't do (a code with PKCE S256)").with_code("invalid_request"));
    }
    let host = reqwest::Url::parse(&q.redirect_uri).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    Ok(AuthorizeInfo { client_name: name, redirect_host: host })
}

/// `GET /api/oauth/authorize` (browser): what the sign-in page shows
pub async fn describe(State(st): State<AppState>, _user: User, Query(q): Query<AuthorizeQuery>) -> AppResult<Json<AuthorizeInfo>> {
    Ok(Json(checked(&st, &q).await?))
}

#[derive(Deserialize)]
pub struct ApproveReq {
    #[serde(flatten)]
    request: AuthorizeQuery,
    /// What the token may do, in which folder and for how long, and the password (as when making a token)
    token: CreateReq,
}

/// `POST /api/oauth/authorize` (browser): the person approves; the answer is where to send the browser, with the code
pub async fn approve(
    State(st): State<AppState>,
    user: User,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<ApproveReq>,
) -> AppResult<Json<Value>> {
    if user.api_token.is_some() {
        return Err(AppError::forbidden("An API token can't sign in an MCP client"));
    }
    checked(&st, &req.request).await?;
    let ip = client_ip(&st, addr, &headers);
    let made = crate::api_tokens::make(&st, &user, req.token, &ip, &headers).await?;
    let token = made["token"].as_str().unwrap_or_default().to_string();
    let expires_in = made["api_token"]["expires_at"].as_i64().unwrap_or_default() - now();
    let code = random_token(40);
    {
        let mut codes = st.part::<Memory>().codes.lock();
        let ts = now();
        codes.retain(|_, c| ts - c.created_at <= CODE_SECONDS);
        codes.insert(
            sha256_hex(code.as_bytes()),
            Code {
                client_id: req.request.client_id.clone(),
                redirect_uri: req.request.redirect_uri.clone(),
                challenge: req.request.code_challenge.clone(),
                token,
                expires_in,
                created_at: ts,
            },
        );
    }
    sqlx::query("UPDATE oauth_clients SET last_used_at = ? WHERE id = ?").bind(now()).bind(&req.request.client_id).execute(&st.db).await?;
    let mut url = reqwest::Url::parse(&req.request.redirect_uri).map_err(AppError::internal)?;
    url.query_pairs_mut().append_pair("code", &code);
    if let Some(state) = &req.request.state {
        url.query_pairs_mut().append_pair("state", state);
    }
    Ok(Json(json!({ "redirect": url.as_str() })))
}

#[derive(Deserialize)]
pub struct TokenReq {
    grant_type: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    code_verifier: String,
}

/// `POST /oauth/token`: the client exchanges its code for the API token, proving with the PKCE verifier that it is the
/// one that asked
pub async fn token(State(st): State<AppState>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Form(req): Form<TokenReq>) -> Response {
    if let Err(e) = enabled(&st) {
        return e.into_response();
    }
    let ip = client_ip(&st, addr, &headers);
    let key = format!("ip:{}", limit_key_ip(&ip));
    if auth::attempts_exhausted(&st, &key, auth::IP_FAIL_LIMIT) {
        return oauth_error(StatusCode::TOO_MANY_REQUESTS, "invalid_request", "Too many failed attempts: try again in 15 minutes");
    }
    if req.grant_type != "authorization_code" {
        return oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type", "Only authorization codes are exchanged here");
    }
    // A code is taken out at once: it works once, whatever happens next
    let code = st.part::<Memory>().codes.lock().remove(&sha256_hex(req.code.as_bytes()));
    let verified = code.filter(|c| {
        let challenge = URL_SAFE_NO_PAD.encode(<sha2::Sha256 as sha2::Digest>::digest(req.code_verifier.as_bytes()));
        now() - c.created_at <= CODE_SECONDS && c.client_id == req.client_id && c.redirect_uri == req.redirect_uri && challenge == c.challenge
    });
    let Some(code) = verified else {
        auth::begin_attempt(&st, &key, auth::IP_FAIL_LIMIT);
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "The code is wrong, used, expired, or not this client's");
    };
    let mut res = Json(json!({ "access_token": code.token, "token_type": "Bearer", "expires_in": code.expires_in })).into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    res
}
