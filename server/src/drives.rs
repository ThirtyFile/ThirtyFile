//! Spaces, members and folder sharing (grants), groups, activity log.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqliteConnection;

use crate::{
    auth::{Admin, User},
    db::{add_grant, create_drive},
    error::{AppError, AppResult},
    logs,
    state::AppState,
    tree::{self, DRIVE_COLS, Drive, Node, PrincipalType, Role},
    util::{now, validate_name},
};

// ───────────── Spaces ─────────────

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct DriveInfo {
    id: String,
    name: String,
    kind: tree::SpaceKind,
    root_id: String,
    role: Option<Role>,
    used_bytes: i64,
    /// Hidden folders are omitted from this person's usage total.
    partial_usage: bool,
    quota_bytes: i64,
    owner_name: String,
    member_count: i64,
    disabled: bool,
    /// The storage location the space is on: where its files go (content store), or whose folder holds its folder
    /// (folder spaces). None for a folder space showing a folder an administrator chose.
    location_id: Option<String>,
    location_name: String,
    /// Reason the storage location is offline (e.g. S3 disconnected); browsing works, but opening, downloading and uploading don't
    offline: Option<String>,
    /// In the content store, or a folder on the server
    mode: tree::SpaceMode,
    /// Browse, download and share only
    read_only: bool,
    /// Who may make share links of its items
    link_makers: tree::LinkMakers,
    /// Days after their last change before its files can be deleted for good (0 = no period)
    retention_days: i64,
    /// Folder spaces, for administrators: the folder, when it was last scanned, and what the scan found
    #[serde(skip_serializing_if = "Option::is_none")]
    source_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_scan_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scan_report: Option<Value>,
    /// Folder spaces, for administrators: the scan running now
    #[serde(skip_serializing_if = "Option::is_none")]
    scanning: Option<crate::folders::ScanProgress>,
    /// Folder spaces, for administrators: whether external changes use watching or refresh-on-open, and the actual
    /// scheduled scan interval (zero means no scheduled scans).
    #[serde(skip_serializing_if = "Option::is_none")]
    folder_changes: Option<crate::folders::FolderChanges>,
    /// Single-user mode: the space is a file system mounted in another space's folder, shown there (not in the lists)
    #[serde(skip_serializing_if = "Option::is_none")]
    mounted_in: Option<crate::single_user::mounts::MountedIn>,
    /// Single-user mode: the space shows a folder links lead to (THIRTYFILE_LINK_TARGETS), reached through them (not
    /// in the lists)
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    linked: bool,
}

async fn drive_info(st: &AppState, conn: &mut SqliteConnection, d: Drive, role: Option<Role>, user: &User) -> AppResult<DriveInfo> {
    Ok(drive_infos(st, conn, vec![(d, role)], None, user).await?.pop().expect("one space in, one out"))
}

/// What the space cards show, for many spaces in one query (the lists don't run a query per space). With
/// `scan_details` (the administrator asking), folder spaces also report their folder and last scan; of someone else's
/// personal space only what the scan did, not its folder or the names of what it skipped. `admin`: the person asking is
/// an administrator, who is told why a storage location is offline.
async fn drive_infos(
    st: &AppState,
    conn: &mut SqliteConnection,
    drives: Vec<(Drive, Option<Role>)>,
    scan_details: Option<i64>,
    user: &User,
) -> AppResult<Vec<DriveInfo>> {
    let admin = user.is_admin();
    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        location_id: Option<String>,
        location_name: String,
        quota_bytes: i64,
        owner_name: String,
        member_count: i64,
        last_scan_at: Option<i64>,
        scan_report: Option<String>,
        restricted: bool,
        retention_days: i64,
    }
    let ids = serde_json::to_string(&drives.iter().map(|(d, _)| d.id.as_str()).collect::<Vec<_>>()).unwrap();
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT d.id, d.location_id, COALESCE(l.name, '') AS location_name,
                CASE WHEN d.kind = 'personal' THEN COALESCE(u.quota_bytes, 0) ELSE d.quota_bytes END AS quota_bytes,
                COALESCE(u.username, '') AS owner_name, COALESCE(g.n, 0) AS member_count, d.last_scan_at, d.scan_report,
                EXISTS(SELECT 1 FROM nodes n WHERE n.drive_id = d.id AND n.restricted = 1) AS restricted, d.retention_days
         FROM drives d
         LEFT JOIN storage_locations l ON l.id = d.location_id
         LEFT JOIN users u ON u.id = d.owner_id
         LEFT JOIN (SELECT node_id, COUNT(*) AS n FROM grants GROUP BY node_id) g ON g.node_id = d.root_id
         WHERE d.id IN (SELECT value FROM json_each(?1))",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    let mut rows: HashMap<String, Row> = rows.into_iter().map(|r| (r.id.clone(), r)).collect();
    let mut out = Vec::with_capacity(drives.len());
    for (d, role) in drives {
        let r = rows.remove(&d.id).ok_or_else(|| AppError::not_found("Space not found"))?;
        // A folder space on a location (the built-in one, or a Local folder location) is offline with it: its
        // disk may not be mounted. A folder an administrator chose is on no location.
        let offline = r.location_id.as_deref().and_then(|location| st.location_offline_for(location, admin));
        let details = scan_details.is_some() && d.is_folder();
        let private = d.kind == tree::SpaceKind::Personal && d.owner_id != scan_details;
        let partial_usage = r.restricted && !admin && role != Some(Role::Owner);
        // What the user sees of it: the space's size less what restricted folders hide (asked each time the list is
        // polled, so the files are never added up)
        let used_bytes = if partial_usage { (d.used_bytes - tree::hidden_bytes(conn, user, &d.id).await?).max(0) } else { d.used_bytes };
        let mounted_in = crate::single_user::mounts::mounted_in(st, conn, &d).await?;
        let linked = crate::single_user::links::is_linked(st, &d);
        out.push(DriveInfo {
            mode: d.mode,
            read_only: d.read_only,
            link_makers: d.link_makers,
            retention_days: r.retention_days,
            source_path: d.source_path.clone().filter(|_| details && !private),
            last_scan_at: r.last_scan_at.filter(|_| details),
            scan_report: r.scan_report.filter(|_| details).and_then(|r| serde_json::from_str(&r).ok()).map(|r| crate::folders::report_for(r, private)),
            scanning: if details { crate::folders::progress(st, &d.id) } else { None },
            folder_changes: details.then(|| crate::folders::changes(st, &d.id)),
            mounted_in,
            linked,
            used_bytes,
            partial_usage,
            id: d.id,
            name: d.name,
            kind: d.kind,
            root_id: d.root_id,
            role,
            quota_bytes: r.quota_bytes,
            owner_name: r.owner_name,
            member_count: r.member_count,
            disabled: d.disabled,
            location_id: r.location_id,
            location_name: r.location_name,
            offline,
        });
    }
    Ok(out)
}

/// Spaces I can access
pub async fn list(State(st): State<AppState>, user: User) -> AppResult<Json<Vec<DriveInfo>>> {
    // A token limited to a folder has no space to open: only its folder (auth.me says which)
    if user.api_token.as_ref().is_some_and(|t| t.folder.is_some()) {
        return Ok(Json(Vec::new()));
    }
    let mut c = st.db.acquire().await?;
    let drives = tree::user_drives(&mut c, &user).await?.into_iter().map(|(d, role)| (d, Some(role))).collect();
    Ok(Json(drive_infos(&st, &mut c, drives, None, &user).await?))
}

fn can_create_drive(st: &AppState, user: &User) -> bool {
    !user.guest && (user.is_admin() || st.system.read().allow_user_drives)
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct CreateDriveReq {
    name: String,
    #[serde(default)]
    quota_bytes: i64,
    /// Administrators: show this folder on the server as the space (a folder space) instead of storing files
    #[serde(default)]
    source_path: Option<String>,
    /// Folder spaces: browse, download and share only
    #[serde(default)]
    read_only: bool,
    /// Administrators: the storage location of the new space; None = the default location
    #[serde(default)]
    location_id: Option<String>,
}

/// Team spaces a standard user may create
const MAX_OWN_SPACES: i64 = 20;

pub async fn create(State(st): State<AppState>, user: User, Json(req): Json<CreateDriveReq>) -> AppResult<Json<DriveInfo>> {
    if !can_create_drive(&st, &user) {
        return Err(AppError::forbidden("Only administrators can create spaces"));
    }
    let name = validate_name(&req.name)?;
    let source = match req.source_path.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(_) if !user.is_admin() => return Err(AppError::forbidden("Only administrators can show a folder on the server as a space")),
        Some(p) => {
            let p = crate::folders::check_source(&st, p)?;
            let (taken,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM drives WHERE source_path = ?").bind(&p).fetch_one(&st.db).await?;
            if taken > 0 {
                return Err(AppError::conflict("Another space already shows this folder"));
            }
            crate::folders::check_new_source(&st, &p).await?;
            Some(p)
        }
        None => None,
    };
    let chosen = req.location_id.as_deref().map(str::trim).filter(|l| !l.is_empty());
    if chosen.is_some() && !user.is_admin() {
        return Err(AppError::forbidden("Only administrators can choose the storage location of a space"));
    }
    if chosen.is_some() && source.is_some() {
        return Err(AppError::bad_request("A space that shows a folder on the server isn't on a storage location"));
    }
    // A space created by a standard user gets that user's own quota (0 = unlimited only when the user is unlimited)
    // rather than being unlimited; administrators adjust it later. Each space has its own quota: whether users may
    // create spaces at all is the administrator's setting
    let quota = if user.is_admin() { req.quota_bytes.max(0) } else { user.quota_bytes.max(0) };
    if source.is_none() {
        // The disk of the location is asked before taking the write lock (space_folders.rs)
        let location = match chosen {
            Some(l) => l.to_string(),
            None => crate::locations::default_location(&mut *st.db.acquire().await?).await?,
        };
        crate::space_folders::check(&st, &location).await;
    }
    let _w = st.write_lock.lock().await;
    let mut tx = crate::db::begin_write(&st.db).await?;
    let user = crate::auth::current_user(&mut tx, &user).await?;
    if !can_create_drive(&st, &user) {
        return Err(AppError::forbidden("Guests can't create spaces"));
    }
    if !user.is_admin() && (source.is_some() || chosen.is_some()) {
        return Err(AppError::forbidden("Only administrators can choose the storage location of a space"));
    }
    let quota = if user.is_admin() { quota } else { user.quota_bytes.max(0) };
    if !user.is_admin() {
        // Each space brings its own quota, so the number a user can create is limited
        let (own,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM drives WHERE kind = 'team' AND owner_id = ?").bind(user.id).fetch_one(&mut *tx).await?;
        if own >= MAX_OWN_SPACES {
            return Err(AppError::bad_request("You can create at most 20 spaces. Ask an administrator for more."));
        }
    }
    // On the chosen location, else the default one, for good: changing the default later doesn't move it
    let location = match chosen {
        Some(l) => {
            crate::db::check_location(&mut tx, l).await?;
            l.to_string()
        }
        None => crate::locations::default_location(&mut tx).await?,
    };
    let (drive_id, root_id) = create_drive(&mut tx, &name, "team", user.id, quota, &location).await?;
    add_grant(&mut tx, &root_id, "user", user.id, "owner", Some(user.id), None).await?;
    // A folder chosen by the administrator (on no location), else a new folder in the storage location's folder when
    // the location is on this server (space_folders.rs); S3, SFTP and FTP keep the content store
    let folder_space = match &source {
        Some(source) => {
            // Before the folder is set up, which asks less of one that is only read
            sqlx::query("UPDATE drives SET read_only = ? WHERE id = ?").bind(req.read_only).bind(&drive_id).execute(&mut *tx).await?;
            crate::folders::set_up(&mut tx, &drive_id, &root_id, source, None).await?;
            true
        }
        None => crate::space_folders::make_folder_space(&mut tx, st.space_folders.as_deref(), &drive_id).await?.is_some(),
    };
    let root = tree::get_node(&mut tx, &root_id).await?.unwrap();
    logs::record_activity(&mut tx, &user, Some(&root), "drive_create", source.as_deref().unwrap_or_default()).await?;
    let drive = tree::get_drive(&mut tx, &drive_id).await?.unwrap();
    let info = drive_info(&st, &mut tx, drive, Some(Role::Owner), &user).await?;
    tx.commit().await?;
    drop(_w);
    if source.is_some() {
        // Index the folder right away (in the background: a large folder takes a while)
        crate::folders::scan_later(&st, &drive_id);
    }
    if folder_space {
        crate::folders::spaces_changed(&st);
    }
    Ok(Json(info))
}

/// Scans a folder space now (Control panel › Spaces › Check for changes). A large folder takes a while: the scan runs
/// as a job (jobs.rs), whose result is the scan's report
pub async fn scan(State(st): State<AppState>, Admin(user): Admin, Path(id): Path<String>) -> AppResult<Json<crate::jobs::Job>> {
    let drive = tree::get_drive(&mut *st.db.acquire().await?, &id).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
    let private = drive.kind == tree::SpaceKind::Personal && drive.owner_id != Some(user.id);
    let job = crate::jobs::run(&st.clone(), &user, "scan", crate::jobs::Limit::Changes, crate::jobs::wait(), move |t| async move {
        let scan = crate::folders::scan(&st, &id);
        tokio::pin!(scan);
        let report = loop {
            tokio::select! {
                r = &mut scan => break r?,
                // The scan's own progress: what was found while reading, then the changes made to the index
                _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {
                    if let Some(p) = crate::folders::progress(&st, &id) {
                        t.set(p.done as u64, p.total as u64);
                    }
                }
            }
        };
        let report = crate::folders::report_for(serde_json::to_value(&report).map_err(AppError::internal)?, private);
        Ok(crate::jobs::Outcome { result: Some(report), ..Default::default() })
    })
    .await?;
    Ok(Json(job))
}

/// Space management rights: manager or above; administrators can manage all non-personal spaces
pub async fn manageable_drive(conn: &mut SqliteConnection, user: &User, id: &str) -> AppResult<(Drive, Option<Role>)> {
    let current = crate::auth::current_user(conn, user).await?;
    let user = &current;
    let drive = tree::get_drive(conn, id).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
    let root = tree::get_node(conn, &drive.root_id).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
    let role = tree::role_on(conn, user, &root).await?;
    let admin_override = user.is_admin() && drive.kind != tree::SpaceKind::Personal;
    if !(admin_override || role.is_some_and(|r| r >= Role::Manager)) {
        return Err(AppError::forbidden("You don't have permission to manage this space"));
    }
    Ok((drive, role))
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct UpdateDriveReq {
    name: Option<String>,
    quota_bytes: Option<i64>,
    /// Folder spaces, administrators: browse, download and share only
    read_only: Option<bool>,
    /// Who may make share links of its items (managers who may share, and administrators)
    link_makers: Option<tree::LinkMakers>,
    /// Administrators: days after their last change before its files can be deleted for good (0 = no period)
    retention_days: Option<i64>,
}

pub async fn update(State(st): State<AppState>, user: User, Path(id): Path<String>, Json(req): Json<UpdateDriveReq>) -> AppResult<Json<DriveInfo>> {
    let _w = st.write_lock.lock().await;
    let mut tx = crate::db::begin_write(&st.db).await?;
    let (drive, role) = if user.is_admin() {
        // Administrators can change the quota of any space (including personal spaces) without gaining access to its content
        let d = tree::get_drive(&mut tx, &id).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
        let root = tree::get_node(&mut tx, &d.root_id).await?.unwrap();
        let r = tree::role_on(&mut tx, &user, &root).await?;
        (d, r)
    } else {
        manageable_drive(&mut tx, &user, &id).await?
    };
    if let Some(name) = &req.name {
        if drive.kind == tree::SpaceKind::Personal {
            return Err(AppError::bad_request("Personal spaces can't be renamed"));
        }
        let name = validate_name(name)?;
        sqlx::query("UPDATE drives SET name = ? WHERE id = ?").bind(&name).bind(&drive.id).execute(&mut *tx).await?;
    }
    if let Some(q) = req.quota_bytes {
        if !user.is_admin() {
            return Err(AppError::forbidden("Only administrators can change quotas"));
        }
        if drive.kind == tree::SpaceKind::Personal {
            sqlx::query("UPDATE users SET quota_bytes = ? WHERE id = ?").bind(q.max(0)).bind(drive.owner_id).execute(&mut *tx).await?;
        } else {
            sqlx::query("UPDATE drives SET quota_bytes = ? WHERE id = ?").bind(q.max(0)).bind(&drive.id).execute(&mut *tx).await?;
        }
    }
    if let Some(read_only) = req.read_only {
        if !user.is_admin() {
            return Err(AppError::forbidden("Only administrators can make a space read-only"));
        }
        // A folder space moved into the content store stays read-only until it is opened up again
        if read_only && !drive.is_folder() {
            return Err(AppError::bad_request("Only spaces that show a folder on the server can be read-only"));
        }
        // A space to be changed again must be able to keep its own files where the server is set to keep them
        if !read_only && drive.read_only {
            crate::folders::state::allow_changes(&mut tx, &drive.id).await?;
        }
        sqlx::query("UPDATE drives SET read_only = ? WHERE id = ?").bind(read_only).bind(&drive.id).execute(&mut *tx).await?;
    }
    let mut detail = "";
    let mut retention_detail = String::new();
    if let Some(days) = req.retention_days {
        // Anyone who could shorten it could delete what it keeps
        if !user.is_admin() {
            return Err(AppError::forbidden("Only administrators can set a retention period"));
        }
        if !(0..=MAX_RETENTION_DAYS).contains(&days) {
            return Err(AppError::bad_request(format!("A retention period is from 0 to {MAX_RETENTION_DAYS} days")));
        }
        let (was,): (i64,) = sqlx::query_as("SELECT retention_days FROM drives WHERE id = ?").bind(&drive.id).fetch_one(&mut *tx).await?;
        if was != days {
            sqlx::query("UPDATE drives SET retention_days = ? WHERE id = ?").bind(days).bind(&drive.id).execute(&mut *tx).await?;
            retention_detail = if days == 0 { "retention period removed".to_string() } else { format!("retention period {days} days (it was {was})") };
        }
    }
    if let Some(makers) = req.link_makers.filter(|m| *m != drive.link_makers) {
        may_choose_link_makers(&user, &drive, role)?;
        sqlx::query("UPDATE drives SET link_makers = ? WHERE id = ?").bind(makers).bind(&drive.id).execute(&mut *tx).await?;
        detail = match makers {
            tree::LinkMakers::Editors => "share links can be made by editors, managers and owners",
            tree::LinkMakers::Managers => "share links can be made by managers and owners",
            tree::LinkMakers::Nobody => "share links can't be made",
        };
    }
    let root = tree::get_node(&mut tx, &drive.root_id).await?.unwrap();
    let detail = if retention_detail.is_empty() { detail.to_string() } else { retention_detail };
    logs::record_activity(&mut tx, &user, Some(&root), "drive_update", &detail).await?;
    let drive = tree::get_drive(&mut tx, &drive.id).await?.unwrap();
    let info = drive_info(&st, &mut tx, drive, role, &user).await?;
    tx.commit().await?;
    crate::folders::spaces_changed(&st);
    Ok(Json(info))
}

/// Who may choose whom a space lets make share links: its managers whose account may share, and administrators (as
/// for managing its members, `can_manage_node`). Never for a personal space, whose owner alone decides.
fn may_choose_link_makers(user: &User, drive: &Drive, role: Option<Role>) -> AppResult<()> {
    if drive.kind == tree::SpaceKind::Personal {
        return Err(AppError::bad_request("A personal space's owner always decides what is shared from it"));
    }
    let manages = user.is_admin() || (role.is_some_and(|r| r >= Role::Manager) && user.can_share);
    if !manages {
        return Err(AppError::forbidden("Only the space's managers can choose who makes share links"));
    }
    Ok(())
}

/// The share links that work now and would stop for each choice of who may make them: made by editors (they'd stop
/// with `managers`), and all of them (with `nobody`). Shown before the choice is saved.
pub async fn links_stopping(State(st): State<AppState>, user: User, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let mut c = st.db.acquire().await?;
    let drive = tree::get_drive(&mut c, &id).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
    let root = tree::get_node(&mut c, &drive.root_id).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
    let role = tree::role_on(&mut c, &user, &root).await?;
    if role.is_none() && !user.is_admin() {
        return Err(AppError::not_found("Space not found"));
    }
    may_choose_link_makers(&user, &drive, role)?;
    let links: Vec<(i64, String)> = sqlx::query_as(
        "SELECT s.owner_id, s.node_id FROM shares s JOIN nodes n ON n.id = s.node_id
         WHERE n.drive_id = ? AND n.trashed_at IS NULL AND (s.expires_at IS NULL OR s.expires_at > ?)
           AND (s.max_downloads IS NULL OR s.downloads < s.max_downloads)",
    )
    .bind(&drive.id)
    .bind(now())
    .fetch_all(&mut *c)
    .await?;
    let (mut managers, mut nobody) = (0, 0);
    for (owner, node) in links {
        let Some(owner) = crate::auth::user_by_id(&st, &mut c, owner).await? else { continue };
        let Some(node) = tree::get_node(&mut c, &node).await? else { continue };
        let Some(role) = tree::role_on(&mut c, &owner, &node).await? else { continue };
        if tree::may_link(&owner, role, &drive).is_err() {
            continue;
        }
        nobody += 1;
        if !tree::LinkMakers::Managers.allow(role) {
            managers += 1;
        }
    }
    Ok(Json(json!({ "managers": managers, "nobody": nobody })))
}

/// The longest retention period of a space: a hundred years
pub const MAX_RETENTION_DAYS: i64 = 36_500;

/// The refusal to delete a space that has something a hold or a retention period keeps
pub const SPACE_KEPT: &str =
    "This space has items kept by a legal hold or a retention period, so it can't be deleted. Release the hold, or wait until the period has passed.";

/// Permanently deletes a team space (owner or administrator)
pub async fn delete(State(st): State<AppState>, user: User, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let _w = st.write_lock.lock().await;
    let mut tx = crate::db::begin_write(&st.db).await?;
    let (drive, role) = manageable_drive(&mut tx, &user, &id).await?;
    if drive.kind != tree::SpaceKind::Team {
        return Err(AppError::bad_request("Only team spaces can be deleted"));
    }
    if !(user.is_admin() || role == Some(Role::Owner)) {
        return Err(AppError::forbidden("Only the space owner or an administrator can delete a space"));
    }
    // Deleting the space deletes everything in it: an owner whose account may not delete files can't
    if !user.is_admin() && !user.can_delete {
        return Err(AppError::forbidden("You don't have permission to delete here"));
    }
    crate::moves::refuse_busy(&mut tx, &drive.id).await?;
    // Deleting the space deletes everything in it, for good
    if tree::kept::space_has_kept(&mut tx, &drive.id).await? {
        return Err(tree::kept::refusal(SPACE_KEPT));
    }
    // The space disappears now; its files are deleted in the background, a batch at a time. A folder space's folder
    // stays on the disk with everything in it (space_folders.rs): only ThirtyFile's index of it is deleted
    sqlx::query("DELETE FROM drives WHERE id = ?").bind(&drive.id).execute(&mut *tx).await?;
    let detail = match drive.source_path.as_deref().filter(|_| drive.is_folder()) {
        Some(path) => format!("{} (its folder on the server is kept: {path})", drive.name),
        None => drive.name.clone(),
    };
    logs::record_activity(&mut tx, &user, None, "drive_delete", &detail).await?;
    tx.commit().await?;
    crate::folders::spaces_changed(&st);
    tree::purge_detached_later(&st);
    Ok(Json(json!({ "ok": true })))
}

/// Administrators: all spaces (without content)
pub async fn admin_list(State(st): State<AppState>, Admin(user): Admin) -> AppResult<Json<Vec<DriveInfo>>> {
    let mut c = st.db.acquire().await?;
    let sql = format!("SELECT {DRIVE_COLS} FROM drives d ORDER BY CASE d.kind WHEN 'company' THEN 0 WHEN 'team' THEN 1 ELSE 2 END, d.name");
    let drives: Vec<Drive> = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).fetch_all(&mut *c).await?;
    // The administrator's own role (same as role_on for each root: grants, and managing the company space)
    let roles: HashMap<String, Role> = tree::user_drives(&mut c, &user).await?.into_iter().map(|(d, r)| (d.id, r)).collect();
    let drives = drives.into_iter().map(|d| {
        let role = roles.get(&d.id).copied();
        (d, role)
    });
    Ok(Json(drive_infos(&st, &mut c, drives.collect(), Some(user.id), &user).await?))
}

// ───────────── Access (space members / folder sharing) ─────────────

#[derive(Serialize, sqlx::FromRow)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct GrantInfo {
    id: i64,
    node_id: String,
    principal_type: PrincipalType,
    principal_id: i64,
    principal_name: String,
    role: Role,
    guest: bool,
    expires_at: Option<i64>,
    granted_by_name: String,
    created_at: i64,
    /// Inherited from a parent folder (its name); null for direct grants
    #[sqlx(default)]
    inherited_from: Option<String>,
}

const GRANT_COLS: &str = "g.id, g.node_id, g.principal_type, g.principal_id,
    CASE g.principal_type
      WHEN 'everyone' THEN 'Everyone'
      WHEN 'user' THEN COALESCE((SELECT username FROM users WHERE id = g.principal_id), '(deleted)')
      ELSE COALESCE((SELECT name FROM groups WHERE id = g.principal_id), '(deleted)')
    END AS principal_name,
    g.role, (g.principal_type = 'user' AND EXISTS(SELECT 1 FROM users WHERE id = g.principal_id AND guest = 1)) OR (g.principal_type = 'group' AND EXISTS(SELECT 1 FROM group_members m JOIN users u ON u.id = m.user_id WHERE m.group_id = g.principal_id AND u.guest = 1)) AS guest,
    g.expires_at, COALESCE((SELECT username FROM users WHERE id = g.granted_by), '') AS granted_by_name, g.created_at";

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct AccessInfo {
    node: Node,
    drive: crate::nodes::DriveBrief,
    is_drive_root: bool,
    my_role: Option<Role>,
    can_manage: bool,
    share_own_groups: bool,
    guest_max_days: i64,
    can_restrict: bool,
    direct: Vec<GrantInfo>,
    inherited: Vec<GrantInfo>,
}

/// Whether the user can manage access to a node
/// Refuses when no owner other than the given principal would remain (owners whose access has expired don't count)
async fn require_other_owner(conn: &mut SqliteConnection, node_id: &str, principal_type: PrincipalType, principal_id: i64) -> AppResult<()> {
    let (others,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM grants WHERE node_id = ? AND role = 'owner' AND NOT (principal_type = ? AND principal_id = ?)
         AND (expires_at IS NULL OR expires_at > ?)",
    )
    .bind(node_id)
    .bind(principal_type)
    .bind(principal_id)
    .bind(now())
    .fetch_one(&mut *conn)
    .await?;
    if others == 0 {
        return Err(AppError::bad_request("A space must have at least one owner"));
    }
    Ok(())
}

/// Whether the user may give and take away access here: managers (and administrators, except in personal spaces)
/// whose account may share. Giving people access is sharing, like a share link; leaving is always possible.
async fn can_manage_node(conn: &mut SqliteConnection, user: &User, node: &Node, drive: &Drive) -> AppResult<(bool, Option<Role>)> {
    let current = crate::auth::current_user(conn, user).await?;
    let user = &current;
    let role = tree::role_on(conn, user, node).await?;
    let admin_override = user.is_admin() && drive.kind != tree::SpaceKind::Personal;
    let may_share = !user.guest && (user.can_share || user.is_admin());
    Ok(((admin_override || role.is_some_and(|r| r >= Role::Manager)) && may_share, role))
}

pub async fn access(State(st): State<AppState>, user: User, Path(id): Path<String>) -> AppResult<Json<AccessInfo>> {
    let mut c = st.db.acquire().await?;
    let id = tree::resolve_alias(&user, &id)?;
    let mut node = tree::get_node(&mut c, id).await?.filter(|n| n.trashed_at.is_none()).ok_or_else(|| AppError::not_found("Item not found"))?;
    tree::token_folder_allows(&mut c, &user, &node, tree::Need::Read).await?;
    let drive = tree::get_drive(&mut c, node.drive()).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
    let (can_manage, my_role) = can_manage_node(&mut c, &user, &node, &drive).await?;
    if my_role.is_none() && !can_manage {
        return Err(AppError::not_found("Item not found"));
    }
    let sql = format!("SELECT {GRANT_COLS} FROM grants g WHERE g.node_id = ? ORDER BY g.created_at");
    let direct: Vec<GrantInfo> = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).bind(&node.id).fetch_all(&mut *c).await?;
    // The grants of the folders above that reach it (its own are `direct`)
    let sql = format!(
        "WITH RECURSIVE {} SELECT {GRANT_COLS}, CASE WHEN up.parent_id IS NULL THEN ?2 ELSE up.name END AS inherited_from
         FROM grants g JOIN up ON g.node_id = up.id WHERE up.depth > 0 AND {} ORDER BY up.depth DESC, g.created_at",
        tree::walk_up("up", "?1"),
        tree::reaches("up")
    );
    let mut inherited: Vec<GrantInfo> = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).bind(&node.id).bind(&drive.name).fetch_all(&mut *c).await?;
    // Someone who only has the folder shared with them (not a member of the space) sees the grants from the shared
    // folder down, like the path they see: the folders above it and who else can access them are not theirs to know.
    // Managing the shared folder doesn't change that; administrators manage every space but personal ones.
    if !(user.is_admin() && drive.kind != tree::SpaceKind::Personal) {
        let member_of = tree::member_of(&mut c, &user).await?;
        if !member_of.iter().any(|d| d == node.drive()) {
            let shared = tree::shared_ids(&mut c, &user, &member_of).await?;
            let path = tree::path_of(&mut c, &node.id).await?;
            let visible: std::collections::HashSet<&str> = match tree::shared_start(&path, &shared) {
                Some(start) => path[start..].iter().map(|c| c.id.as_str()).collect(),
                None => Default::default(),
            };
            inherited.retain(|g| visible.contains(g.node_id.as_str()));
        }
    }
    // Nor the grants on a restricted folder above that the person can't see (they have access further down only):
    // neither its name nor who can reach it
    if !inherited.is_empty() {
        let ids = serde_json::to_string(&inherited.iter().map(|g| &g.node_id).collect::<Vec<_>>()).map_err(AppError::internal)?;
        let sql = format!("SELECT n.id FROM nodes n WHERE n.id IN (SELECT value FROM json_each(?1)) AND {}", tree::visible_sql(&user, "n.id"));
        let seen: std::collections::HashSet<String> =
            sqlx::query_as::<_, (String,)>(sqlx::AssertSqlSafe(sql.as_str())).bind(ids).fetch_all(&mut *c).await?.into_iter().map(|(id,)| id).collect();
        inherited.retain(|g| seen.contains(&g.node_id));
    }
    let is_drive_root = node.parent_id.is_none();
    let share_own_groups = crate::guests::own_groups(&mut c).await?;
    let guest_max_days = crate::guests::max_days(&mut c).await?;
    let can_restrict = node.is_folder() && !is_drive_root && tree::space_owner(&mut c, &user, &node).await?;
    if let Some(parent) = &node.parent_id {
        let sql = format!("SELECT {}", tree::visible_sql(&user, "?1"));
        let (visible,): (bool,) = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).bind(parent).fetch_one(&mut *c).await?;
        if !visible {
            node.parent_id = None;
        }
    }
    let mut drive = crate::nodes::DriveBrief::from(drive);
    // A token limited to a folder sees nothing above it: the folder stands in for the top of its space (#752)
    if let Some(folder) = user.api_token.as_ref().and_then(|t| t.folder.clone()) {
        if node.id == folder {
            node.parent_id = None;
        }
        drive.root_id = folder;
    }
    Ok(Json(AccessInfo { node, drive, is_drive_root, my_role, can_manage, can_restrict, share_own_groups, guest_max_days, direct, inherited }))
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct GrantReq {
    principal_type: String,
    #[serde(default)]
    principal_id: i64,
    role: String,
    expires_at: Option<i64>,
}

pub async fn grant(State(st): State<AppState>, user: User, Path(id): Path<String>, Json(req): Json<GrantReq>) -> AppResult<Json<Value>> {
    let role = Role::parse(&req.role).ok_or_else(|| AppError::bad_request("Invalid role"))?;
    let principal_type = PrincipalType::parse(&req.principal_type).ok_or_else(|| AppError::bad_request("Invalid user or group"))?;
    if matches!(req.expires_at, Some(t) if t <= now()) {
        return Err(AppError::bad_request("The expiration time must be in the future"));
    }
    let _w = st.write_lock.lock().await;
    let mut tx = crate::db::begin_write(&st.db).await?;
    let user = crate::auth::current_user(&mut tx, &user).await?;
    let id = tree::resolve_alias(&user, &id)?;
    let node = tree::get_node(&mut tx, id).await?.filter(|n| n.trashed_at.is_none()).ok_or_else(|| AppError::not_found("Item not found"))?;
    tree::token_folder_allows(&mut tx, &user, &node, tree::Need::Share).await?;
    let drive = tree::get_drive(&mut tx, node.drive()).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
    let (can_manage, my_role) = can_manage_node(&mut tx, &user, &node, &drive).await?;
    if !can_manage {
        return Err(AppError::forbidden("You don't have permission to manage access"));
    }
    let is_root = node.parent_id.is_none();
    if drive.kind == tree::SpaceKind::Personal && is_root {
        return Err(AppError::bad_request("A personal space can't be shared as a whole. Share a folder in it instead."));
    }
    if role == Role::Owner && !(is_root && drive.kind == tree::SpaceKind::Team) {
        return Err(AppError::bad_request("The \"Owner\" role can only be assigned on team spaces"));
    }
    // Can't grant a role higher than your own (except administrators managing company / team spaces)
    if !user.is_admin() && my_role.is_some_and(|r| role > r) {
        return Err(AppError::forbidden("You can't grant a role higher than your own"));
    }
    let principal_id = if principal_type == PrincipalType::Everyone { 0 } else { req.principal_id };
    let name = principal_name(&mut tx, principal_type, principal_id).await?.ok_or_else(|| AppError::bad_request("User or group not found"))?;
    let expires_at = crate::guests::validate_grant(&mut tx, &user, principal_type, principal_id, role, req.expires_at).await?;
    // Someone who manages this only until a given time can't give access that includes themselves beyond it
    if !user.is_admin()
        && let Some(until) = tree::manages_until(&mut tx, &user, &node).await?
        && expires_at.is_none_or(|t| t > until)
        && tree::grant_applies_to(&mut tx, &user, principal_type, principal_id).await?
    {
        return Err(AppError::forbidden("Your access here ends at a set time, so you can't give yourself access that lasts longer"));
    }
    // The grant replaced by this one: only someone with at least that role may change it, and an owner may only be
    // lowered or given an expiry while another owner remains
    let existing: Option<(Role,)> = sqlx::query_as("SELECT role FROM grants WHERE node_id = ? AND principal_type = ? AND principal_id = ?")
        .bind(&node.id)
        .bind(principal_type)
        .bind(principal_id)
        .fetch_optional(&mut *tx)
        .await?;
    let is_new = existing.is_none();
    if let Some((old,)) = existing {
        if !user.is_admin() && my_role.is_some_and(|r| old > r) {
            return Err(AppError::forbidden("You can't change the access of someone whose role is higher than yours"));
        }
        if old == Role::Owner && (role != Role::Owner || expires_at.is_some()) {
            require_other_owner(&mut tx, &node.id, principal_type, principal_id).await?;
        }
    }
    add_grant(&mut tx, &node.id, principal_type.as_str(), principal_id, role.as_str(), Some(user.id), expires_at).await?;
    // New access is announced to the people it is for; a changed role or expiry isn't
    let emails = if is_new {
        let (grant_id,): (i64,) = sqlx::query_as("SELECT id FROM grants WHERE node_id = ? AND principal_type = ? AND principal_id = ?")
            .bind(&node.id)
            .bind(principal_type)
            .bind(principal_id)
            .fetch_one(&mut *tx)
            .await?;
        crate::notify::shared(&mut tx, &user, &node, &drive, grant_id).await?
    } else {
        Vec::new()
    };
    logs::record_activity(&mut tx, &user, Some(&node), "grant", &format!("{name} → {}", role_label(role))).await?;
    tx.commit().await?;
    crate::notify::send_later(&st, emails);
    Ok(Json(json!({ "ok": true })))
}

pub async fn revoke(State(st): State<AppState>, user: User, Path(grant_id): Path<i64>) -> AppResult<Json<Value>> {
    let _w = st.write_lock.lock().await;
    let mut tx = crate::db::begin_write(&st.db).await?;
    let user = crate::auth::current_user(&mut tx, &user).await?;
    let (node_id, principal_type, principal_id, role): (String, PrincipalType, i64, Role) =
        sqlx::query_as("SELECT node_id, principal_type, principal_id, role FROM grants WHERE id = ?")
            .bind(grant_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| AppError::not_found("Access entry not found"))?;
    let node = tree::get_node(&mut tx, &node_id).await?.ok_or_else(|| AppError::not_found("Item not found"))?;
    tree::token_folder_allows(&mut tx, &user, &node, tree::Need::Share).await.map_err(|_| AppError::not_found("Access entry not found"))?;
    let drive = tree::get_drive(&mut tx, node.drive()).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
    // Users can leave items others shared with them
    let leaving = principal_type == PrincipalType::User && principal_id == user.id && role != Role::Owner;
    if !leaving {
        let (can_manage, my_role) = can_manage_node(&mut tx, &user, &node, &drive).await?;
        if !can_manage {
            return Err(AppError::forbidden("You don't have permission to manage access"));
        }
        if !user.is_admin() && my_role.is_some_and(|mine| role > mine) {
            return Err(AppError::forbidden("You can't change the access of someone whose role is higher than yours"));
        }
    }
    if drive.kind == tree::SpaceKind::Personal && node.parent_id.is_none() {
        return Err(AppError::bad_request("The owner of a personal space can't be removed"));
    }
    if role == Role::Owner {
        require_other_owner(&mut tx, &node_id, principal_type, principal_id).await?;
    }
    let name = principal_name(&mut tx, principal_type, principal_id).await?.unwrap_or_default();
    sqlx::query("DELETE FROM grants WHERE id = ?").bind(grant_id).execute(&mut *tx).await?;
    logs::record_activity(&mut tx, &user, Some(&node), "revoke", &name).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

async fn principal_name(conn: &mut SqliteConnection, kind: PrincipalType, id: i64) -> AppResult<Option<String>> {
    Ok(match kind {
        PrincipalType::User => sqlx::query_as::<_, (String,)>("SELECT username FROM users WHERE id = ?").bind(id).fetch_optional(conn).await?.map(|r| r.0),
        PrincipalType::Group => sqlx::query_as::<_, (String,)>("SELECT name FROM groups WHERE id = ?").bind(id).fetch_optional(conn).await?.map(|r| r.0),
        PrincipalType::Everyone => Some("Everyone".into()),
    })
}

fn role_label(r: Role) -> &'static str {
    match r {
        Role::Viewer => "Viewer",
        Role::Contributor => "Contributor",
        Role::Editor => "Editor",
        Role::Manager => "Manager",
        Role::Owner => "Owner",
    }
}

// ───────────── Directory (choosing who to grant access) ─────────────

#[derive(Serialize, sqlx::FromRow)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Principal {
    principal_type: PrincipalType,
    principal_id: i64,
    name: String,
    detail: String,
    guest: bool,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct DirectoryQuery {
    #[serde(default)]
    q: String,
}

pub async fn directory(State(st): State<AppState>, user: User, Query(q): Query<DirectoryQuery>) -> AppResult<Json<Vec<Principal>>> {
    let term = format!("%{}%", crate::util::like_escape(q.q.trim()));
    let mut conn = st.db.acquire().await?;
    let user = crate::auth::current_user(&mut conn, &user).await?;
    let restricted_sharing = !user.is_admin() && !user.guest && crate::guests::own_groups(&mut conn).await?;
    let (drives, folders) = tree::scope(&mut conn, &user).await?;
    let scope = format!("({}) AND {}", tree::scope_sql(3, 4), tree::visible_sql(&user, "n.id"));
    // Sharing needs the names; which accounts are administrators is for administrators to see
    let sql = format!(
        r"SELECT 'group' AS principal_type, p.id AS principal_id, p.name,
                (SELECT CASE COUNT(*) WHEN 1 THEN '1 member' ELSE COUNT(*) || ' members' END FROM group_members WHERE group_id = p.id) AS detail,
                EXISTS(SELECT 1 FROM group_members m JOIN users u ON u.id = m.user_id WHERE m.group_id = p.id AND u.guest = 1) AS guest
         FROM groups p WHERE p.name LIKE ?1 ESCAPE '\'
           AND (NOT ?6 OR EXISTS(SELECT 1 FROM group_members WHERE group_id = p.id AND user_id = ?7))
           AND (NOT ?5 OR EXISTS(SELECT 1 FROM grants a JOIN nodes n ON n.id = a.node_id WHERE a.principal_type = 'group' AND a.principal_id = p.id AND (a.expires_at IS NULL OR a.expires_at > ?8) AND n.trashed_at IS NULL AND {scope}))
         UNION ALL
         SELECT 'user', u.id, u.username, CASE WHEN u.guest THEN 'Guest' WHEN NOT ?2 THEN '' WHEN u.role = 'admin' THEN 'Administrator' ELSE 'User' END, u.guest
         FROM users u WHERE u.disabled = 0 AND u.username LIKE ?1 ESCAPE '\'
           AND (NOT ?6 OR EXISTS(SELECT 1 FROM group_members mine JOIN group_members other ON other.group_id = mine.group_id WHERE mine.user_id = ?7 AND other.user_id = u.id))
           AND (NOT ?5 OR EXISTS(SELECT 1 FROM grants a JOIN nodes n ON n.id = a.node_id WHERE (a.granted_by = u.id OR (a.principal_type = 'user' AND a.principal_id = u.id) OR (a.principal_type = 'group' AND EXISTS(SELECT 1 FROM group_members WHERE group_id = a.principal_id AND user_id = u.id))) AND (a.expires_at IS NULL OR a.expires_at > ?8) AND n.trashed_at IS NULL AND {scope}))
         ORDER BY 1 DESC, 3 LIMIT 30"
    );
    let rows: Vec<Principal> = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(term)
        .bind(user.is_admin())
        .bind(drives)
        .bind(folders)
        .bind(user.guest)
        .bind(restricted_sharing)
        .bind(user.id)
        .bind(now())
        .fetch_all(&mut *conn)
        .await?;
    Ok(Json(rows))
}

// ───────────── Groups (administrators) ─────────────

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct GroupInfo {
    id: i64,
    name: String,
    description: String,
    created_at: i64,
    /// `ldap`: its members who come from the directory follow it, and can't be changed here
    source: String,
    members: Vec<GroupMember>,
}

#[derive(Serialize, sqlx::FromRow)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct GroupMember {
    id: i64,
    username: String,
    guest: bool,
    /// Signs in through the directory: while the group is the directory's, the directory decides
    directory: bool,
}

pub async fn list_groups(State(st): State<AppState>, _: Admin) -> AppResult<Json<Vec<GroupInfo>>> {
    let groups: Vec<(i64, String, String, i64, String)> =
        sqlx::query_as("SELECT id, name, description, created_at, source FROM groups ORDER BY name").fetch_all(&st.db).await?;
    // Every group's members in one query
    let members: Vec<(i64, i64, String, bool, bool)> =
        sqlx::query_as("SELECT m.group_id, u.id, u.username, u.guest, u.source = 'ldap' FROM group_members m JOIN users u ON u.id = m.user_id ORDER BY u.username")
            .fetch_all(&st.db)
            .await?;
    let mut by_group: HashMap<i64, Vec<GroupMember>> = HashMap::new();
    for (group_id, id, username, guest, directory) in members {
        by_group.entry(group_id).or_default().push(GroupMember { id, username, guest, directory });
    }
    let out = groups
        .into_iter()
        .map(|(id, name, description, created_at, source)| GroupInfo {
            id,
            name,
            description,
            created_at,
            source,
            members: by_group.remove(&id).unwrap_or_default(),
        })
        .collect();
    Ok(Json(out))
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct GroupReq {
    name: Option<String>,
    description: Option<String>,
    members: Option<Vec<i64>>,
}

async fn set_members(conn: &mut SqliteConnection, group_id: i64, members: &[i64]) -> AppResult<()> {
    // A group that follows the directory: the people who sign in through it are the directory's to put in and take out
    let (source,): (String,) = sqlx::query_as("SELECT source FROM groups WHERE id = ?").bind(group_id).fetch_one(&mut *conn).await?;
    let members: Vec<i64> = if source == crate::directory::PROVIDER {
        sqlx::query_scalar(
            "SELECT value FROM json_each(?1) WHERE value NOT IN (SELECT id FROM users WHERE source = 'ldap')
             UNION SELECT user_id FROM group_members WHERE group_id = ?2 AND user_id IN (SELECT id FROM users WHERE source = 'ldap')",
        )
        .bind(serde_json::to_string(members).unwrap())
        .bind(group_id)
        .fetch_all(&mut *conn)
        .await?
    } else {
        members.to_vec()
    };
    let members = members.as_slice();
    for uid in members {
        crate::guests::validate_group_join(conn, *uid, group_id).await?;
    }
    sqlx::query("DELETE FROM group_members WHERE group_id = ?").bind(group_id).execute(&mut *conn).await?;
    for uid in members {
        sqlx::query("INSERT OR IGNORE INTO group_members (group_id, user_id) SELECT ?, id FROM users WHERE id = ?")
            .bind(group_id)
            .bind(uid)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

pub async fn create_group(State(st): State<AppState>, Admin(user): Admin, Json(req): Json<GroupReq>) -> AppResult<Json<Value>> {
    let name = validate_name(req.name.as_deref().unwrap_or_default())?;
    let _w = st.write_lock.lock().await;
    let mut tx = crate::db::begin_write(&st.db).await?;
    let user = crate::auth::require_admin(&mut tx, &user).await?;
    let id = crate::db::next_id(&mut tx, crate::db::Counted::Groups).await?;
    sqlx::query("INSERT INTO groups (id, name, description, created_at) VALUES (?, ?, ?, ?)")
        .bind(id)
        .bind(&name)
        .bind(req.description.unwrap_or_default())
        .bind(now())
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            if matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) { AppError::conflict("A group with this name already exists") } else { e.into() }
        })?;
    set_members(&mut tx, id, req.members.as_deref().unwrap_or_default()).await?;
    logs::record_activity(&mut tx, &user, None, "group_create", &name).await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": id })))
}

pub async fn update_group(State(st): State<AppState>, Admin(user): Admin, Path(id): Path<i64>, Json(req): Json<GroupReq>) -> AppResult<Json<Value>> {
    let _w = st.write_lock.lock().await;
    let mut tx = crate::db::begin_write(&st.db).await?;
    let user = crate::auth::require_admin(&mut tx, &user).await?;
    if let Some(name) = &req.name {
        let name = validate_name(name)?;
        sqlx::query("UPDATE groups SET name = ? WHERE id = ?").bind(&name).bind(id).execute(&mut *tx).await.map_err(|e| {
            if matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) { AppError::conflict("A group with this name already exists") } else { e.into() }
        })?;
    }
    if let Some(d) = &req.description {
        sqlx::query("UPDATE groups SET description = ? WHERE id = ?").bind(d).bind(id).execute(&mut *tx).await?;
    }
    if let Some(m) = &req.members {
        set_members(&mut tx, id, m).await?;
    }
    let name = principal_name(&mut tx, PrincipalType::Group, id).await?.unwrap_or_default();
    logs::record_activity(&mut tx, &user, None, "group_update", &name).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn delete_group(State(st): State<AppState>, Admin(user): Admin, Path(id): Path<i64>) -> AppResult<Json<Value>> {
    let _w = st.write_lock.lock().await;
    let mut tx = crate::db::begin_write(&st.db).await?;
    let user = crate::auth::require_admin(&mut tx, &user).await?;
    let name = principal_name(&mut tx, PrincipalType::Group, id).await?.unwrap_or_default();
    sqlx::query("DELETE FROM grants WHERE principal_type = 'group' AND principal_id = ?").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM groups WHERE id = ?").bind(id).execute(&mut *tx).await?;
    // Accounts created by single sign-on must no longer be added to it
    let mut sso = st.part::<crate::sso::Memory>().settings.read().clone();
    let changed = sso.forget_group(id);
    if changed {
        crate::sso::store(&mut tx, &sso).await?;
    }
    logs::record_activity(&mut tx, &user, None, "group_delete", &name).await?;
    tx.commit().await?;
    if changed {
        *st.part::<crate::sso::Memory>().settings.write() = sso;
    }
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[tokio::test]
    async fn folder_discovery_policy_is_reported_to_administrators_without_leaking_paths() {
        let env = testutil::folders_env().await;
        let admin = env.admin().await;
        let Json(spaces) = admin_list(State(env.st.clone()), Admin(admin.clone())).await.unwrap();
        let own = spaces.iter().find(|d| d.root_id == admin.root()).unwrap();
        let info = serde_json::to_value(own).unwrap();
        assert_eq!(info["folder_changes"], json!({ "watching": false, "scan_minutes": 15 }));
        env.st.system.write().scan_minutes = 0;
        let Json(spaces) = admin_list(State(env.st.clone()), Admin(admin.clone())).await.unwrap();
        assert_eq!(serde_json::to_value(&spaces[0]).unwrap()["folder_changes"]["scan_minutes"], 0);
        let Json(accessible) = list(State(env.st.clone()), admin).await.unwrap();
        assert!(accessible.iter().all(|d| serde_json::to_value(d).unwrap().get("folder_changes").is_none()));
    }

    #[tokio::test]
    async fn checking_a_folder_space_answers_with_its_report_or_runs_on_as_a_job() {
        let env = testutil::env().await;
        let admin = env.admin().await;
        let space = env.folder_space("Scans").await;
        testutil::write_old(&space.dir.join("a.txt"), b"a");
        let Json(job) = scan(State(env.st.clone()), Admin(admin.clone()), Path(space.drive.clone())).await.unwrap();
        assert_eq!((job.kind, job.state), ("scan", "done"));
        assert_eq!(job.result.unwrap()["added"], 1);
        // One that takes longer (it waits for the space's lock here) answers with the running job
        let _short = crate::jobs::short_wait();
        let held = crate::fsops::lock_space(&env.st, &space.drive).await;
        testutil::write_old(&space.dir.join("b.txt"), b"b");
        let Json(job) = scan(State(env.st.clone()), Admin(admin), Path(space.drive.clone())).await.unwrap();
        assert_eq!(job.state, "running");
        drop(held);
        let job = crate::jobs::wait_for(&env.st, &job.id).await;
        assert_eq!(job.result.unwrap()["added"], 1);
    }

    #[tokio::test]
    async fn checks_of_other_peoples_personal_folders_report_counts_but_no_names() {
        let env = testutil::folders_env().await;
        let admin = env.admin().await;
        let amy = env.user("amy", true).await;
        let theirs = env.drive_of(amy.root()).await;
        let own = env.drive_of(admin.root()).await;
        let report = json!({ "at": 1, "added": 2, "changed": 0, "moved": 0, "removed": 0, "skipped": ["Medical/test-result.pdf: a symbolic link"], "error": null });
        sqlx::query("UPDATE drives SET scan_report = ?, last_scan_at = 1 WHERE id IN (?, ?)")
            .bind(report.to_string())
            .bind(&theirs)
            .bind(&own)
            .execute(&env.st.db)
            .await
            .unwrap();
        let Json(spaces) = admin_list(State(env.st.clone()), Admin(admin.clone())).await.unwrap();
        let space = |id: &str| serde_json::to_value(spaces.iter().find(|s| s.id == id).unwrap()).unwrap();

        // Amy's: what the check did, and how many items it skipped, but not which, nor her folder on the server
        let amys = space(&theirs);
        assert!(amys.get("source_path").is_none(), "{amys}");
        assert_eq!((amys["scan_report"]["added"].as_i64(), amys["scan_report"]["skipped_count"].as_i64()), (Some(2), Some(1)));
        assert!(!amys.to_string().contains("Medical"), "{amys}");
        // The administrator's own: everything
        let mine = space(&own);
        assert!(mine["source_path"].is_string() && mine["scan_report"]["skipped"][0].as_str().unwrap().starts_with("Medical/"), "{mine}");
        // The list of a storage location's spaces doesn't say where amy's is kept either
        let Json(on_location) = crate::locations::spaces(State(env.st.clone()), Admin(admin.clone()), Path("local".into())).await.unwrap();
        let on_location = serde_json::to_value(&on_location).unwrap();
        let path_of = |owner: &str| on_location.as_array().unwrap().iter().find(|s| s["owner_name"] == owner).unwrap()["source_path"].clone();
        assert!(path_of("amy").is_null() && path_of("admin").is_string(), "{on_location}");

        // Checking amy's folder now answers the same way
        #[cfg(unix)]
        {
            let dir = std::path::PathBuf::from(amys_folder(&env, &theirs).await);
            std::fs::create_dir_all(dir.join("Medical")).unwrap();
            std::os::unix::fs::symlink("/etc/hostname", dir.join("Medical/test-result.pdf")).unwrap();
            let Json(job) = scan(State(env.st.clone()), Admin(admin.clone()), Path(theirs.clone())).await.unwrap();
            let result = job.result.unwrap();
            assert!(result["skipped_count"].as_u64() >= Some(1) && result["skipped"] == json!([]), "{result}");
            assert!(!result.to_string().contains("Medical"), "{result}");
        }
    }

    #[cfg(unix)]
    async fn amys_folder(env: &testutil::TestEnv, drive: &str) -> String {
        let (path,): (String,) = sqlx::query_as("SELECT source_path FROM drives WHERE id = ?").bind(drive).fetch_one(&env.st.db).await.unwrap();
        path
    }

    #[tokio::test]
    async fn a_deleted_group_leaves_the_sign_in_settings_and_its_id_isnt_reused() {
        let env = testutil::env().await;
        let admin = env.admin().await;
        let group = |name: &str| Json(GroupReq { name: Some(name.into()), description: None, members: None });
        let Json(g) = create_group(State(env.st.clone()), Admin(admin.clone()), group("Sales")).await.unwrap();
        let id = g["id"].as_i64().unwrap();
        {
            let mut sso = env.st.part::<crate::sso::Memory>().settings.write();
            sso.google.groups = vec![id];
            sso.domain_rules = vec![crate::sso::DomainRule { domain: "example.com".into(), groups: vec![id, 99], ..Default::default() }];
        }
        let _ = delete_group(State(env.st.clone()), Admin(admin.clone()), Path(id)).await.unwrap();
        let sso = env.st.part::<crate::sso::Memory>().settings.read().clone();
        assert!(sso.google.groups.is_empty() && sso.domain_rules[0].groups == vec![99]);
        let Json(again) = create_group(State(env.st.clone()), Admin(admin), group("Support")).await.unwrap();
        assert!(again["id"].as_i64().unwrap() > id);
    }

    #[tokio::test]
    async fn the_people_picker_tells_who_is_an_administrator_to_administrators_only() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let roles = |who: User| {
            let st = env.st.clone();
            async move {
                let Json(rows) = directory(State(st), who, Query(DirectoryQuery { q: String::new() })).await.unwrap();
                rows.into_iter().filter(|p| p.principal_type == PrincipalType::User).map(|p| (p.name, p.detail)).collect::<Vec<_>>()
            }
        };
        assert!(roles(env.admin().await).await.contains(&("admin".to_string(), "Administrator".to_string())));
        assert!(roles(amy.clone()).await.iter().all(|(_, detail)| detail.is_empty()));
    }

    #[tokio::test]
    async fn standard_users_can_create_a_limited_number_of_spaces() {
        let env = testutil::env().await;
        env.st.system.write().allow_user_drives = true;
        let amy = env.user("amy", true).await;
        for i in 0..MAX_OWN_SPACES {
            let _ = create(
                State(env.st.clone()),
                amy.clone(),
                Json(CreateDriveReq { name: format!("Team {i}"), quota_bytes: 0, source_path: None, read_only: false, location_id: None }),
            )
            .await
            .unwrap();
        }
        let res = create(
            State(env.st.clone()),
            amy.clone(),
            Json(CreateDriveReq { name: "One more".into(), quota_bytes: 0, source_path: None, read_only: false, location_id: None }),
        )
        .await;
        assert!(matches!(res, Err(e) if e.status == axum::http::StatusCode::BAD_REQUEST));
    }

    #[tokio::test]
    async fn shared_access_only_shows_grants_from_the_shared_folder_down() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let ben = env.user("ben", true).await;
        let carol = env.user("carol", true).await;
        let dave = env.user("dave", true).await;
        let private = env.folder(&amy, amy.root(), "Private").await;
        let shared = env.folder(&amy, &private, "Shared").await;
        let inner = env.folder(&amy, &shared, "Inner").await;
        env.grant(&private, &carol, "viewer").await;
        env.grant(&shared, &ben, "editor").await;
        env.grant(&shared, &dave, "manager").await;
        // Ben only has "Shared": he sees the grant on it, not the ones on "Private" or on the space root
        let Json(info) = access(State(env.st.clone()), ben.clone(), Path(inner.clone())).await.unwrap();
        assert!(!info.can_manage);
        assert_eq!(info.inherited.iter().map(|g| g.node_id.as_str()).collect::<Vec<_>>(), vec![shared.as_str(), shared.as_str()]);
        // Nor does Dave, who manages "Shared"
        let Json(info) = access(State(env.st.clone()), dave.clone(), Path(inner.clone())).await.unwrap();
        assert!(info.can_manage);
        assert!(info.inherited.iter().all(|g| g.node_id == shared), "{:?}", info.inherited.iter().map(|g| &g.node_id).collect::<Vec<_>>());
        // Amy, the owner, still sees everything
        let Json(info) = access(State(env.st.clone()), amy.clone(), Path(inner)).await.unwrap();
        assert!(info.inherited.iter().any(|g| g.node_id == private) && info.inherited.iter().any(|g| g.node_id == shared));
    }

    fn grant_req(to: &crate::auth::User, role: &str, expires_at: Option<i64>) -> Json<GrantReq> {
        Json(GrantReq { principal_type: "user".into(), principal_id: to.id, role: role.into(), expires_at })
    }

    async fn grant_id(env: &testutil::TestEnv, node: &str, to: &crate::auth::User) -> i64 {
        let (id,): (i64,) = sqlx::query_as("SELECT id FROM grants WHERE node_id = ? AND principal_type = 'user' AND principal_id = ?")
            .bind(node)
            .bind(to.id)
            .fetch_one(&env.st.db)
            .await
            .unwrap();
        id
    }

    #[tokio::test]
    async fn managers_cannot_change_or_remove_the_access_of_owners() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let ben = env.user("ben", true).await;
        let carol = env.user("carol", true).await;
        let root = {
            let mut conn = env.st.db.acquire().await.unwrap();
            let (_, root) = crate::db::create_drive(&mut conn, "Team", "team", amy.id, 0, "local").await.unwrap();
            crate::db::add_grant(&mut conn, &root, "user", amy.id, "owner", Some(amy.id), None).await.unwrap();
            root
        };
        env.grant(&root, &ben, "manager").await;
        env.grant(&root, &carol, "owner").await;
        let st = || State(env.st.clone());

        // Ben, a manager, can neither lower an owner nor give them an expiry, nor remove them
        for req in [grant_req(&amy, "viewer", None), grant_req(&amy, "manager", None), grant_req(&amy, "viewer", Some(now() + 60))] {
            let err = grant(st(), ben.clone(), Path(root.clone()), req).await.unwrap_err();
            assert_eq!(err.status, axum::http::StatusCode::FORBIDDEN);
        }
        let err = revoke(st(), ben.clone(), Path(grant_id(&env, &root, &carol).await)).await.unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::FORBIDDEN);
        // He still manages roles up to his own
        let dan = env.user("dan", true).await;
        let _ = grant(st(), ben.clone(), Path(root.clone()), grant_req(&dan, "manager", None)).await.unwrap();

        // Owners can lower each other, but the last owner stays, also when their access would expire
        let _ = grant(st(), amy.clone(), Path(root.clone()), grant_req(&carol, "manager", None)).await.unwrap();
        let err = grant(st(), amy.clone(), Path(root.clone()), grant_req(&amy, "manager", None)).await.unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::BAD_REQUEST);
        let err = grant(st(), amy.clone(), Path(root.clone()), grant_req(&amy, "owner", Some(now() + 60))).await.unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::BAD_REQUEST);
        let err = revoke(st(), amy.clone(), Path(grant_id(&env, &root, &amy).await)).await.unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::BAD_REQUEST);

        // An owner whose access has expired doesn't count as the remaining owner
        env.grant(&root, &carol, "owner").await;
        sqlx::query("UPDATE grants SET expires_at = ? WHERE node_id = ? AND principal_id = ?")
            .bind(now() - 1)
            .bind(&root)
            .bind(carol.id)
            .execute(&env.st.db)
            .await
            .unwrap();
        let err = revoke(st(), amy.clone(), Path(grant_id(&env, &root, &amy).await)).await.unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn the_access_dialog_names_the_space_but_not_its_folder_on_the_server() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let space = env.folder_space("Archive").await;
        env.grant(&space.root, &amy, "viewer").await;
        let Json(info) = access(State(env.st.clone()), amy.clone(), Path(space.root.clone())).await.unwrap();
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(v["drive"]["name"], "Archive");
        assert_eq!(v["drive"]["kind"], "team");
        let keys: Vec<&str> = v["drive"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["id", "kind", "link_makers", "name", "root_id"], "only these, never its folder");
    }

    #[tokio::test]
    async fn only_administrators_read_why_a_storage_location_is_offline() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let detail = "connection to nas.example.com (192.0.2.7:22) refused";
        env.st.location_health.lock().insert("local".into(), crate::state::LocationHealth { ok: false, error: Some(detail.into()), checked_at: 0 });
        let Json(spaces) = list(State(env.st.clone()), amy.clone()).await.unwrap();
        assert!(!spaces.is_empty());
        for s in &spaces {
            assert_eq!(s.offline.as_deref(), Some("Can't connect"));
        }
        let Json(node) = crate::nodes::get(State(env.st.clone()), amy.clone(), Path(amy.root().to_string())).await.unwrap();
        assert_eq!(serde_json::to_value(&node).unwrap()["offline"], "Can't connect");
        let admin = env.admin().await;
        let Json(spaces) = admin_list(State(env.st.clone()), Admin(admin)).await.unwrap();
        assert!(spaces.iter().all(|s| s.offline.as_deref() == Some(detail)));
    }

    #[tokio::test]
    async fn deleting_a_team_space_needs_the_delete_permission() {
        let env = testutil::env().await;
        env.st.system.write().allow_user_drives = true;
        let amy = env.user("amy", true).await;
        let req = CreateDriveReq { name: "Team".into(), quota_bytes: 0, source_path: None, read_only: false, location_id: None };
        let Json(info) = create(State(env.st.clone()), amy.clone(), Json(req)).await.unwrap();
        sqlx::query("UPDATE users SET can_delete = 0 WHERE id = ?").bind(amy.id).execute(&env.st.db).await.unwrap();
        let amy = crate::auth::user_by_id(&env.st, &mut env.st.db.acquire().await.unwrap(), amy.id).await.unwrap().unwrap();
        let err = delete(State(env.st.clone()), amy.clone(), Path(info.id.clone())).await.unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::FORBIDDEN);
        assert!(tree::get_drive(&mut env.st.db.acquire().await.unwrap(), &info.id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn access_that_ends_cant_be_extended_by_whoever_has_it() {
        let env = testutil::env().await;
        let amy = env.user("amy", true).await;
        let ben = env.user("ben", true).await;
        let carol = env.user("carol", true).await;
        let root = {
            let mut conn = env.st.db.acquire().await.unwrap();
            let (_, root) = crate::db::create_drive(&mut conn, "Team", "team", amy.id, 0, "local").await.unwrap();
            crate::db::add_grant(&mut conn, &root, "user", amy.id, "owner", Some(amy.id), None).await.unwrap();
            let ends = now() + 3600;
            crate::db::add_grant(&mut conn, &root, "user", ben.id, "manager", Some(amy.id), Some(ends)).await.unwrap();
            root
        };
        let st = || State(env.st.clone());
        let ends = now() + 3600;
        // Ben manages the space for an hour: he can't make his own access, or everyone's, last longer
        for req in [grant_req(&ben, "manager", None), grant_req(&ben, "viewer", Some(ends + 86400))] {
            let err = grant(st(), ben.clone(), Path(root.clone()), req).await.unwrap_err();
            assert_eq!(err.status, axum::http::StatusCode::FORBIDDEN);
        }
        let everyone = Json(GrantReq { principal_type: "everyone".into(), principal_id: 0, role: "viewer".into(), expires_at: None });
        assert_eq!(grant(st(), ben.clone(), Path(root.clone()), everyone).await.unwrap_err().status, axum::http::StatusCode::FORBIDDEN);
        // Access for others, and his own until it ends, he still manages
        let _ = grant(st(), ben.clone(), Path(root.clone()), grant_req(&carol, "editor", None)).await.unwrap();
        let _ = grant(st(), ben.clone(), Path(root.clone()), grant_req(&ben, "editor", Some(ends - 60))).await.unwrap();
        // The owner, whose access doesn't end, gives it for good
        let _ = grant(st(), amy.clone(), Path(root.clone()), grant_req(&ben, "manager", None)).await.unwrap();
    }

    #[tokio::test]
    async fn a_space_created_by_a_standard_user_carries_their_quota() {
        let env = testutil::env().await;
        env.st.system.write().allow_user_drives = true;
        let amy = env.user("amy", true).await;
        sqlx::query("UPDATE users SET quota_bytes = 5000 WHERE id = ?").bind(amy.id).execute(&env.st.db).await.unwrap();
        let mut conn = env.st.db.acquire().await.unwrap();
        let amy = crate::auth::user_by_id(&env.st, &mut conn, amy.id).await.unwrap().unwrap();
        let req = CreateDriveReq { name: "Team".into(), quota_bytes: 0, source_path: None, read_only: false, location_id: None };
        let Json(info) = create(State(env.st.clone()), amy, Json(req)).await.unwrap();
        assert_eq!(info.quota_bytes, 5000, "not unlimited, whatever the request said");
        let admin = env.admin().await;
        let Json(info) = create(
            State(env.st.clone()),
            admin,
            Json(CreateDriveReq { name: "Big".into(), quota_bytes: 0, source_path: None, read_only: false, location_id: None }),
        )
        .await
        .unwrap();
        assert_eq!(info.quota_bytes, 0, "administrators may create unlimited spaces");
    }

    #[tokio::test]
    async fn accounts_that_may_not_share_cannot_give_people_access() {
        let env = testutil::env().await;
        let amy = env.user("amy", false);
        let ben = env.user("ben", true);
        let (amy, ben) = (amy.await, ben.await);
        let folder = env.folder(&amy, amy.root(), "Mine").await;
        let everyone = Json(GrantReq { principal_type: "everyone".into(), principal_id: 0, role: "editor".into(), expires_at: None });
        // Amy owns the folder, but her account may not share: not with Ben, not with everyone
        let err = grant(State(env.st.clone()), amy.clone(), Path(folder.clone()), grant_req(&ben, "viewer", None)).await.unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::FORBIDDEN);
        assert!(grant(State(env.st.clone()), amy.clone(), Path(folder.clone()), everyone).await.is_err());
        let Json(info) = access(State(env.st.clone()), amy.clone(), Path(folder.clone())).await.unwrap();
        assert!(!info.can_manage, "the access dialog shows it read-only");

        // Access someone else gave stays hers to leave, not to remove for others
        env.grant(&folder, &ben, "viewer").await;
        let ben_grant = grant_id(&env, &folder, &ben).await;
        assert!(revoke(State(env.st.clone()), amy.clone(), Path(ben_grant)).await.is_err());
        let theirs = env.folder(&ben, ben.root(), "Theirs").await;
        env.grant(&theirs, &amy, "editor").await;
        let _ = revoke(State(env.st.clone()), amy.clone(), Path(grant_id(&env, &theirs, &amy).await)).await.unwrap();

        // An administrator can always manage access (outside personal spaces)
        let admin = env.admin().await;
        let company = env.st.shared_root().unwrap();
        let _ = grant(State(env.st.clone()), admin, Path(company), grant_req(&ben, "viewer", None)).await.unwrap();
    }
}
