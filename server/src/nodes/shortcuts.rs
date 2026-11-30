//! Shortcuts in a folder (single-user mode): what a folder space's folder holds that its index leaves out but that
//! opens elsewhere in the spaces shown. A file system mounted in it is a space of its own (single_user/mounts.rs), and a
//! symbolic link to a folder or file in a space shown is followed there. They aren't items: nothing can be done to
//! them but opening what they lead to, so the disk behind them is never changed through them.
//!
//! What the folder holds that is neither an item nor a shortcut is named too (`left_out`): links to anywhere else,
//! names that can't be shown, and things that are neither files nor folders. The folder then doesn't look emptier than
//! it is (#747).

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

/// What a folder holds that isn't shown, named at most (all are counted)
const MAX_LEFT_OUT: usize = 50;

/// A folder's shortcuts, and what it holds that isn't shown at all
#[derive(Serialize, Debug, Default)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Shortcuts {
    pub shortcuts: Vec<Shortcut>,
    /// What the folder holds that is neither an item nor a shortcut (at most 50, by name)
    pub left_out: Vec<LeftOut>,
    /// How many such things the folder holds
    pub left_out_total: usize,
}

/// Something in a folder that isn't shown, and why
#[derive(Serialize, Debug, PartialEq)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct LeftOut {
    pub name: String,
    pub reason: LeftOutReason,
}

#[derive(Serialize, Debug, PartialEq, Clone, Copy)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum LeftOutReason {
    /// A symbolic link to a place outside the folders shown, or to nothing
    Link,
    /// Another disk mounted there that isn't shown (more than single-user mode shows)
    Mount,
    /// A name that isn't valid text or holds control characters
    Name,
    /// Neither a file nor a folder (a socket, a device, a pipe)
    Other,
}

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

/// What a folder holds that isn't indexed: a mount point (its full path), a link (where it leads, followed to the end),
/// or something left out
#[derive(Debug, PartialEq)]
enum Found {
    Mount(PathBuf),
    Link(PathBuf),
    LeftOut(LeftOutReason),
}

/// The mount points, links and what else isn't indexed in the folder `rel` of the space folder `root`
fn read(root: &Path, rel: &str) -> Vec<(String, Found)> {
    let Ok(pinned) = crate::beneath::Pinned::root(root) else { return Vec::new() };
    let Ok(dir) = (if rel.is_empty() { Ok(pinned.clone()) } else { pinned.join(rel).and_then(|d| d.dir()) }) else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir.as_path()) else { return Vec::new() };
    let mut out = Vec::new();
    for item in entries.flatten().take(MAX_READ) {
        let name = match item.file_name().into_string() {
            Ok(name) => name,
            Err(raw) => {
                out.push((raw.to_string_lossy().into_owned(), Found::LeftOut(LeftOutReason::Name)));
                continue;
            }
        };
        if crate::folders::ignored(&name) {
            continue;
        }
        if name.chars().any(|c| c.is_control()) {
            out.push((name.chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect(), Found::LeftOut(LeftOutReason::Name)));
            continue;
        }
        let Ok(kind) = item.file_type() else { continue };
        let path = item.path();
        if kind.is_symlink() {
            match std::fs::canonicalize(&path) {
                Ok(target) => out.push((name, Found::Link(target))),
                Err(_) => out.push((name, Found::LeftOut(LeftOutReason::Link))),
            }
        } else if kind.is_dir() {
            if crate::folders::another_file_system(pinned.as_path(), &path) {
                let full = if rel.is_empty() { root.join(&name) } else { root.join(rel).join(&name) };
                out.push((name, Found::Mount(full)));
            }
        } else if !kind.is_file() {
            out.push((name, Found::LeftOut(LeftOutReason::Other)));
        }
    }
    out
}

/// The shortcuts in a folder, and what it holds that isn't shown (none outside single-user mode, nor in a folder that
/// isn't on the server's disk)
pub async fn shortcuts(State(st): State<AppState>, user: User, UrlPath(id): UrlPath<String>) -> AppResult<Json<Shortcuts>> {
    let mut c = st.db.acquire().await?;
    let folder = tree::folder_for(&mut c, &user, &id, Need::Read).await?;
    if st.try_part::<crate::single_user::Memory>().is_none() {
        return Ok(Json(Shortcuts::default()));
    }
    let (Some(root), Some(rel)) = (folder.fs_root.clone(), folder.fs_path.clone()) else { return Ok(Json(Shortcuts::default())) };
    let found = tokio::task::spawn_blocking(move || read(Path::new(&root), &rel)).await.unwrap_or_default();
    if found.is_empty() {
        return Ok(Json(Shortcuts::default()));
    }
    // The folder spaces shown, the most nested first: a target is in the one whose folder holds it most closely
    let mut spaces: Vec<(String, String, PathBuf)> = tree::user_drives(&mut c, &user)
        .await?
        .into_iter()
        .filter_map(|(d, _)| d.source_path.clone().filter(|_| d.is_folder()).map(|p| (d.id, d.root_id, PathBuf::from(p))))
        .collect();
    spaces.sort_by_key(|(_, _, p)| std::cmp::Reverse(p.as_os_str().len()));
    let mut out = Shortcuts::default();
    for (name, found) in found {
        let target = match found {
            Found::LeftOut(reason) => Err(reason),
            Found::Mount(path) => spaces
                .iter()
                .find(|(_, _, p)| *p == path)
                .map(|(_, root_id, _)| (ShortcutKind::Folder, root_id.clone(), ShortcutVia::Mount))
                .ok_or(LeftOutReason::Mount),
            Found::Link(target) => {
                match spaces.iter().find_map(|(drive, root_id, p)| target.strip_prefix(p).ok().map(|below| (drive, root_id, below.to_path_buf()))) {
                    // A folder that THIRTYFILE_LINK_TARGETS allows opens as a space of its own (single_user/links.rs)
                    None => crate::single_user::links::space_for(&st, &target)
                        .await?
                        .map(|root| (ShortcutKind::Folder, root, ShortcutVia::Link))
                        .ok_or(LeftOutReason::Link),
                    Some((_, root_id, below)) if below.as_os_str().is_empty() => Ok((ShortcutKind::Folder, root_id.clone(), ShortcutVia::Link)),
                    Some((drive, _, below)) => {
                        let rel: Vec<&str> = below.iter().filter_map(|c| c.to_str()).collect();
                        let node: Option<(String, String)> = sqlx::query_as("SELECT id, kind FROM nodes WHERE drive_id = ? AND fs_path = ? AND trashed_at IS NULL")
                            .bind(drive)
                            .bind(rel.join("/"))
                            .fetch_optional(&mut *c)
                            .await?;
                        // Not indexed yet (just made): it shows once it is
                        let Some((id, kind)) = node else { continue };
                        Ok((if kind == "folder" { ShortcutKind::Folder } else { ShortcutKind::File }, id, ShortcutVia::Link))
                    }
                }
            }
        };
        match target {
            Ok((kind, target_id, via)) => out.shortcuts.push(Shortcut { name, kind, target_id, via }),
            Err(reason) => {
                out.left_out_total += 1;
                if out.left_out.len() < MAX_LEFT_OUT {
                    out.left_out.push(LeftOut { name, reason });
                }
            }
        }
    }
    out.shortcuts.sort_by(|a, b| a.name.cmp(&b.name));
    out.left_out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Json(out))
}
