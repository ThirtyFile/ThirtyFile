//! Single-user mode: symbolic links to folders outside the folders of `THIRTYFILE_FILES`, in the folders that
//! `THIRTYFILE_LINK_TARGETS` allows (shared skill folders under `/opt` that `~/.agents/skills` links to, say).
//!
//! A link elsewhere is never followed: it is only named as left out (`nodes::shortcuts`). A link to a folder inside an
//! allowed one opens as a shortcut to a space showing that folder, made the first time the link is listed (and brought
//! back after a restart the same way). Like a mount's (mounts.rs), such a space isn't in the lists of spaces: it is
//! reached through the links to it. It is read-only when it can't be changed, and there are at most `MAX` of them.

use std::path::{Path, PathBuf};

use super::{Memory, Root};
use crate::{
    db::{add_grant, begin_write, create_drive},
    error::{AppError, AppResult},
    state::AppState,
};

/// Spaces made for links at most: a link to another folder beyond them is named as left out, and the log says why
pub const MAX: usize = 64;

/// The folders `THIRTYFILE_LINK_TARGETS` names (comma separated full paths), as full real paths. They must exist, and be
/// outside the data and storage folders. For the server's start (the error is said in its log).
pub fn parse_targets(spec: &str, data_dir: &Path, storage_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let real = crate::folders::check_source_in(data_dir, storage_dir, entry).map_err(|e| format!("THIRTYFILE_LINK_TARGETS: {entry}: {}", e.message))?;
        out.push(PathBuf::from(real));
    }
    Ok(out)
}

/// Whether `path` (a full real path) is one of the allowed folders or inside one
pub fn allowed(targets: &[PathBuf], path: &Path) -> bool {
    targets.iter().any(|t| path.starts_with(t))
}

/// Whether a space showing `source` is one made for links: in an allowed folder, and neither one of the folders of
/// `THIRTYFILE_FILES` nor a mount inside one
pub fn is_link_space(m: &Memory, source: &Path) -> bool {
    allowed(&m.link_targets, source) && !m.roots.iter().any(|r| source.starts_with(r))
}

/// Whether the space `drive` is one made for links (single-user mode): it is reached through them, not listed
pub fn is_linked(st: &AppState, drive: &crate::tree::Drive) -> bool {
    st.try_part::<Memory>()
        .is_some_and(|m| drive.kind == crate::tree::SpaceKind::Team && drive.source_path.as_deref().is_some_and(|s| is_link_space(m, Path::new(s))))
}

/// The root of the space showing the folder `target` (a full real path) that a link leads to: made, or brought back,
/// when the folder is in an allowed one. None when it isn't, isn't a folder, or there are `MAX` such spaces already.
pub async fn space_for(st: &AppState, target: &Path) -> AppResult<Option<String>> {
    let Some(m) = st.try_part::<Memory>() else { return Ok(None) };
    let Some(text) = target.to_str().filter(|_| is_link_space(m, target)) else { return Ok(None) };
    let found: Option<(String, String, bool)> = sqlx::query_as("SELECT id, root_id, disabled FROM drives WHERE kind = 'team' AND owner_id = ? AND source_path = ?")
        .bind(m.user_id)
        .bind(text)
        .fetch_optional(&st.db)
        .await?;
    if let Some((_, root_id, false)) = &found {
        return Ok(Some(root_id.clone()));
    }
    // Asked of the disk (a file is written there to see whether it can be changed), before the write lock
    let path = target.to_path_buf();
    let looked = tokio::task::spawn_blocking(move || path.is_dir().then(|| crate::folders::state::why_read_only(&path))).await.map_err(AppError::internal)?;
    let Some(why) = looked else { return Ok(None) };
    let name = target.file_name().and_then(|n| n.to_str()).and_then(|n| crate::util::validate_name(n).ok()).unwrap_or_else(|| "Folder".to_string());
    let root = Root { name: Some(name), path: text.to_string(), read_only: why.is_some() };
    let _w = st.write_lock.lock().await;
    let mut tx = begin_write(&st.db).await?;
    let (drive, root_id) = match found {
        Some((drive, root_id, _)) => {
            sqlx::query("UPDATE drives SET disabled = 0 WHERE id = ?").bind(&drive).execute(&mut *tx).await?;
            super::keep(&mut tx, &drive, &root).await?;
            (drive, root_id)
        }
        None => {
            let sources: Vec<(String,)> = sqlx::query_as("SELECT source_path FROM drives WHERE kind = 'team' AND owner_id = ? AND source_path IS NOT NULL")
                .bind(m.user_id)
                .fetch_all(&mut *tx)
                .await?;
            if sources.iter().filter(|(s,)| is_link_space(m, Path::new(s))).count() >= MAX {
                tracing::warn!("A link leads to {text}, but {MAX} folders are shown for links already: it isn't shown");
                return Ok(None);
            }
            let location = crate::locations::default_location(&mut tx).await?;
            let (drive, root_id) = create_drive(&mut tx, root.name.as_deref().unwrap_or_default(), "team", m.user_id, 0, &location).await?;
            add_grant(&mut tx, &root_id, "user", m.user_id, "owner", Some(m.user_id), None).await?;
            super::show(&mut tx, &drive, &root_id, &root).await?;
            (drive, root_id)
        }
    };
    tx.commit().await?;
    drop(_w);
    if let Some(why) = &why {
        tracing::info!("The folder {text} a link leads to is shown read-only: {why}");
    }
    crate::folders::scan_later(st, &drive);
    crate::folders::spaces_changed(st);
    Ok(Some(root_id))
}
