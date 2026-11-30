//! Signing a request in with an API token (api_tokens.rs: making and listing them). An API token works on the API's
//! registered operations only (operations/), and only on those its permissions cover: never on WebDAV or SFTP, which
//! take app passwords. What it may do is never more than the account may do at that moment.

use std::net::SocketAddr;

use axum::{
    extract::ConnectInfo,
    http::{StatusCode, request::Parts},
};

use crate::{
    auth::{self, User, client_ip, limit_key_ip},
    error::{AppError, AppResult},
    logs,
    operations::{Level, Matched, Permission},
    state::AppState,
    util::{now, sha256_hex},
};

/// A token is `tft_<id>_<secret>` (api_tokens.rs)
pub const PREFIX: &str = "tft_";
pub const ID_LEN: usize = 12;

/// What the API token a request signed in with allows
#[derive(Debug, Clone)]
pub struct ApiToken {
    /// Its public id (`tft_<id>_…`)
    pub id: String,
    pub permissions: Vec<Permission>,
    /// The folder it is limited to: nothing outside it can be reached, by id, by path or in a list (#752)
    pub folder: Option<String>,
}

impl ApiToken {
    pub fn permits(&self, needed: Permission) -> bool {
        needed == Permission::Any || self.permissions.contains(&needed)
    }
}

/// Operations a token limited to a folder can't call: they change the whole account (tags and smart folders hold items
/// from everywhere), or tell about all of it or act on all of it (emptying the trash)
const ACCOUNT_WIDE: &[&str] = &[
    "tags.create",
    "tags.update",
    "tags.delete",
    "smart-folders.create",
    "smart-folders.update",
    "smart-folders.delete",
    "trash.empty-preview",
    "trash.empty",
    // the activity of whole spaces, and published folders (S3 buckets, FTP receive folders) across the account
    "activity.list",
    "activity.export",
    "shares.access-log.list",
    "buckets.list",
    "buckets.update",
    "buckets.delete",
    "buckets.keys.revoke",
    "buckets.keys.delete",
    "ftp-folders.list",
    "ftp-folders.update",
    "ftp-folders.delete",
];

/// The refusal of what a token limited to a folder can't reach or change
pub fn outside_folder() -> AppError {
    AppError::forbidden("This API token is limited to a folder: it can't do this").with_code("token_folder")
}

/// The refusal of something the token's permissions don't cover
pub fn lacks(needed: Permission) -> AppError {
    AppError::forbidden(format!("This API token needs the permission {}", needed.name())).with_code("token_permission")
}

#[derive(sqlx::FromRow)]
struct Row {
    user_id: i64,
    username: String,
    name: String,
    token_hash: String,
    permissions: String,
    folder_id: Option<String>,
    expires_at: i64,
    last_used_at: Option<i64>,
    disabled: bool,
}

/// How a request of an operation of the approval level is handled (approvals.rs)
#[derive(Clone, Debug)]
pub enum Approving {
    /// It is kept for the token's owner to approve: the token is checked, but the operation doesn't run
    Capture,
    /// The owner approved: the kept request runs, signed in as the token (its secret isn't kept), once
    Run {
        /// The token's public id
        token: String,
        /// Who approved, for the activity log
        approved_by: String,
    },
}

/// Looks the token up by its public id
async fn find(st: &AppState, token: &str) -> AppResult<Option<(String, Row)>> {
    let Some((id, _)) = token.strip_prefix(PREFIX).and_then(|t| t.split_once('_')) else { return Ok(None) };
    find_id(st, id).await
}

async fn find_id(st: &AppState, id: &str) -> AppResult<Option<(String, Row)>> {
    if id.len() != ID_LEN || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Ok(None);
    }
    let row: Option<Row> = sqlx::query_as(
        "SELECT t.user_id, u.username, t.name, t.token_hash, t.permissions, t.folder_id, t.expires_at, t.last_used_at, u.disabled
         FROM api_tokens t JOIN users u ON u.id = t.user_id WHERE t.id = ?",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?;
    Ok(row.map(|r| (id.to_string(), r)))
}

/// Signs a request in with an API token (called by the `User` extractor on registered operations)
pub async fn authenticate(parts: &Parts, st: &AppState, token: &str) -> AppResult<User> {
    use subtle::ConstantTimeEq;
    // Only a registered operation says what it needs: anywhere else the token signs nothing in
    let Some(Matched(operation)) = parts.extensions.get::<Matched>().copied() else { return Err(AppError::unauthorized()) };
    let ip = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| client_ip(st, c.0, &parts.headers)).unwrap_or_default();
    // Guessing is limited like signing in: failures per address, the same window and limit as wrong passwords
    let key = format!("ip:{}", limit_key_ip(&ip));
    if auth::attempts_exhausted(st, &key, auth::IP_FAIL_LIMIT) {
        return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, "Too many failed sign-in attempts. Try again in 15 minutes."));
    }
    let found = find(st, token).await?;
    let valid = |r: &Row| {
        let hash = sha256_hex(token.as_bytes());
        let same: bool = hash.len() == r.token_hash.len() && hash.as_bytes().ct_eq(r.token_hash.as_bytes()).into();
        same && r.expires_at > now() && !r.disabled
    };
    let (id, row) = match found {
        Some((id, row)) if valid(&row) => (id, row),
        owner => {
            auth::begin_attempt(st, &key, auth::IP_FAIL_LIMIT);
            let locked = auth::attempts_exhausted(st, &key, auth::IP_FAIL_LIMIT);
            // A known token with a wrong secret (or an expired one) is recorded in its owner's sign-in log
            let user_id = owner.as_ref().map(|(_, r)| r.user_id);
            let name = owner.map(|(_, r)| r.username).unwrap_or_default();
            logs::record_login_via(st, user_id, &name, "api_token_failed", "api_token", &ip, &parts.headers);
            if locked {
                logs::record_login_via(st, user_id, &name, "locked", "api_token", &ip, &parts.headers);
            }
            return Err(AppError::new(StatusCode::UNAUTHORIZED, "Wrong or expired API token"));
        }
    };
    if row.last_used_at.is_none_or(|t| now() - t >= auth::SESSION_TOUCH) {
        touch(st.clone(), id.clone(), ip);
    }
    // What can't be undone waits for a person to approve it (approvals.rs): only a request being kept for that passes here
    if operation.level == Level::Approval && !matches!(parts.extensions.get::<Approving>(), Some(Approving::Capture)) {
        return Err(AppError::forbidden("An API token can't do this: do it in the browser").with_code("approval_required"));
    }
    signed_in(st, operation, id, row, None).await
}

/// Signs in the request its owner approved (approvals.rs): the token is looked up by its id, and must still work
pub async fn authenticate_approved(parts: &Parts, st: &AppState, token: &str, approved_by: &str) -> AppResult<User> {
    let Some(Matched(operation)) = parts.extensions.get::<Matched>().copied() else { return Err(AppError::unauthorized()) };
    let Some((id, row)) = find_id(st, token).await?.filter(|(_, r)| r.expires_at > now() && !r.disabled) else {
        return Err(AppError::new(StatusCode::UNAUTHORIZED, "The API token was removed or has expired meanwhile"));
    };
    signed_in(st, operation, id, row, Some(approved_by)).await
}

/// The account a valid token signs in, after the checks of what it may do
async fn signed_in(st: &AppState, operation: &crate::operations::Operation, id: String, row: Row, approved_by: Option<&str>) -> AppResult<User> {
    let allowed = ApiToken { id: id.clone(), permissions: row.permissions.split_whitespace().filter_map(Permission::parse).collect(), folder: row.folder_id };
    if !allowed.permits(operation.permission) {
        return Err(lacks(operation.permission));
    }
    // (administration reaches the whole server: a token for it is never limited to a folder, api_tokens.rs)
    if allowed.folder.is_some() && (ACCOUNT_WIDE.contains(&operation.id) || operation.permission.admin()) {
        return Err(outside_folder());
    }
    let mut conn = st.db.acquire().await?;
    let mut user = auth::user_by_id(st, &mut conn, row.user_id).await?.ok_or_else(AppError::unauthorized)?;
    // A token for administration stops, for everything, once the account is no longer an administrator (#751)
    if allowed.permissions.iter().any(|p| p.admin()) && !user.is_admin() {
        return Err(AppError::new(StatusCode::UNAUTHORIZED, "The account of this API token is no longer an administrator").with_code("token_not_admin"));
    }
    // The folder has to be one the account can still open: deleted, in the trash, or out of its reach, the token stops
    if let Some(folder) = &allowed.folder {
        let open = crate::tree::folder_for(&mut conn, &user, folder, crate::tree::Need::Read).await;
        if open.is_err() {
            return Err(AppError::new(StatusCode::UNAUTHORIZED, "The folder this API token is limited to is gone, or the account can no longer open it")
                .with_code("token_folder_gone"));
        }
    }
    // Sharing only with a permission for it (and never more than the account may)
    user.can_share &= allowed.permits(Permission::SharesManage) || allowed.permits(Permission::AccessManage);
    user.api_token = Some(allowed);
    // Named in the activity log, so what a program did can be told from what the person did
    user.activity_source = Some(match approved_by {
        Some(person) => format!("API token {}, approved by {person}", row.name),
        None => format!("API token {}", row.name),
    });
    Ok(user)
}

/// Records that a token was used (in the background, at most every few minutes)
fn touch(st: AppState, id: String, ip: String) {
    tokio::spawn(async move {
        let _w = st.write_lock.lock().await;
        let res = sqlx::query("UPDATE api_tokens SET last_used_at = ?, last_ip = ? WHERE id = ?").bind(now()).bind(ip).bind(&id).execute(&st.db).await;
        if let Err(e) = res {
            tracing::debug!("Couldn't record the use of an API token: {e}");
        }
    });
}
