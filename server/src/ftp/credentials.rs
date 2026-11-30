//! Only a receive-folder row and its generation are carried across requests. Passwords never become file actors.

use crate::{
    auth::{self, User},
    error::{AppError, AppResult},
    tree::{Need, Node},
};
use serde::Serialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Debug, Clone)]
pub struct Credential {
    pub id: String,
    pub generation: i64,
    pub alive: Arc<AtomicBool>,
    pub transfer: Option<Arc<AtomicBool>>,
}

#[derive(Clone, Serialize, sqlx::FromRow)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Folder {
    pub id: String,
    pub node_id: String,
    pub creator_id: i64,
    pub name: String,
    pub username: String,
    #[serde(skip)]
    pub password_hash: String,
    #[serde(skip)]
    pub generation: i64,
    pub enabled: bool,
    pub allow_list: bool,
    pub allow_read: bool,
    /// An upload replaces a file of the same name (its earlier version kept); else it gets a number
    pub replace_existing: bool,
    pub expires_at: Option<i64>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

/// The folder `id`, when `user` may publish it as a receive folder (`crate::publish::publisher`)
pub async fn publisher(conn: &mut sqlx::SqliteConnection, user: &User, id: &str, managers: bool) -> AppResult<Node> {
    crate::publish::publisher(conn, user, id, crate::publish::Publication::FtpReceiveFolder, managers).await
}

pub async fn actor_in_transaction(conn: &mut sqlx::SqliteConnection, actor: &User, need: Need) -> AppResult<User> {
    let credential = actor.ftp_credential.as_ref().ok_or_else(AppError::unauthorized)?;
    if !credential.alive.load(Ordering::Acquire) || credential.transfer.as_ref().is_some_and(|t| !t.load(Ordering::Acquire)) {
        return Err(AppError::unauthorized());
    }
    let row: Folder = sqlx::query_as("SELECT * FROM ftp_receive_folders WHERE id=? AND generation=? AND enabled=1 AND (expires_at IS NULL OR expires_at>?)")
        .bind(&credential.id)
        .bind(credential.generation)
        .bind(crate::util::now())
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(AppError::unauthorized)?;
    if actor.id != row.creator_id || actor.protocol_root.as_deref() != Some(&row.node_id) {
        return Err(AppError::unauthorized());
    }
    let cfg = super::config::from_connection(conn).await?;
    if !cfg.enabled {
        return Err(AppError::forbidden("FTP access is disabled"));
    }
    let mut current = auth::current_user(conn, actor).await?;
    publisher(conn, &current, &row.node_id, cfg.managers_publish).await?;
    if matches!(need, Need::Delete | Need::Move | Need::Share) {
        return Err(AppError::forbidden("FTP receive folders only accept uploads"));
    }
    current.protocol_root = actor.protocol_root.clone();
    current.ftp_credential = actor.ftp_credential.clone();
    current.activity_source = Some(format!("FTP receive folder {}", row.name));
    Ok(current)
}

/// Tests: how many times each receive folder was checked (`access`), by its id
#[cfg(test)]
pub(crate) static CHECKS: crate::sync::Mutex<std::collections::BTreeMap<String, usize>> = crate::sync::Mutex::new(std::collections::BTreeMap::new());

pub async fn access(st: &crate::state::AppState, actor: &User, listing: bool, reading: bool) -> AppResult<User> {
    #[cfg(test)]
    if let Some(c) = &actor.ftp_credential {
        *CHECKS.lock().entry(c.id.clone()).or_default() += 1;
    }
    let mut conn = st.db.acquire().await?;
    let user = actor_in_transaction(&mut conn, actor, Need::Read).await?;
    let row: Folder = sqlx::query_as("SELECT * FROM ftp_receive_folders WHERE id=?")
        .bind(&actor.ftp_credential.as_ref().ok_or_else(AppError::unauthorized)?.id)
        .fetch_one(&mut *conn)
        .await?;
    if (listing && !row.allow_list) || (reading && !row.allow_read) {
        return Err(AppError::forbidden("This FTP receive folder is upload-only"));
    }
    Ok(user)
}
