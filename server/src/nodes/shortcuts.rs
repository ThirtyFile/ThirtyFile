//! Shortcuts in a folder (single-user mode): what a folder space's folder holds that its index leaves out but that
//! opens elsewhere in the spaces shown. A file system mounted in it is a space of its own (single_user/mounts.rs), and a
//! symbolic link to a folder or file in a space shown is followed there. They aren't items: nothing can be done to
//! them but opening what they lead to, so the disk behind them is never changed through them.

use std::path::{Path, PathBuf};

use axum::{
    Json,
    extract::{Path as UrlPath, State},
};
use serde::Serialize;

use crate::{
    auth::User,
    error::AppResult,
    state::AppState,
    tree::{self, Need},
};

/// Entries read at most from a folder for its shortcuts (a folder with more shows those among the first)
const MAX_READ: usize = 100_000;

#[derive(Serialize, Debug, PartialEq)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Shortcut {
    /// Its name in the folder
    pub name: String,
    /// What it opens
    pub kind: ShortcutKind,
    /// The item it opens
    pub target_id: String,
    pub via: ShortcutVia,
}

#[derive(Serialize, Debug, PartialEq, Clone, Copy)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum ShortcutKind {
    Folder,
    File,
}

#[derive(Serialize, Debug, PartialEq, Clone, Copy)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum ShortcutVia {
    /// A file system mounted there, shown as a space
    Mount,
    /// A symbolic link
    Link,
}

/// What a folder holds that isn't indexed: a mount point (its full path), or a link (where it leads, followed to the end)
#[derive(Debug, PartialEq)]
enum Found {
    Mount(PathBuf),
    Link(PathBuf),
}

/// The mount points and links in the folder `rel` of the space folder `root`
fn read(root: &Path, rel: &str) -> Vec<(String, Found)> {
    let Ok(pinned) = crate::beneath::Pinned::root(root) else { return Vec::new() };
    let Ok(dir) = (if rel.is_empty() { Ok(pinned.clone()) } else { pinned.join(rel).and_then(|d| d.dir()) }) else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir.as_path()) else { return Vec::new() };
    let mut out = Vec::new();
    for item in entries.flatten().take(MAX_READ) {
        let Ok(name) = item.file_name().into_string() else { continue };
        if crate::folders::ignored(&name) {
            continue;
        }
        let Ok(kind) = item.file_type() else { continue };
        let path = item.path();
        if kind.is_symlink() {
            if let Ok(target) = std::fs::canonicalize(&path) {
                out.push((name, Found::Link(target)));
            }
        } else if kind.is_dir() && crate::folders::another_file_system(pinned.as_path(), &path) {
            let full = if rel.is_empty() { root.join(&name) } else { root.join(rel).join(&name) };
            out.push((name, Found::Mount(full)));
        }
    }
    out
}

/// The shortcuts in a folder (none outside single-user mode, nor in a folder that isn't on the server's disk)
pub async fn shortcuts(State(st): State<AppState>, user: User, UrlPath(id): UrlPath<String>) -> AppResult<Json<Vec<Shortcut>>> {
    let mut c = st.db.acquire().await?;
    let folder = tree::folder_for(&mut c, &user, &id, Need::Read).await?;
    if st.try_part::<crate::single_user::Memory>().is_none() {
        return Ok(Json(Vec::new()));
    }
    let (Some(root), Some(rel)) = (folder.fs_root.clone(), folder.fs_path.clone()) else { return Ok(Json(Vec::new())) };
    let found = tokio::task::spawn_blocking(move || read(Path::new(&root), &rel)).await.unwrap_or_default();
    if found.is_empty() {
        return Ok(Json(Vec::new()));
    }
    // The folder spaces shown, the most nested first: a target is in the one whose folder holds it most closely
    let mut spaces: Vec<(String, String, PathBuf)> = tree::user_drives(&mut c, &user)
        .await?
        .into_iter()
        .filter_map(|(d, _)| d.source_path.clone().filter(|_| d.is_folder()).map(|p| (d.id, d.root_id, PathBuf::from(p))))
        .collect();
    spaces.sort_by_key(|(_, _, p)| std::cmp::Reverse(p.as_os_str().len()));
    let mut out = Vec::new();
    for (name, found) in found {
        let target = match found {
            Found::Mount(path) => spaces.iter().find(|(_, _, p)| *p == path).map(|(_, root_id, _)| (ShortcutKind::Folder, root_id.clone(), ShortcutVia::Mount)),
            Found::Link(target) => {
                let Some((drive, root_id, below)) =
                    spaces.iter().find_map(|(drive, root_id, p)| target.strip_prefix(p).ok().map(|below| (drive, root_id, below.to_path_buf())))
                else {
                    continue;
                };
                let rel: Vec<&str> = below.iter().filter_map(|c| c.to_str()).collect();
                if rel.is_empty() {
                    Some((ShortcutKind::Folder, root_id.clone(), ShortcutVia::Link))
                } else {
                    let node: Option<(String, String)> = sqlx::query_as("SELECT id, kind FROM nodes WHERE drive_id = ? AND fs_path = ? AND trashed_at IS NULL")
                        .bind(drive)
                        .bind(rel.join("/"))
                        .fetch_optional(&mut *c)
                        .await?;
                    node.map(|(id, kind)| (if kind == "folder" { ShortcutKind::Folder } else { ShortcutKind::File }, id, ShortcutVia::Link))
                }
            }
        };
        if let Some((kind, target_id, via)) = target {
            out.push(Shortcut { name, kind, target_id, via });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Json(out))
}
