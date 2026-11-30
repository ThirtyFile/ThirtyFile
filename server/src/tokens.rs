//! App passwords: tokens people create under "My account › App passwords" for scripts, backups and file clients, and
//! for accounts that only sign in through single sign-on and have no password.
//!
//! A token is `tfa_<id>_<secret>`; only its SHA-256 is stored, and it is shown once when created. It is sent as
//! `Authorization: Bearer <token>`, or as the password of HTTP Basic sign-in (username + app password). Tokens only work
//! on the registered operations (file operations, see operations/): the account itself, sign-in methods, sharing
//! and administration always need a browser session. A read-only token is refused for anything but reading (see `reads_only`).
//! Signing a request in with a token is in auth/app_passwords.rs.

use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    auth::{User, client_ip},
    error::{AppError, AppResult},
    logs,
    state::AppState,
    util::{now, random_token, sha256_hex},
};

use crate::auth::app_passwords::{ID_LEN, PREFIX};

const SECRET_LEN: usize = 40;
/// App passwords one person may have
pub const MAX_PER_USER: i64 = 50;
const MAX_DAYS: i64 = 3650;

// ───────────── My app passwords ─────────────

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct AppPassword {
    id: String,
    name: String,
    /// read or write
    scope: String,
    created_at: i64,
    expires_at: Option<i64>,
    last_used_at: Option<i64>,
    last_ip: String,
}

const COLS: &str = "id, name, scope, created_at, expires_at, last_used_at, last_ip";

pub async fn list(State(st): State<AppState>, user: User) -> AppResult<Json<Vec<AppPassword>>> {
    let sql = format!("SELECT {COLS} FROM app_passwords WHERE user_id = ? ORDER BY created_at DESC, id");
    Ok(Json(sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).bind(user.id).fetch_all(&st.db).await?))
}

#[derive(Deserialize)]
pub struct CreateReq {
    name: String,
    /// read or write
    scope: String,
    /// Days until it stops working; None = never
    #[serde(default)]
    expires_days: Option<i64>,
    /// The account's current password (accounts that have one)
    #[serde(default)]
    password: Option<String>,
    /// A two-factor code, when the account has two-factor sign-in
    #[serde(default)]
    code: Option<String>,
}

/// Who is acting, asked again with an administrator's change that hands over accounts (see `confirm_identity`): their
/// password, and a two-factor code when they have one
#[derive(Deserialize, Default)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[cfg_attr(test, schemars(rename = "IdentityConfirmation"))]
pub struct Confirmation {
    #[serde(default)]
    pub my_password: Option<String>,
    #[serde(default)]
    pub my_code: Option<String>,
}

impl Confirmation {
    pub async fn check(self, st: &AppState, user: &User) -> AppResult<()> {
        confirm_identity(st, user, self.my_password, self.my_code.as_deref(), crate::admin::SIGN_IN_AGAIN).await
    }
}

/// Accounts without a password (single sign-on) confirm who they are by having signed in this recently
const RECENT_SIGN_IN: i64 = 10 * 60;

/// Before a change that outlasts the browser session making it (an app password, a linked sign-in method, the
/// account's email address), asks who it is again: the password (and a two-factor code when the account has one), or
/// for accounts that sign in with single sign-on, a recent sign-in (`sign_in_again` is the message when
/// it isn't recent enough)
pub async fn confirm_identity(st: &AppState, user: &User, password: Option<String>, code: Option<&str>, sign_in_again: &'static str) -> AppResult<()> {
    let (hash,): (String,) = sqlx::query_as("SELECT password_hash FROM users WHERE id = ?").bind(user.id).fetch_one(&st.db).await?;
    if hash == crate::auth::NO_PASSWORD {
        let signed_in: Option<(i64,)> =
            sqlx::query_as("SELECT created_at FROM sessions WHERE id = ? AND user_id = ?").bind(&user.session_id).bind(user.id).fetch_optional(&st.db).await?;
        if signed_in.is_none_or(|(at,)| now() - at > RECENT_SIGN_IN) {
            return Err(AppError::forbidden(sign_in_again).with_code("sign_in_again"));
        }
        return Ok(());
    }
    let Some(password) = password.filter(|p| !p.is_empty()) else {
        return Err(AppError::bad_request("Enter your current password"));
    };
    crate::auth::confirm_password(st, user.id, password).await?;
    crate::twofactor::confirm_code(st, user.id, code).await
}

/// Whether someone may hand out credentials of a published folder (an S3 key, an FTP password), or turn it on or widen
/// it again: credentials act as the person who published it, so only they or an administrator can. Others who manage
/// the folder can still turn it off, narrow it or delete it.
pub fn may_hand_out(current: &User, creator_id: i64) -> AppResult<()> {
    if current.is_admin() || current.id == creator_id {
        return Ok(());
    }
    Err(AppError::forbidden("Only the person who published it, or an administrator, can give out its credentials or open it up again"))
}

/// Creates an app password; the token is in the response and can't be shown again
pub async fn create(
    State(st): State<AppState>,
    user: User,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<CreateReq>,
) -> AppResult<Json<Value>> {
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
        return Err(AppError::bad_request("Give the app password a name of at most 60 characters"));
    }
    if !matches!(req.scope.as_str(), "read" | "write") {
        return Err(AppError::bad_request("Choose whether the app password may only read files or also change them"));
    }
    if req.expires_days.is_some_and(|d| !(1..=MAX_DAYS).contains(&d)) {
        return Err(AppError::bad_request("An app password can be valid for 1 to 3650 days"));
    }
    confirm_identity(&st, &user, req.password, req.code.as_deref(), "Sign out and sign in again, then create the app password within 10 minutes").await?;
    let ip = client_ip(&st, addr, &headers);
    let id = random_token(ID_LEN);
    let token = format!("{PREFIX}{id}_{}", random_token(SECRET_LEN));
    let ts = now();
    {
        let _w = st.write_lock.lock().await;
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM app_passwords WHERE user_id = ?").bind(user.id).fetch_one(&st.db).await?;
        if count >= MAX_PER_USER {
            return Err(AppError::bad_request("You can have at most 50 app passwords. Remove one you no longer use first."));
        }
        sqlx::query("INSERT INTO app_passwords (id, user_id, name, token_hash, scope, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?)")
            .bind(&id)
            .bind(user.id)
            .bind(name)
            .bind(sha256_hex(token.as_bytes()))
            .bind(&req.scope)
            .bind(ts)
            .bind(req.expires_days.map(|d| ts + d * 86400))
            .execute(&st.db)
            .await?;
    }
    logs::record_login_via(&st, Some(user.id), &user.username, "app_password_created", "app_password", &ip, &headers);
    // Told in the app and by email, so an app password someone else made doesn't go unnoticed
    let notice = crate::notify::Notice { kind: "app_password", node_id: None, data: json!({ "name": name, "scope": req.scope, "ip": ip }) };
    let emails = {
        let _w = st.write_lock.lock().await;
        crate::notify::add(&mut *st.db.acquire().await?, &[user.id], &notice).await?
    };
    crate::notify::send_later(&st, emails);
    let sql = format!("SELECT {COLS} FROM app_passwords WHERE id = ?");
    let row: AppPassword = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).bind(&id).fetch_one(&st.db).await?;
    Ok(Json(json!({ "token": token, "app_password": row })))
}

pub async fn delete(
    State(st): State<AppState>,
    user: User,
    Path(id): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    let removed = {
        let _w = st.write_lock.lock().await;
        sqlx::query("DELETE FROM app_passwords WHERE id = ? AND user_id = ?").bind(&id).bind(user.id).execute(&st.db).await?.rows_affected()
    };
    if removed == 0 {
        return Err(AppError::not_found("App password not found"));
    }
    logs::record_login_via(&st, Some(user.id), &user.username, "app_password_revoked", "app_password", &client_ip(&st, addr, &headers), &headers);
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode, header};
    use base64::{Engine, engine::general_purpose::STANDARD};

    use super::*;
    use crate::{
        auth::{self, app_passwords::AllowAppPasswords},
        testutil,
    };

    fn addr() -> ConnectInfo<SocketAddr> {
        ConnectInfo("203.0.113.9:5000".parse().unwrap())
    }

    async fn new_token(env: &testutil::TestEnv, user: &User, scope: &str, expires_days: Option<i64>) -> (String, String) {
        let req = CreateReq { name: "Backup".into(), scope: scope.into(), expires_days, password: Some(testutil::password().into()), code: None };
        let Json(v) = create(State(env.st.clone()), user.clone(), addr(), HeaderMap::new(), Json(req)).await.unwrap();
        (v["token"].as_str().unwrap().to_string(), v["app_password"]["id"].as_str().unwrap().to_string())
    }

    /// Runs the `User` extractor on a request to a route that accepts app passwords
    async fn with_header(env: &testutil::TestEnv, method: Method, value: &str) -> Result<User, StatusCode> {
        use axum::extract::FromRequestParts;
        let req = axum::http::Request::builder().method(method).header(header::AUTHORIZATION, value).body(()).unwrap();
        let (mut parts, _) = req.into_parts();
        parts.extensions.insert(AllowAppPasswords);
        parts.extensions.insert(addr());
        User::from_request_parts(&mut parts, &env.st).await.map_err(|e| e.status)
    }

    fn basic(user: &str, password: &str) -> String {
        format!("Basic {}", STANDARD.encode(format!("{user}:{password}")))
    }

    #[tokio::test]
    async fn app_passwords_sign_in_with_bearer_or_basic() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let bob = env.user("bob", true).await;
        let (token, id) = new_token(&env, &amy, "write", None).await;
        assert!(token.starts_with("tfa_") && token.len() > 50);

        // Only the hash is stored, and the list never shows the token
        let (hash,): (String,) = sqlx::query_as("SELECT token_hash FROM app_passwords WHERE id = ?").bind(&id).fetch_one(&env.st.db).await.unwrap();
        assert_eq!(hash, sha256_hex(token.as_bytes()));
        let Json(list) = super::list(State(env.st.clone()), amy.clone()).await.unwrap();
        let shown = serde_json::to_string(&list).unwrap();
        assert!(!shown.contains(&token) && !shown.contains(&hash) && list.len() == 1);

        assert_eq!(with_header(&env, Method::GET, &format!("Bearer {token}")).await.unwrap().id, amy.id);
        assert_eq!(with_header(&env, Method::PUT, &basic("Amy", &token)).await.unwrap().id, amy.id);
        assert!(with_header(&env, Method::GET, &basic("amy", &token)).await.unwrap().session_id.is_none());
        // Someone else's username, the account's own password, or a changed secret: refused
        assert_eq!(with_header(&env, Method::GET, &basic("bob", &token)).await.unwrap_err(), StatusCode::UNAUTHORIZED);
        assert_eq!(with_header(&env, Method::GET, &basic("amy", testutil::password())).await.unwrap_err(), StatusCode::UNAUTHORIZED);
        // (another last character: replacing it with a fixed one leaves the token as it was when it already ends in that)
        let last = if token.ends_with('x') { 'y' } else { 'x' };
        let tampered = format!("{}{last}", &token[..token.len() - 1]);
        assert_eq!(with_header(&env, Method::GET, &format!("Bearer {tampered}")).await.unwrap_err(), StatusCode::UNAUTHORIZED);

        // Only its owner can remove it; afterwards it stops working
        assert_eq!(delete(State(env.st.clone()), bob, Path(id.clone()), addr(), HeaderMap::new()).await.unwrap_err().status, StatusCode::NOT_FOUND);
        let _ = delete(State(env.st.clone()), amy.clone(), Path(id), addr(), HeaderMap::new()).await.unwrap();
        assert_eq!(with_header(&env, Method::GET, &format!("Bearer {token}")).await.unwrap_err(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn read_only_expired_and_disabled() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let (read, _) = new_token(&env, &amy, "read", Some(30)).await;
        assert!(with_header(&env, Method::GET, &format!("Bearer {read}")).await.is_ok());
        assert!(with_header(&env, Method::HEAD, &format!("Bearer {read}")).await.is_ok());
        for m in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert_eq!(with_header(&env, m, &format!("Bearer {read}")).await.unwrap_err(), StatusCode::FORBIDDEN);
        }
        sqlx::query("UPDATE app_passwords SET expires_at = ?").bind(now() - 1).execute(&env.st.db).await.unwrap();
        assert_eq!(with_header(&env, Method::GET, &format!("Bearer {read}")).await.unwrap_err(), StatusCode::UNAUTHORIZED);

        let (write, _) = new_token(&env, &amy, "write", None).await;
        sqlx::query("UPDATE users SET disabled = 1 WHERE id = ?").bind(amy.id).execute(&env.st.db).await.unwrap();
        assert_eq!(with_header(&env, Method::GET, &format!("Bearer {write}")).await.unwrap_err(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn app_passwords_only_work_where_they_are_allowed() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let (token, _) = new_token(&env, &amy, "write", None).await;
        let req = axum::http::Request::builder().header(header::AUTHORIZATION, format!("Bearer {token}"));
        assert!(env.request_user(req).await.is_none());
    }

    #[tokio::test]
    async fn guessing_app_passwords_is_limited() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let (token, _) = new_token(&env, &amy, "write", None).await;
        for i in 0..auth::IP_FAIL_LIMIT {
            let guess = format!("Bearer tfa_{}_{}", random_token(ID_LEN), i);
            assert_eq!(with_header(&env, Method::GET, &guess).await.unwrap_err(), StatusCode::UNAUTHORIZED);
        }
        // Even the right token is refused from that address for a while
        assert_eq!(with_header(&env, Method::GET, &format!("Bearer {token}")).await.unwrap_err(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn names_scopes_and_expiry_are_checked() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let bad = |name: &str, scope: &str, days: Option<i64>| {
            let req = CreateReq { name: name.into(), scope: scope.into(), expires_days: days, password: Some(testutil::password().into()), code: None };
            create(State(env.st.clone()), amy.clone(), addr(), HeaderMap::new(), Json(req))
        };
        assert!(bad(" ", "read", None).await.is_err());
        assert!(bad(&"x".repeat(61), "read", None).await.is_err());
        assert!(bad("ok", "admin", None).await.is_err());
        assert!(bad("ok", "read", Some(0)).await.is_err());
        assert!(bad("ok", "read", Some(MAX_DAYS + 1)).await.is_err());
        let Json(v) = bad("ok", "read", Some(7)).await.unwrap();
        let expires = v["app_password"]["expires_at"].as_i64().unwrap();
        assert!((expires - now() - 7 * 86400).abs() < 5);
    }

    async fn count(env: &testutil::TestEnv, table: &str, user: &User) -> i64 {
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE user_id = ?");
        let (n,): (i64,) = sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(user.id).fetch_one(&env.st.db).await.unwrap();
        n
    }

    #[tokio::test]
    async fn making_an_app_password_asks_who_it_is_again() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let (session, _) = env.sign_in(&amy, "Browser").await;
        let make = |password: Option<&str>, code: Option<&str>| {
            let req = serde_json::from_value(json!({ "name": "Backup", "scope": "write", "password": password, "code": code })).unwrap();
            create(State(env.st.clone()), session.clone(), addr(), HeaderMap::new(), Json(req))
        };
        // A session alone isn't enough: the password must come with it
        assert!(make(None, None).await.is_err());
        assert!(make(Some(&testutil::wrong_password()), None).await.is_err());
        assert!(make(Some(testutil::password()), None).await.is_ok());
        // The owner is told, in the app
        let (kind,): (String,) = sqlx::query_as("SELECT kind FROM notifications WHERE user_id = ?").bind(amy.id).fetch_one(&env.st.db).await.unwrap();
        assert_eq!(kind, "app_password");

        // With two-factor sign-in, a code too
        let codes = crate::twofactor::tests::set_up_for(&env, &amy).await;
        let err = make(Some(testutil::password()), None).await.unwrap_err();
        assert_eq!(err.code, Some("two_factor_code"));
        assert!(make(Some(testutil::password()), Some("000000")).await.is_err());
        assert!(make(Some(testutil::password()), Some(&codes[0])).await.is_ok());
    }

    #[tokio::test]
    async fn accounts_without_a_password_make_one_right_after_signing_in() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?").bind(crate::auth::NO_PASSWORD).bind(amy.id).execute(&env.st.db).await.unwrap();
        let (session, _) = env.sign_in(&amy, "Browser").await;
        let make = || {
            let req = serde_json::from_value(json!({ "name": "Backup", "scope": "read" })).unwrap();
            create(State(env.st.clone()), session.clone(), addr(), HeaderMap::new(), Json(req))
        };
        assert!(make().await.is_ok());
        sqlx::query("UPDATE sessions SET created_at = created_at - 3600 WHERE user_id = ?").bind(amy.id).execute(&env.st.db).await.unwrap();
        assert_eq!(make().await.unwrap_err().code, Some("sign_in_again"));
    }

    #[tokio::test]
    async fn changing_or_resetting_the_password_removes_app_passwords() {
        let env = testutil::env().await;
        let admin = env.admin().await;
        let amy = env.user("amy", true).await;
        let (session, cookie) = env.sign_in(&amy, "Browser").await;
        let _ = env.sign_in(&amy, "Laptop").await;

        let _ = new_token(&env, &amy, "write", None).await;
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        let req = serde_json::from_value(json!({ "current": testutil::password(), "new": "another long password" })).unwrap();
        let _ = crate::signin::change_password(State(env.st.clone()), addr(), headers, session, Json(req)).await.unwrap();
        assert_eq!((count(&env, "app_passwords", &amy).await, count(&env, "sessions", &amy).await), (0, 1), "only this browser stays signed in");

        // (the password everyone has in the tests again)
        sqlx::query("UPDATE users SET password_hash = (SELECT password_hash FROM users WHERE id = ?) WHERE id = ?")
            .bind(admin.id)
            .bind(amy.id)
            .execute(&env.st.db)
            .await
            .unwrap();
        let _ = new_token(&env, &amy, "write", None).await;
        let req = serde_json::from_value(json!({ "password": "reset by the admin", "my_password": testutil::password() })).unwrap();
        let _ = crate::admin::update(State(env.st.clone()), auth::Admin(admin.clone()), Path(amy.id), Json(req)).await.unwrap();
        assert_eq!((count(&env, "app_passwords", &amy).await, count(&env, "sessions", &amy).await), (0, 0));

        // Resetting two-factor sign-in (a lost phone): whatever was signed in with it stops working too
        sqlx::query("UPDATE users SET password_hash = (SELECT password_hash FROM users WHERE id = ?) WHERE id = ?")
            .bind(admin.id)
            .bind(amy.id)
            .execute(&env.st.db)
            .await
            .unwrap();
        let _ = crate::twofactor::tests::set_up_for(&env, &amy).await;
        let _ = env.sign_in(&amy, "Phone").await;
        sqlx::query("INSERT INTO app_passwords (id, user_id, name, token_hash, scope, created_at) VALUES ('x', ?, 'Old', 'h', 'read', 0)")
            .bind(amy.id)
            .execute(&env.st.db)
            .await
            .unwrap();
        let _ = crate::twofactor::admin_reset(
            State(env.st.clone()),
            auth::Admin(admin),
            Path(amy.id),
            addr(),
            HeaderMap::new(),
            Json(crate::twofactor::tests::as_admin()),
        )
        .await
        .unwrap();
        assert_eq!((count(&env, "app_passwords", &amy).await, count(&env, "sessions", &amy).await), (0, 0));
    }

    #[tokio::test]
    async fn requiring_two_factor_sign_in_ends_sessions_without_it() {
        let env = testutil::env().await;
        let admin = env.admin().await;
        let (me, _) = env.sign_in(&admin, "Admin browser").await;
        let amy = env.user("amy", true).await;
        let ben = env.user("ben", true).await;
        let _ = env.sign_in(&amy, "Browser").await;
        let _ = crate::twofactor::tests::set_up_for(&env, &ben).await;
        let _ = env.sign_in(&ben, "Browser").await;
        let req = serde_json::from_value(json!({ "require_two_factor": true })).unwrap();
        let _ = crate::admin::update_settings(State(env.st.clone()), auth::Admin(me), Json(req)).await.unwrap();
        assert_eq!(count(&env, "sessions", &amy).await, 0, "set up at the next sign-in");
        assert_eq!(count(&env, "sessions", &ben).await, 1, "already signs in with a code");
        assert_eq!(count(&env, "sessions", &admin).await, 1, "the administrator's own browser is asked next time");
    }
}
