//! API tokens: credentials people create under "My account › API tokens" for programs and agents that call the API.
//!
//! Each has permissions of its own (read files; also change them; also move them to the trash and restore them) and
//! always ends. Only its SHA-256 is stored, and it is shown once when created. It is sent as
//! `Authorization: Bearer <token>`. Unlike an app password (tokens.rs) it signs in nothing but the API's registered
//! operations. Making one takes a browser session: a token never creates tokens. Signing a request in with one is in
//! auth/api_tokens.rs.

use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};

use crate::{
    auth::{
        User,
        api_tokens::{ID_LEN, PREFIX},
        client_ip,
    },
    error::{AppError, AppResult},
    logs,
    operations::Permission,
    state::AppState,
    tokens::confirm_identity,
    util::{now, random_token, sha256_hex},
};

const SECRET_LEN: usize = 40;
/// API tokens one person may have
pub const MAX_PER_USER: i64 = 50;
const DEFAULT_DAYS: i64 = 30;
const MAX_DAYS: i64 = 365;
/// The longest a token with a permission for administration lasts (#751)
pub const MAX_ADMIN_DAYS: i64 = 90;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ApiTokenInfo {
    id: String,
    name: String,
    #[serde(serialize_with = "as_list")]
    permissions: String,
    created_at: i64,
    expires_at: i64,
    last_used_at: Option<i64>,
    last_ip: String,
    /// The folder it is limited to (#752); None for the whole account
    folder_id: Option<String>,
    /// That folder's path as the account names it (`["My files", "Reports"]`); empty when it is gone or out of reach
    #[sqlx(skip)]
    folder_path: Vec<String>,
}

/// Permissions are stored in one text, separated by spaces, and answered as a list
pub fn as_list<S: Serializer>(permissions: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(permissions.split_whitespace())
}

const COLS: &str = "id, name, permissions, created_at, expires_at, last_used_at, last_ip, folder_id";

/// Fills in where the folders of tokens limited to one are
async fn with_paths(st: &AppState, user: &User, mut tokens: Vec<ApiTokenInfo>) -> AppResult<Vec<ApiTokenInfo>> {
    let mut conn = st.db.acquire().await?;
    for token in &mut tokens {
        let Some(folder) = &token.folder_id else { continue };
        if let Ok(node) = crate::tree::folder_for(&mut conn, user, folder, crate::tree::Need::Read).await {
            token.folder_path = crate::paths::location_of(&mut conn, user, &node).await?.unwrap_or_default();
        }
    }
    Ok(tokens)
}

pub async fn list(State(st): State<AppState>, user: User) -> AppResult<Json<Vec<ApiTokenInfo>>> {
    let sql = format!("SELECT {COLS} FROM api_tokens WHERE user_id = ? ORDER BY created_at DESC, id");
    let tokens = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).bind(user.id).fetch_all(&st.db).await?;
    Ok(Json(with_paths(&st, &user, tokens).await?))
}

#[derive(Deserialize)]
pub struct CreateReq {
    pub(crate) name: String,
    /// `files.read`, and with it `files.write`, and with that `files.trash`
    pub(crate) permissions: Vec<String>,
    /// Days until it stops working (30 when left out)
    #[serde(default)]
    pub(crate) expires_days: Option<i64>,
    /// A folder it is limited to: it reaches nothing outside it (the whole account when left out)
    #[serde(default)]
    pub(crate) folder_id: Option<String>,
    /// The account's current password (accounts that have one)
    #[serde(default)]
    pub(crate) password: Option<String>,
    /// A two-factor code, when the account has two-factor sign-in
    #[serde(default)]
    pub(crate) code: Option<String>,
}

/// The permissions asked for, as they are stored (in a fixed order): each comes with what it builds on, as restoring
/// from the trash changes files, changing them needs seeing them, and sharing needs seeing what is shared
fn permissions(asked: &[String]) -> AppResult<Vec<Permission>> {
    let refused = || {
        AppError::bad_request(
            "Choose what the API token may do: read files, also change them, also move them to the trash, or also delete for good; whether it sees or manages sharing; and whether it reads or changes the Control panel",
        )
    };
    let mut chosen = Vec::new();
    for name in asked {
        let permission = Permission::parse(name).ok_or_else(refused)?;
        if !chosen.contains(&permission) {
            chosen.push(permission);
        }
    }
    if chosen.is_empty() || chosen.iter().any(|p| p.needs().is_some_and(|needed| !chosen.contains(&needed))) {
        return Err(refused());
    }
    Ok(Permission::ALL.into_iter().filter(|p| chosen.contains(p)).collect())
}

/// Creates an API token; the token is in the response and can't be shown again
pub async fn create(
    State(st): State<AppState>,
    user: User,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<CreateReq>,
) -> AppResult<Json<Value>> {
    let ip = client_ip(&st, addr, &headers);
    Ok(Json(make(&st, &user, req, &ip, &headers).await?))
}

/// Makes an API token after checking who asks (here, or approving a sign-in from a command line, device_login.rs):
/// `{ token, api_token }`, the token shown this once
pub async fn make(st: &AppState, user: &User, req: CreateReq, ip: &str, headers: &HeaderMap) -> AppResult<Value> {
    let (st, user) = (st.clone(), user.clone());
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
        return Err(AppError::bad_request("Give the API token a name of at most 60 characters"));
    }
    let permissions = permissions(&req.permissions)?;
    let days = req.expires_days.unwrap_or(DEFAULT_DAYS);
    if !(1..=MAX_DAYS).contains(&days) {
        return Err(AppError::bad_request("An API token can be valid for 1 to 365 days"));
    }
    // Administration (#751): only for an administrator's tokens, briefly, and over the whole server, never one folder
    if permissions.iter().any(|p| p.admin()) {
        if !user.is_admin() {
            return Err(AppError::forbidden("Only administrators can give an API token permissions for administration").with_code("token_admin_only"));
        }
        if days > MAX_ADMIN_DAYS {
            return Err(AppError::bad_request("An API token with permissions for administration can be valid for 1 to 90 days"));
        }
        if req.folder_id.is_some() {
            return Err(AppError::bad_request("An API token with permissions for administration can't be limited to a folder"));
        }
    }
    let permissions = permissions.iter().map(|p| p.name()).collect::<Vec<_>>().join(" ");
    if let Some(folder) = &req.folder_id {
        crate::tree::folder_for(&mut *st.db.acquire().await?, &user, folder, crate::tree::Need::Read).await?;
    }
    confirm_identity(&st, &user, req.password, req.code.as_deref(), "Sign out and sign in again, then create the API token within 10 minutes").await?;
    let id = random_token(ID_LEN);
    let token = format!("{PREFIX}{id}_{}", random_token(SECRET_LEN));
    let ts = now();
    {
        let _w = st.write_lock.lock().await;
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM api_tokens WHERE user_id = ?").bind(user.id).fetch_one(&st.db).await?;
        if count >= MAX_PER_USER {
            return Err(AppError::bad_request("You can have at most 50 API tokens. Remove one you no longer use first."));
        }
        sqlx::query("INSERT INTO api_tokens (id, user_id, name, token_hash, permissions, created_at, expires_at, folder_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(&id)
            .bind(user.id)
            .bind(name)
            .bind(sha256_hex(token.as_bytes()))
            .bind(&permissions)
            .bind(ts)
            .bind(ts + days * 86400)
            .bind(&req.folder_id)
            .execute(&st.db)
            .await?;
    }
    logs::record_login_via(&st, Some(user.id), &user.username, "api_token_created", "api_token", ip, headers);
    // Told in the app and by email, as for an app password, so one someone else made doesn't go unnoticed
    let notice = crate::notify::Notice { kind: "app_password", node_id: None, data: json!({ "name": name, "api_token": true, "ip": ip }) };
    let emails = {
        let _w = st.write_lock.lock().await;
        crate::notify::add(&mut *st.db.acquire().await?, &[user.id], &notice).await?
    };
    crate::notify::send_later(&st, emails);
    let sql = format!("SELECT {COLS} FROM api_tokens WHERE id = ?");
    let row: ApiTokenInfo = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).bind(&id).fetch_one(&st.db).await?;
    let row = with_paths(&st, &user, vec![row]).await?.remove(0);
    Ok(json!({ "token": token, "api_token": row }))
}

/// `DELETE /api/auth/token`: the API token the request signs in with stops working (`tfile auth logout`)
pub async fn revoke_own(State(st): State<AppState>, user: User, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> AppResult<Json<Value>> {
    let Some(token) = &user.api_token else { return Err(AppError::bad_request("This request isn't signed in with an API token")) };
    {
        let _w = st.write_lock.lock().await;
        sqlx::query("DELETE FROM api_tokens WHERE id = ? AND user_id = ?").bind(&token.id).bind(user.id).execute(&st.db).await?;
    }
    logs::record_login_via(&st, Some(user.id), &user.username, "api_token_revoked", "api_token", &client_ip(&st, addr, &headers), &headers);
    Ok(Json(json!({ "ok": true })))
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
        sqlx::query("DELETE FROM api_tokens WHERE id = ? AND user_id = ?").bind(&id).bind(user.id).execute(&st.db).await?.rows_affected()
    };
    if removed == 0 {
        return Err(AppError::not_found("API token not found"));
    }
    logs::record_login_via(&st, Some(user.id), &user.username, "api_token_revoked", "api_token", &client_ip(&st, addr, &headers), &headers);
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod admin_change_tests;
#[cfg(test)]
mod admin_tests;
#[cfg(test)]
mod folder_tests;
#[cfg(test)]
mod tests;
