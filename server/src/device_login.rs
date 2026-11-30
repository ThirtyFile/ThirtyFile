//! Signing a command line in through the browser (`tfile auth login`, #754), as the device authorization grant of
//! OAuth (RFC 8628) works: the program asks for a sign-in and gets a code to show and a secret to wait with; the person
//! opens `/device` in a browser where they are signed in as usual (password, two-factor, passkey or single sign-on),
//! checks the code and the program's name, chooses what the API token may do, in which folder and for how long, and
//! approves. The program then receives the token, once.
//!
//! Requests live in memory for ten minutes: a server that restarts meanwhile only means signing in again. A code works
//! once, a program that asks too often is told to slow down, and guessing codes is limited per address and per account.

use std::{collections::HashMap, net::SocketAddr};

use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    api_tokens::{self, CreateReq},
    auth::{self, User, client_ip, limit_key_ip},
    error::{AppError, AppResult},
    state::AppState,
    util::{now, random_token, sha256_hex},
};

/// How long a request waits for the person
const EXPIRES: i64 = 600;
/// How often a program may ask whether it was approved
const INTERVAL: i64 = 5;
/// Requests waiting at the same time, from everyone
const MAX_WAITING: usize = 1000;
/// Requests one address may start, and codes one account may get wrong, in the sign-in window
const STARTS_PER_ADDRESS: usize = 20;
const WRONG_CODES: usize = 10;
/// The letters of a code: no vowels (no words), nothing that looks like a digit
const LETTERS: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";

/// What a request is waiting for
#[derive(Clone)]
enum Answer {
    Waiting,
    /// The token, until the program takes it
    Approved(Value),
    Denied,
}

#[derive(Clone)]
struct Request {
    /// SHA-256 of the program's secret
    secret: String,
    code: String,
    /// What the program calls itself ("tfile on laptop")
    name: String,
    ip: String,
    created_at: i64,
    last_asked: i64,
    answer: Answer,
}

/// Requests waiting, by code (a part of `AppState`)
#[derive(Default)]
pub struct Memory {
    requests: crate::sync::Mutex<HashMap<String, Request>>,
}

fn forget_old(requests: &mut HashMap<String, Request>) {
    let cutoff = now() - EXPIRES;
    requests.retain(|_, r| r.created_at > cutoff);
}

/// A code as people type it: letters in any case, with or without the dash and spaces
fn normal(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

fn new_code() -> String {
    let mut rng = rand::rng();
    let letters: String = (0..8).map(|_| LETTERS[rng.random_range(0..LETTERS.len())] as char).collect();
    format!("{}-{}", &letters[..4], &letters[4..])
}

#[derive(Deserialize)]
pub struct StartReq {
    /// What the program calls itself, shown to the person
    #[serde(default)]
    name: Option<String>,
}

#[derive(Serialize, Debug)]
pub struct Started {
    /// The program's secret: it asks with it whether it was approved
    device_code: String,
    /// What the person checks in the browser
    user_code: String,
    /// The page, below the server's address
    verification_uri: &'static str,
    expires_in: i64,
    interval: i64,
}

/// `POST /api/auth/device`: a program asks to be signed in
pub async fn start(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<StartReq>,
) -> AppResult<Json<Started>> {
    let ip = client_ip(&st, addr, &headers);
    if !auth::begin_attempt(&st, &format!("device:{}", limit_key_ip(&ip)), STARTS_PER_ADDRESS) {
        return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, "Too many sign-ins were started from here. Try again in 15 minutes."));
    }
    let name: String = req.name.unwrap_or_default().chars().filter(|c| !c.is_control()).take(60).collect();
    let name = if name.trim().is_empty() { "tfile".to_string() } else { name.trim().to_string() };
    let secret = random_token(40);
    let mut requests = st.part::<Memory>().requests.lock();
    forget_old(&mut requests);
    if requests.len() >= MAX_WAITING {
        return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "Too many sign-ins are waiting. Try again in a few minutes.").with_code("busy"));
    }
    let code = loop {
        let code = new_code();
        if !requests.contains_key(&normal(&code)) {
            break code;
        }
    };
    let ts = now();
    let request = Request { secret: sha256_hex(secret.as_bytes()), code: code.clone(), name, ip, created_at: ts, last_asked: ts, answer: Answer::Waiting };
    requests.insert(normal(&code), request);
    Ok(Json(Started { device_code: secret, user_code: code, verification_uri: "/device", expires_in: EXPIRES, interval: INTERVAL }))
}

#[derive(Deserialize)]
pub struct PollReq {
    device_code: String,
}

/// `POST /api/auth/device/token`: the program asks whether it was approved; once it was, the answer is the API token
pub async fn poll(State(st): State<AppState>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(req): Json<PollReq>) -> AppResult<Json<Value>> {
    let ip = client_ip(&st, addr, &headers);
    let key = format!("ip:{}", limit_key_ip(&ip));
    if auth::attempts_exhausted(&st, &key, auth::IP_FAIL_LIMIT) {
        return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, "Too many failed sign-in attempts. Try again in 15 minutes."));
    }
    let secret = sha256_hex(req.device_code.as_bytes());
    let mut requests = st.part::<Memory>().requests.lock();
    forget_old(&mut requests);
    let Some((code, request)) = requests.iter_mut().find(|(_, r)| r.secret == secret) else {
        auth::begin_attempt(&st, &key, auth::IP_FAIL_LIMIT);
        return Err(AppError::bad_request("The sign-in has expired: start again").with_code("expired_token"));
    };
    let code = code.clone();
    match request.answer.clone() {
        Answer::Waiting => {
            let ts = now();
            let early = ts - request.last_asked < INTERVAL - 1;
            request.last_asked = ts;
            if early {
                return Err(AppError::bad_request("Asked too often: wait longer between requests").with_code("slow_down"));
            }
            Err(AppError::bad_request("Waiting for the sign-in to be approved in the browser").with_code("authorization_pending"))
        }
        Answer::Approved(token) => {
            requests.remove(&code);
            Ok(Json(token))
        }
        Answer::Denied => {
            requests.remove(&code);
            Err(AppError::forbidden("The sign-in was denied in the browser").with_code("access_denied"))
        }
    }
}

#[derive(Serialize, Debug)]
pub struct Waiting {
    user_code: String,
    /// What the program calls itself
    name: String,
    /// Where it asked from
    ip: String,
    created_at: i64,
    expires_at: i64,
}

/// The waiting request a code names, for the person signed in; a wrong code is counted against their account
fn waiting(st: &AppState, user: &User, code: &str) -> AppResult<Request> {
    let key = format!("device-code:{}", user.id);
    if auth::attempts_exhausted(st, &key, WRONG_CODES) {
        return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, "Too many wrong codes. Try again in 15 minutes."));
    }
    let mut requests = st.part::<Memory>().requests.lock();
    forget_old(&mut requests);
    match requests.get(&normal(code)) {
        Some(r) if matches!(r.answer, Answer::Waiting) => Ok(r.clone()),
        _ => {
            auth::begin_attempt(st, &key, WRONG_CODES);
            Err(AppError::not_found("No sign-in is waiting with this code. Check it, or start again on the command line."))
        }
    }
}

/// `GET /api/auth/device/{code}`: what is waiting with this code, for the person to check before approving
pub async fn get(State(st): State<AppState>, user: User, Path(code): Path<String>) -> AppResult<Json<Waiting>> {
    let r = waiting(&st, &user, &code)?;
    Ok(Json(Waiting { user_code: r.code, name: r.name, ip: r.ip, created_at: r.created_at, expires_at: r.created_at + EXPIRES }))
}

/// `POST /api/auth/device/{code}/approve`: makes the API token the person chose (as under API tokens, the password
/// asked again) and hands it to the program
pub async fn approve(
    State(st): State<AppState>,
    user: User,
    Path(code): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<CreateReq>,
) -> AppResult<Json<Value>> {
    waiting(&st, &user, &code)?;
    let ip = client_ip(&st, addr, &headers);
    let made = api_tokens::make(&st, &user, req, &ip, &headers).await?;
    let handed = {
        let mut requests = st.part::<Memory>().requests.lock();
        match requests.get_mut(&normal(&code)) {
            Some(r) if matches!(r.answer, Answer::Waiting) => {
                r.answer = Answer::Approved(made.clone());
                true
            }
            _ => false,
        }
    };
    if handed {
        return Ok(Json(json!({ "ok": true, "api_token": made["api_token"] })));
    }
    // Approved or denied meanwhile, or expired: the token made isn't handed to anyone
    if let Some(id) = made["api_token"]["id"].as_str() {
        let _w = st.write_lock.lock().await;
        sqlx::query("DELETE FROM api_tokens WHERE id = ?").bind(id).execute(&st.db).await?;
    }
    Err(AppError::not_found("No sign-in is waiting with this code. Check it, or start again on the command line."))
}

/// `POST /api/auth/device/{code}/deny`: the program gets nothing
pub async fn deny(State(st): State<AppState>, user: User, Path(code): Path<String>) -> AppResult<Json<Value>> {
    waiting(&st, &user, &code)?;
    if let Some(r) = st.part::<Memory>().requests.lock().get_mut(&normal(&code)) {
        r.answer = Answer::Denied;
    }
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests;
