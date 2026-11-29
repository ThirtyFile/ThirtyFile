//! Single-user mode: file systems mounted inside the folders of `THIRTYFILE_FILES`.
//!
//! A folder space is the index of one folder on one file system: a scan skips what another file system mounted inside
//! it holds (`folders::mounted_inside`). In a sandbox such mounts are common (`~/.agents/skills` mounted into Home),
//! and the person expects to open them as in the shell. Each one is shown as a space of its own, read-only when it
//! can't be changed, which the folder holding it shows as a shortcut (`nodes::shortcuts`); the lists of spaces leave
//! it out (`mounted_in`). The mounts are read from /proc/self/mountinfo when the server starts and every minute after,
//! so one mounted later shows up, and one gone is put away (not deleted: it comes back when it is mounted again).

use std::path::{Path, PathBuf};

use serde::Serialize;
use sqlx::SqliteConnection;

use super::{Memory, Root};
use crate::{
    db::{add_grant, begin_write, create_drive},
    error::AppResult,
    state::AppState,
    tree::{self, SpaceKind},
};

/// Mounts shown at most: more are left out, and the log says so
pub const MAX: usize = 32;

/// How often the mounts are read again
const EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// The mount points of a /proc/self/mountinfo text: its fifth field, where spaces and other separators are written as
/// `\ooo`. A point whose name isn't valid text is left out (a space's folder is a text path).
#[cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "mountinfo is Linux's; the tests read it everywhere"))]
pub fn mount_points(mountinfo: &str) -> Vec<PathBuf> {
    mountinfo.lines().filter_map(|line| line.split(' ').nth(4)).filter_map(unescape).map(PathBuf::from).collect()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "mountinfo is Linux's; the tests read it everywhere"))]
fn unescape(field: &str) -> Option<String> {
    let b = field.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b.get(i + 1..i + 4).filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match (b[i], octal) {
            (b'\\', Some(d)) => {
                out.push(d.iter().fold(0u32, |n, c| n * 8 + u32::from(c - b'0')) as u8);
                i += 4;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Of `points`, the folders strictly inside one of `roots` that are on another file system than the folder holding
/// them (`dev` gives a folder's device, None for what isn't a folder): a mount of the same file system, a bind mount of
/// a folder on the same disk say, is indexed as part of the folder already. In path order, at most `MAX`.
pub fn inside(roots: &[PathBuf], points: Vec<PathBuf>, dev: impl Fn(&Path) -> Option<u64>) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = points
        .into_iter()
        .filter(|p| roots.iter().any(|root| p != root && p.starts_with(root)))
        .filter(|p| p.parent().is_some_and(|parent| matches!((dev(p), dev(parent)), (Some(a), Some(b)) if a != b)))
        .collect();
    found.sort();
    found.dedup();
    if found.len() > MAX {
        tracing::warn!("{} file systems are mounted inside the folders of THIRTYFILE_FILES; the first {MAX} are shown", found.len());
        found.truncate(MAX);
    }
    found
}

/// Whether `path` is a mount shown as a space: strictly inside one of the folders of `THIRTYFILE_FILES`
pub fn is_mount(roots: &[PathBuf], path: &Path) -> bool {
    roots.iter().any(|root| path != root && path.starts_with(root))
}

#[cfg(target_os = "linux")]
fn read_mounts() -> Vec<PathBuf> {
    std::fs::read_to_string("/proc/self/mountinfo").map(|text| mount_points(&text)).unwrap_or_default()
}

#[cfg(not(target_os = "linux"))]
fn read_mounts() -> Vec<PathBuf> {
    Vec::new()
}

fn device(path: &Path) -> Option<u64> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_dir())?;
    Some(crate::folders::identity(&meta).0 as u64)
}

/// Shows what is mounted inside the folders now (nothing outside single-user mode)
pub async fn sync(st: &AppState) -> AppResult<()> {
    let Some(m) = st.try_part::<Memory>() else { return Ok(()) };
    let wanted = inside(&m.roots, read_mounts(), device);
    apply(st, m.user_id, &m.roots, &wanted).await
}

/// The space's name: the mount point's own name
fn name_of(path: &Path) -> String {
    path.file_name().and_then(|n| n.to_str()).and_then(|n| crate::util::validate_name(n).ok()).unwrap_or_else(|| "Folder".to_string())
}

/// Makes the spaces of `wanted` show (made, or brought back) and puts away those of mounts that are gone
pub(crate) async fn apply(st: &AppState, user_id: i64, roots: &[PathBuf], wanted: &[PathBuf]) -> AppResult<()> {
    let spaces: Vec<(String, String, bool)> =
        sqlx::query_as("SELECT id, source_path, disabled FROM drives WHERE kind = 'team' AND owner_id = ? AND mode = 'folder' AND source_path IS NOT NULL")
            .bind(user_id)
            .fetch_all(&st.db)
            .await?;
    let shown = |path: &str| spaces.iter().find(|(_, p, _)| p == path);
    // Whether a folder can be changed is asked of the disk (a file is written there), so only of the spaces made or
    // brought back, and before the write lock
    let mut coming = Vec::new();
    for path in wanted {
        let Some(text) = path.to_str() else { continue };
        if shown(text).is_some_and(|(_, _, disabled)| !disabled) {
            continue;
        }
        let why = crate::folders::state::why_read_only(path);
        if let Some(why) = &why {
            tracing::info!("The folder mounted at {text} is shown read-only: {why}");
        }
        coming.push(Root { name: Some(name_of(path)), path: text.to_string(), read_only: why.is_some() });
    }
    let gone: Vec<(&String, &String)> = spaces
        .iter()
        .filter(|(_, path, disabled)| !disabled && is_mount(roots, Path::new(path)) && !wanted.iter().any(|w| w.to_str() == Some(path)))
        .map(|(id, path, _)| (id, path))
        .collect();
    if coming.is_empty() && gone.is_empty() {
        return Ok(());
    }
    let mut scans = Vec::new();
    let _w = st.write_lock.lock().await;
    let mut tx = begin_write(&st.db).await?;
    for root in &coming {
        match shown(&root.path) {
            Some((drive, _, _)) => {
                sqlx::query("UPDATE drives SET disabled = 0 WHERE id = ?").bind(drive).execute(&mut *tx).await?;
                super::keep(&mut tx, drive, root).await?;
                scans.push(drive.clone());
            }
            None => {
                let location = crate::locations::default_location(&mut tx).await?;
                let (drive, root_id) = create_drive(&mut tx, root.name.as_deref().unwrap_or_default(), "team", user_id, 0, &location).await?;
                add_grant(&mut tx, &root_id, "user", user_id, "owner", Some(user_id), None).await?;
                super::show(&mut tx, &drive, &root_id, root).await?;
                scans.push(drive);
            }
        }
    }
    for (drive, _) in &gone {
        sqlx::query("UPDATE drives SET disabled = 1 WHERE id = ?").bind(drive).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    drop(_w);
    // The spaces whose folders hold the mount points are read again too: what their index had there (the folder as it
    // was before the mount, or what the mount hid) is brought up to date rather than waiting for their next scan
    let changed: Vec<&Path> = coming.iter().map(|r| Path::new(&r.path)).chain(gone.iter().map(|(_, p)| Path::new(p.as_str()))).collect();
    let holders: Vec<(String, String)> =
        sqlx::query_as("SELECT id, source_path FROM drives WHERE mode = 'folder' AND disabled = 0 AND owner_id = ? AND source_path IS NOT NULL")
            .bind(user_id)
            .fetch_all(&st.db)
            .await?;
    for (drive, path) in &holders {
        if changed.iter().any(|c| *c != Path::new(path) && c.starts_with(path)) {
            scans.push(drive.clone());
        }
    }
    scans.dedup();
    for drive in &scans {
        crate::folders::scan_later(st, drive);
    }
    crate::folders::spaces_changed(st);
    Ok(())
}

/// Where a mount's space is shown: in the folder of another space
#[derive(Serialize, Debug)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct MountedIn {
    /// The space whose folder holds the mount point
    pub drive_id: String,
    pub root_id: String,
    pub name: String,
    pub kind: SpaceKind,
    /// Its folders from below its root down to the one holding the mount point (as far as they are indexed)
    pub path: Vec<tree::Crumb>,
}

/// Where the space `drive` is mounted, when it is a mount shown as a space (single-user mode): the shown folder space
/// whose folder holds it most closely
pub async fn mounted_in(st: &AppState, conn: &mut SqliteConnection, drive: &tree::Drive) -> AppResult<Option<MountedIn>> {
    let Some(m) = st.try_part::<Memory>() else { return Ok(None) };
    let Some(source) = drive.source_path.as_deref().map(Path::new).filter(|s| drive.kind == SpaceKind::Team && is_mount(&m.roots, s)) else {
        return Ok(None);
    };
    let spaces: Vec<(String, String, String, SpaceKind, String)> = sqlx::query_as(
        "SELECT id, root_id, name, kind, source_path FROM drives
         WHERE mode = 'folder' AND disabled = 0 AND owner_id = ? AND id <> ? AND source_path IS NOT NULL",
    )
    .bind(m.user_id)
    .bind(&drive.id)
    .fetch_all(&mut *conn)
    .await?;
    let Some((drive_id, root_id, name, kind, parent)) =
        spaces.into_iter().filter(|(.., p)| source != Path::new(p) && source.starts_with(p)).max_by_key(|(.., p)| p.len())
    else {
        return Ok(None);
    };
    let below: Vec<String> = source.strip_prefix(&parent).map(|rel| rel.iter().filter_map(|c| c.to_str().map(str::to_string)).collect()).unwrap_or_default();
    let mut path = Vec::new();
    let mut at = String::new();
    for folder in below.iter().take(below.len().saturating_sub(1)) {
        if !at.is_empty() {
            at.push('/');
        }
        at.push_str(folder);
        let found: Option<(String,)> = sqlx::query_as("SELECT id FROM nodes WHERE drive_id = ? AND fs_path = ? AND kind = 'folder' AND trashed_at IS NULL")
            .bind(&drive_id)
            .bind(&at)
            .fetch_optional(&mut *conn)
            .await?;
        let Some((id,)) = found else { break };
        path.push(tree::Crumb { id, name: folder.clone() });
    }
    Ok(Some(MountedIn { drive_id, root_id, name, kind, path }))
}

/// Reads the mounts when the server starts and every minute after (in single-user mode)
pub fn spawn(st: AppState) {
    if st.try_part::<Memory>().is_none() {
        return;
    }
    crate::util::supervise("mounts", move |_| {
        let st = st.clone();
        async move {
            loop {
                if let Err(e) = sync(&st).await {
                    tracing::warn!("Couldn't show the folders mounted inside THIRTYFILE_FILES: {}", e.message);
                }
                tokio::time::sleep(EVERY).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_points_are_read_from_mountinfo_with_their_escapes() {
        let text = "22 1 0:21 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
                    36 22 0:32 / /home/sandbox/.agents/skills rw - tmpfs tmpfs rw\n\
                    37 22 0:33 / /home/sandbox/My\\040Files rw - tmpfs tmpfs rw\n\
                    38 22 0:34 / /bad\\377name rw - tmpfs tmpfs rw\n";
        assert_eq!(mount_points(text), [PathBuf::from("/"), PathBuf::from("/home/sandbox/.agents/skills"), PathBuf::from("/home/sandbox/My Files")]);
    }

    #[test]
    fn only_other_file_systems_strictly_inside_the_folders_are_shown() {
        let roots = [PathBuf::from("/home/sandbox"), PathBuf::from("/workspace")];
        let dev = |p: &Path| match p.to_str()? {
            "/" | "/home" | "/home/sandbox" | "/home/sandbox/.agents" | "/workspace" | "/home/sandbox/bound" => Some(1),
            "/home/sandbox/.agents/skills" => Some(2),
            "/workspace/cache" => Some(3),
            // A file mounted over another (/etc/hosts in containers)
            _ => None,
        };
        let points = [
            "/",
            "/home/sandbox",
            "/workspace/cache",
            "/home/sandbox/.agents/skills",
            "/home/sandbox/bound",
            "/home/sandbox/hosts",
            "/elsewhere",
            "/workspace/cache",
        ];
        let found = inside(&roots, points.iter().map(PathBuf::from).collect(), dev);
        assert_eq!(found, [PathBuf::from("/home/sandbox/.agents/skills"), PathBuf::from("/workspace/cache")]);
    }

    #[test]
    fn at_most_max_mounts_are_shown() {
        let roots = [PathBuf::from("/home")];
        let points: Vec<PathBuf> = (0..MAX + 5).map(|i| PathBuf::from(format!("/home/m{i:03}"))).collect();
        let found = inside(&roots, points, |p| Some(if p == Path::new("/home") { 1 } else { 2 }));
        assert_eq!(found.len(), MAX);
        assert_eq!(found[0], PathBuf::from("/home/m000"));
    }

    #[tokio::test]
    async fn mounts_become_spaces_and_are_put_away_when_gone() {
        let home = std::env::temp_dir().join(format!("thirtyfile-mounts-{}", crate::util::new_id()));
        let skills = home.join(".agents").join("skills");
        std::fs::create_dir_all(&skills).unwrap();
        let env = crate::testutil::single_user_env(&home).await;
        let m = env.st.part::<Memory>();
        let (user, roots) = (m.user_id, m.roots.clone());
        // The path as the folders of THIRTYFILE_FILES are kept (and mountinfo gives them)
        let skills = roots[0].join(".agents").join("skills");
        let spaces = || async {
            let rows: Vec<(String, String, bool)> = sqlx::query_as("SELECT name, source_path, disabled FROM drives WHERE kind = 'team' AND owner_id = ?")
                .bind(user)
                .fetch_all(&env.st.db)
                .await
                .unwrap();
            rows
        };
        apply(&env.st, user, &roots, std::slice::from_ref(&skills)).await.unwrap();
        let text = skills.to_string_lossy().to_string();
        assert_eq!(spaces().await, [("skills".to_string(), text.clone(), false)]);
        // Read again with nothing new: nothing changes
        apply(&env.st, user, &roots, std::slice::from_ref(&skills)).await.unwrap();
        assert_eq!(spaces().await.len(), 1);
        // Unmounted: put away, not deleted; mounted again: the same space comes back
        apply(&env.st, user, &roots, &[]).await.unwrap();
        assert_eq!(spaces().await, [("skills".to_string(), text.clone(), true)]);
        apply(&env.st, user, &roots, std::slice::from_ref(&skills)).await.unwrap();
        assert_eq!(spaces().await, [("skills".to_string(), text, false)]);
        let _ = std::fs::remove_dir_all(&home);
    }
}
