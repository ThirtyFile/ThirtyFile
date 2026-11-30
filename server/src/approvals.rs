//! Approvals (#756): what an API token asks for that can't be undone waits for its owner. The token's permission is
//! checked, the request is kept exactly as sent, and the answer is 202 with the address of the approval. The owner is
//! notified, sees what will happen (full paths, how many items), and approves with their password (and two-factor
//! code), or refuses. The kept request then runs as the token, once: the token, its permissions and its folder are
//! checked again, and the items it names must be as they were when it asked, or it fails. The activity log names the
//! token and who approved. The program follows with `GET /api/approvals/{id}`, which gives the result once it ran.
//!
//! Approvals live in memory for ten minutes, at most five wait for one token, so nobody is worn into agreeing; there is
//! no way for a token to skip one.

use std::{collections::HashMap, net::SocketAddr};

use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{ConnectInfo, FromRequestParts, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{
    auth::{User, api_tokens::Approving, app_passwords::AllowAppPasswords},
    error::{AppError, AppResult},
    operations::{Matched, Operation},
    state::AppState,
    tree,
    util::{new_id, now},
};

/// How long an approval waits, and how long its result is kept afterwards
const EXPIRES: i64 = 600;
/// Approvals waiting for one token at the same time
const MAX_WAITING: usize = 5;
/// The largest request kept, and the largest answer kept for the program
const MAX_BODY: usize = 1 << 20;
const MAX_RESULT: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Stage {
    /// Waiting for the owner
    Waiting,
    /// Approved, running now
    Running,
    /// It ran: `result` is the operation's answer
    Done,
    /// It ran and failed, or couldn't run any more: `error` says why
    Failed,
    Refused,
    /// Nobody answered in time
    Expired,
}

/// An item the request names, as it was when the token asked
#[derive(Clone, PartialEq, Debug)]
struct Target {
    id: String,
    updated_at: i64,
    trashed_at: Option<i64>,
    parent_id: Option<String>,
    name: String,
}

#[derive(Clone)]
struct Approval {
    id: String,
    user_id: i64,
    token_id: String,
    token_name: String,
    operation: &'static Operation,
    method: String,
    /// The path and query asked for
    uri: String,
    content_type: Option<HeaderValue>,
    body: Vec<u8>,
    targets: Vec<Target>,
    subjects: Vec<Subject>,
    /// For emptying the trash: what was in it
    trash: Option<Vec<String>>,
    created_at: i64,
    stage: Stage,
    finished_at: Option<i64>,
    approved_by: Option<String>,
    result: Option<Value>,
    status: Option<u16>,
    error: Option<String>,
}

/// Approvals, by id (a part of `AppState`)
#[derive(Default)]
pub struct Memory {
    approvals: crate::sync::Mutex<HashMap<String, Approval>>,
}

/// Marks what nobody answered in time, and forgets what ended long enough ago
fn tidy(approvals: &mut HashMap<String, Approval>) {
    let ts = now();
    for a in approvals.values_mut() {
        if a.stage == Stage::Waiting && ts - a.created_at > EXPIRES {
            (a.stage, a.finished_at) = (Stage::Expired, Some(a.created_at + EXPIRES));
        }
    }
    approvals.retain(|_, a| a.finished_at.is_none_or(|f| ts - f <= EXPIRES));
}

/// The ids a request names: path parameters and body fields called `id`, `ids` or ending in `_id`
fn named_ids(operation: &Operation, path: &str, body: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    let template = operation.path.trim_start_matches('/').split('/');
    for (part, actual) in template.zip(path.trim_start_matches("/api").trim_start_matches('/').split('/')) {
        if part.starts_with('{') && (part == "{id}" || part.ends_with("_id}")) {
            ids.push(percent_encoding::percent_decode_str(actual).decode_utf8_lossy().into_owned());
        }
    }
    if let Value::Object(fields) = body {
        for (name, value) in fields {
            if name == "id" || name == "ids" || name.ends_with("_id") || name.ends_with("_ids") {
                match value {
                    Value::String(id) => ids.push(id.clone()),
                    Value::Array(list) => ids.extend(list.iter().filter_map(Value::as_str).map(str::to_string)),
                    _ => {}
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// Something of the Control panel a request names (#758): an account, a group, a space, a storage location, a webhook, a
/// backup or a replica policy, by its name when the token asked. Shown to the owner, and compared before it runs
#[derive(Clone, PartialEq, Serialize, Debug)]
pub struct Subject {
    /// account, group, space, storage, webhook, backup or replica
    kind: &'static str,
    id: String,
    name: String,
}

/// How a kind of subject is named
fn named_by(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "account" => "SELECT username FROM users WHERE id = ?",
        "group" => "SELECT name FROM groups WHERE id = ?",
        "space" => "SELECT name FROM drives WHERE id = ?",
        "storage" => "SELECT name FROM storage_locations WHERE id = ?",
        "webhook" => "SELECT url FROM file_webhooks WHERE id = ?",
        "backup" => "SELECT name FROM backup_sets WHERE id = ?",
        "replica" => "SELECT name FROM replica_policies WHERE id = ?",
        _ => return None,
    })
}

/// The subjects an operation of the Control panel names: the `{id}` of its path, by what the operation works on, and the
/// body's fields that name accounts, spaces and storage locations
fn subject_ids(operation: &Operation, path: &str, body: &Value) -> Vec<(&'static str, String)> {
    if !operation.permission.admin() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let id = operation.id;
    let of_path = match id.split('.').next().unwrap_or_default() {
        "users" => Some("account"),
        "groups" => Some("group"),
        "spaces" => Some("space"),
        "storage" => Some("storage"),
        "webhooks" => Some("webhook"),
        "backups" if id.starts_with("backups.policies.") || id.starts_with("backups.sets.") => Some("backup"),
        "replicas" if !id.starts_with("replicas.jobs.") => Some("replica"),
        _ => None,
    };
    if let Some(kind) = of_path {
        let template = operation.path.trim_start_matches('/').split('/');
        for (part, actual) in template.zip(path.trim_start_matches("/api").trim_start_matches('/').split('/')) {
            if part == "{id}" {
                out.push((kind, percent_encoding::percent_decode_str(actual).decode_utf8_lossy().into_owned()));
            }
        }
    }
    if let Value::Object(fields) = body {
        for (name, value) in fields {
            let kind = match name.as_str() {
                "user_id" | "members" => "account",
                "drive_id" | "drive_ids" | "target_drive" | "drives" | "spaces" => "space",
                "location_id" | "location" | "personal_location" | "source" | "dest" | "target" => "storage",
                _ => continue,
            };
            let ids: Vec<String> = match value {
                Value::Array(list) => list.iter().map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).collect(),
                Value::String(one) => vec![one.clone()],
                Value::Number(n) => vec![n.to_string()],
                _ => continue,
            };
            out.extend(ids.into_iter().map(|id| (kind, id)));
        }
    }
    out.sort();
    out.dedup();
    out
}

async fn subjects(conn: &mut sqlx::SqliteConnection, ids: &[(&'static str, String)]) -> AppResult<Vec<Subject>> {
    let mut out = Vec::new();
    for (kind, id) in ids {
        let Some(sql) = named_by(kind) else { continue };
        if let Some((name,)) = sqlx::query_as::<_, (String,)>(sql).bind(id).fetch_optional(&mut *conn).await? {
            out.push(Subject { kind, id: id.clone(), name });
        }
    }
    Ok(out)
}

async fn targets(conn: &mut sqlx::SqliteConnection, ids: &[String]) -> AppResult<Vec<Target>> {
    let mut out = Vec::new();
    for id in ids {
        if let Some(n) = tree::get_node(conn, id).await? {
            out.push(Target { id: n.id, updated_at: n.updated_at, trashed_at: n.trashed_at, parent_id: n.parent_id, name: n.name });
        }
    }
    Ok(out)
}

/// What the registry's middleware does with an operation of the approval level asked for with an API token: checks the
/// token as for running it, keeps the request, tells the owner, and answers 202
pub async fn capture(st: &AppState, operation: &'static Operation, req: Request) -> Response {
    match keep(st, operation, req).await {
        Ok(res) => res,
        Err(e) => e.into_response(),
    }
}

async fn keep(st: &AppState, operation: &'static Operation, req: Request) -> AppResult<Response> {
    let (mut parts, body) = req.into_parts();
    parts.extensions.insert(Approving::Capture);
    parts.extensions.insert(AllowAppPasswords);
    parts.extensions.insert(Matched(operation));
    let user = User::from_request_parts(&mut parts, st).await?;
    let token = user.api_token.clone().ok_or_else(AppError::unauthorized)?;
    let body = to_bytes(body, MAX_BODY).await.map_err(|_| AppError::bad_request("The request is too large to wait for an approval"))?.to_vec();
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    // (the registry's middleware refused these already: what is kept is never one of them)
    if let Some(refused) = crate::operations::browser_only_field(operation, &parsed) {
        return Err(refused);
    }
    // (as asked for: inside the API's router the path has lost its /api)
    let original = parts.extensions.get::<axum::extract::OriginalUri>().map(|o| o.0.clone()).unwrap_or_else(|| parts.uri.clone());
    let uri = original.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| original.path().to_string());
    let mut conn = st.db.acquire().await?;
    let mut ids = named_ids(operation, original.path(), &parsed);
    // A share link and an access entry are named by their own ids: what counts is the item they are on
    let behind = match operation.id {
        "shares.update" | "shares.delete" => Some("SELECT node_id FROM shares WHERE id = ?"),
        "access.delete" => Some("SELECT node_id FROM grants WHERE id = ?"),
        _ => None,
    };
    if let Some(sql) = behind {
        let mut items = Vec::new();
        for id in &ids {
            if let Some((node,)) = sqlx::query_as::<_, (String,)>(sql).bind(id).fetch_optional(&mut *conn).await? {
                items.push(node);
            }
        }
        ids.extend(items);
    }
    let targets = targets(&mut conn, &ids).await?;
    // A token limited to a folder asks only about what is in it (#752): anything else isn't there for it
    if token.folder.is_some() {
        let named_nodes = targets.len();
        for t in &targets {
            let node = tree::get_node(&mut conn, &t.id).await?.ok_or_else(|| AppError::not_found("Item not found"))?;
            tree::token_folder_allows(&mut conn, &user, &node, tree::Need::Read).await?;
        }
        if named_nodes == 0 && !ids.is_empty() {
            return Err(AppError::not_found("Item not found"));
        }
    }
    let trash = if operation.id == "trash.empty" { Some(crate::nodes::emptying(&mut conn, &user).await?) } else { None };
    let subjects = subjects(&mut conn, &subject_ids(operation, original.path(), &parsed)).await?;
    drop(conn);
    let token_name = user.activity_source.clone().unwrap_or_default().trim_start_matches("API token ").to_string();
    let approval = Approval {
        id: new_id(),
        user_id: user.id,
        token_id: token.id.clone(),
        token_name: token_name.clone(),
        operation,
        method: parts.method.to_string(),
        uri,
        content_type: parts.headers.get(header::CONTENT_TYPE).cloned(),
        body,
        targets,
        subjects,
        trash,
        created_at: now(),
        stage: Stage::Waiting,
        finished_at: None,
        approved_by: None,
        result: None,
        status: None,
        error: None,
    };
    {
        let mut approvals = st.part::<Memory>().approvals.lock();
        tidy(&mut approvals);
        if approvals.values().filter(|a| a.token_id == token.id && a.stage == Stage::Waiting).count() >= MAX_WAITING {
            return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, "Five approvals of this API token are waiting already: answer them first")
                .with_code("too_many_approvals"));
        }
        approvals.insert(approval.id.clone(), approval.clone());
    }
    // The owner is told, in the app and by email
    let notice = crate::notify::Notice {
        kind: "approval",
        node_id: None,
        data: json!({ "id": approval.id, "name": token_name, "operation": operation.id, "summary": operation.summary }),
    };
    let emails = {
        let _w = st.write_lock.lock().await;
        crate::notify::add(&mut *st.db.acquire().await?, &[user.id], &notice).await?
    };
    crate::notify::send_later(st, emails);
    let url = format!("/approvals/{}", approval.id);
    let mut res = (StatusCode::ACCEPTED, Json(json!({ "approval": info(&approval) }))).into_response();
    if let Ok(v) = HeaderValue::from_str(&url) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    Ok(res)
}

/// An approval as the program and the page see it
#[derive(Serialize, Debug)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ApprovalInfo {
    id: String,
    /// The page where the owner answers, below the server's address
    url: String,
    stage: Stage,
    /// The operation's id (`trash.delete`) and what it does
    operation: String,
    summary: String,
    created_at: i64,
    expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    approved_by: Option<String>,
    /// Once it ran: the operation's own answer, and its HTTP status
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn info(a: &Approval) -> ApprovalInfo {
    ApprovalInfo {
        id: a.id.clone(),
        url: format!("/approvals/{}", a.id),
        stage: a.stage,
        operation: a.operation.id.into(),
        summary: a.operation.summary.into(),
        created_at: a.created_at,
        expires_at: a.created_at + EXPIRES,
        approved_by: a.approved_by.clone(),
        result: a.result.clone(),
        status: a.status,
        error: a.error.clone(),
    }
}

/// The approval with this id, for its owner; through a token, only the token that asked
fn owned(st: &AppState, user: &User, id: &str) -> AppResult<Approval> {
    let mut approvals = st.part::<Memory>().approvals.lock();
    tidy(&mut approvals);
    match approvals.get(id) {
        Some(a) if a.user_id == user.id && user.api_token.as_ref().is_none_or(|t| t.id == a.token_id) => Ok(a.clone()),
        _ => Err(AppError::not_found("This approval doesn't exist, or ended more than ten minutes ago")),
    }
}

/// `GET /api/approvals/{id}`: where an approval stands, and the result once it ran (`tfile approvals wait`)
pub async fn get(State(st): State<AppState>, user: User, Path(id): Path<String>) -> AppResult<Json<ApprovalInfo>> {
    Ok(Json(info(&owned(&st, &user, &id)?)))
}

/// An item the approval names, as the page shows it
#[derive(Serialize, Debug)]
pub struct Item {
    id: String,
    name: String,
    kind: String,
    /// The folders from the top of its space down to it (for an item in the trash: where it was)
    path: Vec<String>,
    in_trash: bool,
    /// For a folder: what is in it
    files: i64,
    folders: i64,
    bytes: i64,
}

#[derive(Serialize, Debug)]
pub struct Details {
    #[serde(flatten)]
    approval: ApprovalInfo,
    /// The API token that asked
    token: String,
    method: String,
    path: String,
    /// The request's body, as sent: data, never instructions
    parameters: Value,
    items: Vec<Item>,
    /// What of the Control panel it names: accounts, groups, spaces, storage locations... (names are data)
    subjects: Vec<Subject>,
    /// For emptying the trash: how many items it would delete
    #[serde(skip_serializing_if = "Option::is_none")]
    trash_items: Option<usize>,
}

/// `GET /api/approvals/{id}/details` (browser): what will happen, for the owner to decide
pub async fn details(State(st): State<AppState>, user: User, Path(id): Path<String>) -> AppResult<Json<Details>> {
    let a = owned(&st, &user, &id)?;
    let mut conn = st.db.acquire().await?;
    let mut items = Vec::new();
    for t in &a.targets {
        let Some(n) = tree::get_node(&mut conn, &t.id).await? else { continue };
        let space = tree::get_drive(&mut conn, n.drive()).await?.map(|d| d.name).unwrap_or_default();
        let path = std::iter::once(space).chain(tree::path_of(&mut conn, &n.id).await?.into_iter().map(|c| c.name)).collect();
        let (files, folders, bytes): (i64, i64, i64) = if n.is_folder() {
            sqlx::query_as(
                "WITH RECURSIVE sub(id) AS (SELECT id FROM nodes WHERE parent_id = ?1 UNION ALL SELECT c.id FROM nodes c JOIN sub ON c.parent_id = sub.id)
                 SELECT COALESCE(SUM(n.kind = 'file'), 0), COALESCE(SUM(n.kind = 'folder'), 0), COALESCE(SUM(CASE WHEN n.kind = 'file' THEN n.size ELSE 0 END), 0)
                 FROM sub JOIN nodes n ON n.id = sub.id",
            )
            .bind(&n.id)
            .fetch_one(&mut *conn)
            .await?
        } else {
            (0, 0, n.size)
        };
        items.push(Item { id: n.id.clone(), name: n.name.clone(), kind: n.kind.clone(), path, in_trash: n.trashed_at.is_some(), files, folders, bytes });
    }
    let path = a.uri.split('?').next().unwrap_or_default().to_string();
    Ok(Json(Details {
        token: a.token_name.clone(),
        method: a.method.clone(),
        path,
        parameters: serde_json::from_slice(&a.body).unwrap_or(Value::Null),
        items,
        subjects: a.subjects.clone(),
        trash_items: a.trash.as_ref().map(Vec::len),
        approval: info(&a),
    }))
}

#[derive(Deserialize)]
pub struct ApproveReq {
    /// The account's password (accounts that have one), and a two-factor code when it has two-factor sign-in
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    code: Option<String>,
}

/// Moves a waiting approval on, once: false when it isn't waiting any more
fn take(st: &AppState, id: &str, stage: Stage, by: Option<&str>) -> bool {
    let mut approvals = st.part::<Memory>().approvals.lock();
    tidy(&mut approvals);
    match approvals.get_mut(id) {
        Some(a) if a.stage == Stage::Waiting => {
            a.stage = stage;
            a.approved_by = by.map(str::to_string);
            if stage != Stage::Running {
                a.finished_at = Some(now());
            }
            true
        }
        _ => false,
    }
}

fn finish(st: &AppState, id: &str, stage: Stage, status: Option<u16>, result: Option<Value>, error: Option<String>) {
    if let Some(a) = st.part::<Memory>().approvals.lock().get_mut(id) {
        (a.stage, a.status, a.result, a.error, a.finished_at) = (stage, status, result, error, Some(now()));
    }
}

fn not_waiting() -> AppError {
    AppError::conflict("This approval was answered already, or it expired").with_code("approval_answered")
}

/// `POST /api/approvals/{id}/approve` (browser): the owner agrees, with their password; the kept request runs now
pub async fn approve(
    State(st): State<AppState>,
    user: User,
    Path(id): Path<String>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<ApproveReq>,
) -> AppResult<Json<ApprovalInfo>> {
    let a = owned(&st, &user, &id)?;
    if user.api_token.is_some() {
        return Err(AppError::forbidden("An API token can't approve"));
    }
    crate::tokens::confirm_identity(&st, &user, req.password, req.code.as_deref(), "Sign out and sign in again, then approve within 10 minutes").await?;
    if !take(&st, &id, Stage::Running, Some(&user.username)) {
        return Err(not_waiting());
    }
    // The items must be as they were when it was asked for: what was approved is what runs
    let changed = {
        let mut conn = st.db.acquire().await?;
        let now_targets = targets(&mut conn, &a.targets.iter().map(|t| t.id.clone()).collect::<Vec<_>>()).await?;
        let trash_now = match &a.trash {
            Some(_) => Some(crate::nodes::emptying(&mut conn, &user).await?),
            None => None,
        };
        let ids: Vec<(&'static str, String)> = a.subjects.iter().map(|s| (s.kind, s.id.clone())).collect();
        now_targets != a.targets || trash_now != a.trash || subjects(&mut conn, &ids).await? != a.subjects
    };
    if changed {
        let message = "Something it names changed after it was asked for: it didn't run. Ask again.".to_string();
        finish(&st, &id, Stage::Failed, None, None, Some(message));
        return Ok(Json(info(&owned(&st, &user, &id)?)));
    }
    let mut run = axum::http::Request::builder().method(a.method.as_str()).uri(&a.uri);
    if let Some(kind) = &a.content_type {
        run = run.header(header::CONTENT_TYPE, kind);
    }
    let run = run
        .extension(Approving::Run { token: a.token_id.clone(), approved_by: user.username.clone() })
        .extension(ConnectInfo(addr))
        .body(Body::from(a.body.clone()))
        .map_err(AppError::internal)?;
    let res = crate::app::routes::router(st.clone()).oneshot(run).await.map_err(AppError::internal)?;
    let status = res.status();
    let bytes = to_bytes(res.into_body(), MAX_RESULT).await.unwrap_or_default();
    let result: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    if status.is_success() {
        finish(&st, &id, Stage::Done, Some(status.as_u16()), Some(result), None);
    } else {
        let error = result["error"].as_str().map(str::to_string).unwrap_or_else(|| status.to_string());
        finish(&st, &id, Stage::Failed, Some(status.as_u16()), Some(result), Some(error));
    }
    Ok(Json(info(&owned(&st, &user, &id)?)))
}

/// `POST /api/approvals/{id}/refuse` (browser): nothing runs
pub async fn refuse(State(st): State<AppState>, user: User, Path(id): Path<String>, _headers: HeaderMap) -> AppResult<Json<ApprovalInfo>> {
    owned(&st, &user, &id)?;
    if user.api_token.is_some() {
        return Err(AppError::forbidden("An API token can't refuse"));
    }
    if !take(&st, &id, Stage::Refused, None) {
        return Err(not_waiting());
    }
    Ok(Json(info(&owned(&st, &user, &id)?)))
}

#[cfg(test)]
mod tests;
