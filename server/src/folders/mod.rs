//! Folder spaces: a space whose files are an ordinary folder on the server.
//!
//! The folder is the source of truth; the nodes of the space are an index of it. Scanning brings the index up to date
//! with changes made anywhere (the web interface, SMB, rsync, a scanner):
//! - an item is found by its path below the space's folder and recognised by its file system identity (device and
//!   inode), so a path that disappears while the same identity shows up elsewhere is a move, and the node (with its
//!   shares, permissions and favourites) moves along;
//! - a file counts as changed when its size or modification time changed; contents are never read while scanning;
//! - files changed within the last few seconds are left for the next scan (they may still be being written);
//! - temporary files of office programs and operating systems are ignored; names that aren't valid text, symbolic
//!   links and other file systems mounted on folders inside are skipped and listed in the scan report (a single file
//!   mounted inside is a file like the others).

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::Serialize;
use sqlx::SqliteConnection;

use crate::{
    error::{AppError, AppResult},
    state::AppState,
    tree::{self, Drive, Node},
    util::{guess_mime, new_id, now},
};

mod source;
pub mod state;
pub use source::{check_location_folder, check_new_source, check_source, check_source_in, set_up, set_up_anyway};

/// Files changed more recently than this are still being written, maybe: they are indexed by a later scan
const SETTLE_SECONDS: i64 = 10;
/// Database changes per transaction: other changes get a turn in between
const BATCH: usize = 500;
/// Skipped items listed in a scan report
const MAX_REPORTED: usize = 200;
/// A file in the folder of every folder space, holding the space's id: written when the space is created (and by a scan
/// when it is missing). A folder without it that is suddenly empty is a disk or share that isn't mounted, not one whose
/// items were all deleted; and nothing is written into a space's folder unless it holds this space's (fsops/), so
/// another disk mounted at the same place, with a folder of the same name, is left alone.
pub const MARKER: &str = ".thirtyfile-space";

/// The space id in the marker of the space folder `root`; None when there is none. Only an ordinary file is read, and
/// only its start: a link, a named pipe or a device put there instead is no marker.
pub fn space_marker(root: &crate::beneath::Pinned) -> std::io::Result<Option<String>> {
    use std::io::Read;
    let file = match root.join(MARKER)?.open_file() {
        Ok(f) => f,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => return Ok(None),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut b = Vec::new();
    file.take(MAX_MARKER).read_to_end(&mut b)?;
    let id = String::from_utf8_lossy(&b).trim().to_string();
    // A space whose own files are kept elsewhere (state.rs): its marker isn't in its folder, so it tells only that the
    // files are the space's. The folder has to be the one the space showed (another disk mounted in its place isn't)
    if let Some(overlay) = root.overlay()
        && let Some(known) = known_root(&overlay.drive)
        && folder_identity(root).is_some_and(|now| now != known)
    {
        return Ok(None);
    }
    Ok(Some(id))
}

/// Bytes of a space's marker read at most (it holds a space id)
const MAX_MARKER: u64 = 4096;

/// A path below the folder of the space `drive`, looked up (`pin`) only when it is used: long lists of them keep no
/// folder open
#[derive(Clone, Debug)]
pub struct Below {
    pub root: std::path::PathBuf,
    pub drive: String,
    pub rel: String,
}

impl Below {
    pub fn new(root: impl Into<std::path::PathBuf>, drive: impl Into<String>, rel: impl Into<String>) -> Below {
        Below { root: root.into(), drive: drive.into(), rel: rel.into() }
    }

    /// In the space's own folder, which must hold its marker (`open_space`)
    pub fn pin(&self) -> std::io::Result<crate::beneath::Pinned> {
        open_space(&self.root, &self.drive, false)?.join(&self.rel)
    }
}

/// The folder of the space `drive_id` at `root`, opened, for reading what is in it. Someone who can write where the
/// folder is could put another folder, or a link to one, in its place; what is read through the result is in the
/// folder whose marker was checked. It must hold the space's marker; a read-only space's folder may have none (the
/// marker can't always be written there), but never another space's.
pub fn open_space(root: &Path, drive_id: &str, read_only: bool) -> std::io::Result<crate::beneath::Pinned> {
    let pinned = crate::beneath::Pinned::root(root)?;
    match space_marker(&pinned)? {
        Some(id) if id == drive_id => Ok(pinned),
        // Without the marker, only the folder last recognised (when it is known): not another one put in its place
        None if read_only && known_root(drive_id).is_none_or(|known| folder_identity(&pinned) == Some(known)) => Ok(pinned),
        _ => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "not the space's folder")),
    }
}

/// The identity of each folder space's folder as scans last recognised it, for reads that can't look it up
static KNOWN_ROOTS: crate::sync::Mutex<Option<HashMap<String, (i64, i64)>>> = crate::sync::Mutex::new(None);

fn known_root(drive_id: &str) -> Option<(i64, i64)> {
    KNOWN_ROOTS.lock().as_ref().and_then(|m| m.get(drive_id).copied())
}

fn remember_root(drive_id: &str, identity: (i64, i64)) {
    KNOWN_ROOTS.lock().get_or_insert_with(HashMap::new).insert(drive_id.to_string(), identity);
}

/// The file system identity (device, inode) of an opened folder; None where the system has none
pub(crate) fn folder_identity(root: &crate::beneath::Pinned) -> Option<(i64, i64)> {
    std::fs::metadata(root.as_path()).ok().map(|m| identity(&m)).filter(|(_, ino)| *ino != 0)
}

/// Records the identity of a space's folder: when it is chosen, and when it is found holding the space's marker
pub(crate) async fn record_root(conn: &mut sqlx::SqliteConnection, drive_id: &str, identity: Option<(i64, i64)>) -> AppResult<()> {
    let Some((dev, ino)) = identity else { return Ok(()) };
    sqlx::query("UPDATE drives SET source_dev = ?, source_ino = ? WHERE id = ? AND (source_dev IS NOT ? OR source_ino IS NOT ?)")
        .bind(dev)
        .bind(ino)
        .bind(drive_id)
        .bind(dev)
        .bind(ino)
        .execute(conn)
        .await?;
    remember_root(drive_id, (dev, ino));
    Ok(())
}

/// Gives the folder `source` of a new space `drive_id` the space's marker, replacing one left by a deleted space (a
/// folder another space uses can't be chosen: `check_new_source`)
pub(crate) fn mark_space(source: &Path, drive_id: &str) -> std::io::Result<()> {
    let marker = crate::beneath::Pinned::root(source)?.join(MARKER)?;
    match std::fs::remove_file(marker.as_path()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    crate::beneath::write_new(&marker, drive_id.as_bytes())
}

/// Gives a space that was read-only and may be changed again its marker, which it may never have had (its folder
/// couldn't be written to) and without which nothing is changed: when the folder is still the one the space showed
pub(crate) async fn mark_opened_up(conn: &mut SqliteConnection, drive_id: &str, source: &Path) -> AppResult<()> {
    let (dev, ino): (Option<i64>, Option<i64>) = sqlx::query_as("SELECT source_dev, source_ino FROM drives WHERE id = ?").bind(drive_id).fetch_one(conn).await?;
    let Ok(root) = crate::beneath::Pinned::root(source) else { return Ok(()) };
    if folder_identity(&root) == dev.zip(ino)
        && space_marker(&root).is_ok_and(|id| id.is_none())
        && let Err(e) = root.join(MARKER).and_then(|m| crate::beneath::write_new(&m, drive_id.as_bytes()))
    {
        tracing::warn!("Couldn't write the marker file in {}: {e}", source.display());
    }
    Ok(())
}

/// One item found in the folder
#[derive(Debug, Clone)]
struct Entry {
    /// Path below the space's folder, with '/'
    rel: String,
    parent_rel: String,
    name: String,
    is_dir: bool,
    dev: i64,
    ino: i64,
    size: i64,
    mtime_ns: i64,
    /// When it was created, where the file system tells (`birth_ns`)
    birth_ns: Option<i64>,
    /// Changed within the last few seconds
    settling: bool,
}

/// What a scan did, kept with the space and shown in the Control panel
#[derive(Debug, Default, Clone, Serialize, serde::Deserialize)]
pub struct ScanReport {
    pub at: i64,
    pub added: usize,
    pub changed: usize,
    pub moved: usize,
    pub removed: usize,
    /// Items that couldn't be indexed, with the reason
    pub skipped: Vec<String>,
    pub error: Option<String>,
    /// How long reading the folder and updating the index took (milliseconds)
    #[serde(default)]
    pub read_ms: u64,
    #[serde(default)]
    pub index_ms: u64,
    /// Folders that couldn't be read (paths below the space's folder): what the index has in them stays
    #[serde(skip)]
    unreadable: Vec<String>,
    /// What changes left behind when they stopped halfway (`fsops::is_leftover`)
    #[serde(skip)]
    leftovers: Vec<String>,
}

/// A scan's report (as JSON) as an administrator is shown it: of someone else's personal space (`private`), what the
/// scan did and how many items it skipped (`skipped_count`), but not which
pub fn report_for(mut report: serde_json::Value, private: bool) -> serde_json::Value {
    if private && let Some(skipped) = report.get_mut("skipped").and_then(|s| s.as_array_mut()) {
        let count = skipped.len();
        skipped.clear();
        report["skipped_count"] = count.into();
    }
    report
}

/// What a scan is doing
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum ScanPhase {
    /// Reading the folder
    Reading,
    /// Making the changes it found in the index
    Indexing,
}

/// What folder spaces keep in memory (a part of `AppState`)
#[derive(Default)]
pub struct Memory {
    /// Scans of folder spaces running now, by space
    pub scans: crate::sync::Mutex<std::collections::HashMap<String, ScanProgress>>,
    /// When each folder of a folder space was last read from disk, by id
    pub reads: crate::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    /// Per folder space: the lock a change to it and the index update of a scan take turns with, and the lock scans
    /// of it take one at a time
    pub space_locks: crate::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    pub scan_locks: crate::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    /// Spaces whose scan is asked for again after the one running now (`scan_soon`), and spaces a scheduled scan is
    /// waiting to start for
    pub again: crate::sync::Mutex<HashSet<String>>,
    pub scheduled: crate::sync::Mutex<HashSet<String>>,
}

/// A scan in progress, shown in the Control panel
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ScanProgress {
    pub phase: ScanPhase,
    /// Items read so far
    pub found: usize,
    /// Index changes made so far, and in all
    pub done: usize,
    pub total: usize,
    pub started_at: i64,
}

/// The scan of this space running now, if any
pub fn progress(st: &AppState, drive_id: &str) -> Option<ScanProgress> {
    st.part::<Memory>().scans.lock().get(drive_id).cloned()
}

fn set_progress(st: &AppState, drive_id: &str, f: impl FnOnce(&mut ScanProgress)) {
    let mut map = st.part::<Memory>().scans.lock();
    let p = map.entry(drive_id.to_string()).or_insert_with(|| ScanProgress { phase: ScanPhase::Reading, found: 0, done: 0, total: 0, started_at: now() });
    f(p);
}

/// Removes the progress entry when a scan ends, however it ends
struct ProgressGuard(AppState, String);

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        self.0.part::<Memory>().scans.lock().remove(&self.1);
    }
}

impl ScanReport {
    fn any_change(&self) -> bool {
        self.added + self.changed + self.moved + self.removed > 0
    }
    fn skip(&mut self, what: String) {
        if self.skipped.len() < MAX_REPORTED {
            self.skipped.push(what);
        }
    }
}

/// Names that are never indexed: temporary and bookkeeping files of office programs, operating systems and ThirtyFile
pub(crate) fn ignored(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with("~$")
        || name.starts_with(".~lock")
        || lower.starts_with(".thirtyfile-")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
        || matches!(lower.as_str(), "thumbs.db" | ".ds_store" | "desktop.ini" | ".smbdelete")
        || lower.starts_with(".smbdelete")
}

/// Nanoseconds since 1970 of a file time: before 1970 counts as 1970, and after 2262 (more than an i64 holds) as 2262
fn nanos_since_1970(t: std::time::SystemTime) -> i64 {
    t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

pub(crate) fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified().map_or(0, nanos_since_1970)
}

/// When an item was created (it never changes, also not when the item is renamed or edited); None where the file
/// system doesn't tell
pub(crate) fn birth_ns(meta: &std::fs::Metadata) -> Option<i64> {
    meta.created().ok().map(nanos_since_1970)
}

#[cfg(unix)]
pub(crate) fn identity(meta: &std::fs::Metadata) -> (i64, i64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev() as i64, meta.ino() as i64)
}

#[cfg(not(unix))]
pub(crate) fn identity(_: &std::fs::Metadata) -> (i64, i64) {
    // Without inodes, a move is seen as removing and adding
    (0, 0)
}

/// A file as it was read: its identity, size and modification time
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seen {
    pub dev: i64,
    pub ino: i64,
    pub size: i64,
    pub mtime_ns: i64,
}

pub fn seen(meta: &std::fs::Metadata) -> Seen {
    let (dev, ino) = identity(meta);
    Seen { dev, ino, size: meta.len() as i64, mtime_ns: mtime_ns(meta) }
}

/// What people are told when a file changed while it was copied
pub const CHANGED: &str = "The file changed while it was being copied";

/// Reads a file of a folder into a temp file, hashing it on the way; fails (`Unusable::Changed`) when it changes while
/// it is read
pub fn read_file(root: &crate::beneath::Pinned, rel: &str, tmp: &std::path::Path) -> std::io::Result<(String, Seen)> {
    let file = root.join(rel)?;
    let mut src = file.open_file()?;
    let before = seen(&src.metadata()?);
    let mut out = std::fs::File::create_new(tmp)?;
    let (hash, len) = crate::hashing::copy(&mut src, &mut out)?;
    out.sync_all()?;
    let after = seen(&std::fs::symlink_metadata(file.as_path())?);
    if after != before || len as i64 != before.size {
        return Err(crate::hashing::unusable(crate::hashing::Unusable::Changed, CHANGED));
    }
    Ok((hash, before))
}

/// What `walk` read: the folder's marker and its items
struct Walked {
    marker: Option<String>,
    entries: Vec<Entry>,
}

/// Reads the folder: every item below `root` (or only the items directly in `only`, a path below it), parents
/// before their contents, and the space's marker. Everything is read through the folder opened once, so the marker
/// and the items are those of the same folder, whatever is put in its place meanwhile. Runs on a blocking thread.
fn walk(root: &Path, only: Option<&str>, report: &mut ScanReport, found: Option<&dyn Fn(usize)>) -> std::io::Result<Walked> {
    let mut entries = Vec::new();
    let (_, marker) = walk_each(root, only, report, &mut |_, items| {
        entries.extend(items);
        if let Some(found) = found {
            found(entries.len());
        }
        true
    })?;
    Ok(Walked { marker, entries })
}

/// The Linux mount holding a path. On older kernels the requested mount ID may be unavailable.
#[cfg(target_os = "linux")]
fn mount_id(path: &Path, flags: libc::c_int) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statx>::zeroed();
    let flags = flags | libc::AT_NO_AUTOMOUNT | libc::AT_STATX_DONT_SYNC;
    // SAFETY: path is a NUL-terminated string and stat points to writable storage for the result.
    let result = unsafe { libc::syscall(libc::SYS_statx, libc::AT_FDCWD, path.as_ptr(), flags, libc::STATX_MNT_ID, stat.as_mut_ptr()) };
    if result != 0 {
        return None;
    }
    // SAFETY: statx succeeded and wrote the result.
    let stat = unsafe { stat.assume_init() };
    (stat.stx_mask & libc::STATX_MNT_ID != 0).then_some(stat.stx_mnt_id)
}

/// Whether an item on device `dev` is on another file system mounted inside the space, whose root is on `root_dev`.
/// The same device is the same file system, a bind mount of it included. A different device usually means another
/// file system, but OverlayFS can give files on its own mount different device numbers: when the mounts of the root
/// and of the item are known (`mounts`, asked only then), the same mount keeps the item.
fn mounted_inside(dev: i64, root_dev: i64, mounts: impl FnOnce() -> Option<(u64, u64)>) -> bool {
    dev != root_dev && mounts().is_none_or(|(root, item)| root != item)
}

/// Whether the folder at `item` (not followed if it is a link) is on another file system mounted inside the space whose
/// opened folder is `root` (`mounted_inside`). Only a folder is: a single file mounted inside (a configuration file
/// bound into a container, say) is a file of the folder like the others, and what can't be looked at isn't.
pub(crate) fn another_file_system(root: &Path, item: &Path) -> bool {
    let (Ok(root_meta), Ok(item_meta)) = (std::fs::metadata(root), std::fs::symlink_metadata(item)) else { return false };
    if !item_meta.is_dir() {
        return false;
    }
    #[cfg(target_os = "linux")]
    let mounts = || Some((mount_id(root, 0)?, mount_id(item, libc::AT_SYMLINK_NOFOLLOW)?));
    #[cfg(not(target_os = "linux"))]
    let mounts = || None;
    mounted_inside(identity(&item_meta).0, identity(&root_meta).0, mounts)
}

/// `walk`, handing the items of each folder read to `visit` (the folder's path, its items) instead of keeping them
/// all; `visit` returns false to stop. Returns the folder opened and its marker.
fn walk_each(
    root: &Path,
    only: Option<&str>,
    report: &mut ScanReport,
    visit: &mut dyn FnMut(&str, Vec<Entry>) -> bool,
) -> std::io::Result<(crate::beneath::Pinned, Option<String>)> {
    // Each folder is reached without following a symbolic link on the way (one could replace a folder meanwhile)
    let pinned = crate::beneath::Pinned::root(root)?;
    let root_meta = std::fs::metadata(pinned.as_path())?;
    if !root_meta.is_dir() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "The folder doesn't exist"));
    }
    let (root_dev, _) = identity(&root_meta);
    // The opened root is reached through /proc/self/fd on Linux, so follow that link.
    #[cfg(target_os = "linux")]
    let root_mount = mount_id(pinned.as_path(), 0);
    let marker = space_marker(&pinned)?;
    let settle_after = (now() - SETTLE_SECONDS) as i128 * 1_000_000_000;
    let mut queue = std::collections::VecDeque::from([only.unwrap_or("").to_string()]);
    let mut first = true;
    while let Some(dir_rel) = queue.pop_front() {
        let asked_for = std::mem::take(&mut first);
        let dir = if dir_rel.is_empty() { Ok(pinned.clone()) } else { pinned.join(&dir_rel).and_then(|d| d.dir()) };
        // The folder stays open while its items are read (their paths lead through it)
        let (_open, read) = match dir.and_then(|d| std::fs::read_dir(d.as_path()).map(|r| (d, r))) {
            Ok(r) => r,
            // The folder asked for can't be read at all: nothing can be concluded about what it holds
            Err(e) if asked_for => return Err(e),
            Err(e) => {
                report.skip(format!("{}: {e}", if dir_rel.is_empty() { "/" } else { &dir_rel }));
                report.unreadable.push(dir_rel);
                continue;
            }
        };
        let mut children = Vec::new();
        for item in read.flatten() {
            let Ok(name) = item.file_name().into_string() else {
                report.skip(format!("{}: a name that isn't valid text", show(&dir_rel, &item.file_name().to_string_lossy())));
                continue;
            };
            let rel = if dir_rel.is_empty() { name.clone() } else { format!("{dir_rel}/{name}") };
            if ignored(&name) {
                if crate::fsops::is_leftover(&name) {
                    report.leftovers.push(rel);
                }
                continue;
            }
            if name.chars().any(|c| c.is_control()) {
                report.skip(format!("{rel}: the name contains control characters"));
                continue;
            }
            let path = item.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_symlink() {
                report.skip(format!("{rel}: a symbolic link"));
                continue;
            }
            if !meta.is_dir() && !meta.is_file() {
                continue;
            }
            let (dev, ino) = identity(&meta);
            #[cfg(target_os = "linux")]
            let mounts = || Some((root_mount?, mount_id(&path, libc::AT_SYMLINK_NOFOLLOW)?));
            #[cfg(not(target_os = "linux"))]
            let mounts = || None;
            // Only a folder is another file system's: a single file mounted inside is one of the folder's files
            if meta.is_dir() && mounted_inside(dev, root_dev, mounts) {
                report.skip(format!("{rel}: another file system mounted inside"));
                continue;
            }
            #[cfg(test)]
            let (dev, ino) = if crate::fsops::testing::identities(root) { (dev, ino) } else { (0, 0) };
            let mtime = mtime_ns(&meta);
            children.push(Entry {
                rel: rel.clone(),
                parent_rel: dir_rel.clone(),
                name,
                is_dir: meta.is_dir(),
                dev,
                ino,
                size: if meta.is_dir() { 0 } else { meta.len() as i64 },
                mtime_ns: mtime,
                birth_ns: birth_ns(&meta),
                settling: !meta.is_dir() && (mtime as i128) > settle_after,
            });
        }
        children.sort_by(|a, b| a.name.cmp(&b.name));
        if only.is_none() {
            queue.extend(children.iter().filter(|c| c.is_dir).map(|c| c.rel.clone()));
        }
        if !visit(&dir_rel, children) {
            break;
        }
    }
    Ok((pinned, marker))
}

fn show(dir_rel: &str, name: &str) -> String {
    if dir_rel.is_empty() { name.to_string() } else { format!("{dir_rel}/{name}") }
}

/// A node as the index knows it
#[derive(Debug, Clone, sqlx::FromRow)]
struct Indexed {
    id: String,
    parent_id: Option<String>,
    kind: String,
    fs_path: Option<String>,
    fs_dev: Option<i64>,
    fs_ino: Option<i64>,
    fs_size: Option<i64>,
    fs_mtime_ns: Option<i64>,
    fs_birth_ns: Option<i64>,
}

enum Op {
    Create {
        id: String,
        parent: String,
        e: Entry,
    },
    Update {
        id: String,
        e: Entry,
    },
    /// Records when an unchanged item was created (the index didn't have it yet)
    Birth {
        id: String,
        birth: i64,
    },
    /// First step of a move: a name no other item has, so moves in any order can't collide
    Park {
        id: String,
    },
    Move {
        id: String,
        parent: String,
        e: Entry,
    },
    Remove {
        id: String,
    },
    /// What is below a moved folder (`old`, a path below the space's folder) is below its new path now
    Repath {
        old: String,
        new: String,
    },
}

/// Scans a whole folder space and brings its index up to date (after a scan of it already running, if any)
pub async fn scan(st: &AppState, drive_id: &str) -> AppResult<ScanReport> {
    let lock = scan_lock(st, drive_id);
    let _scanning = lock.lock().await;
    run_scan(st, drive_id).await
}

/// Folders read on one blocking call while the index is brought up to date
const FOLDERS_PER_READ: usize = 64;

/// `scan`, with the space's scan lock already held. It goes through the space's folder one folder at a time, so what
/// it keeps in memory doesn't grow with the space (a million files would otherwise need gigabytes):
/// 1. The folder is read without the space's lock, so uploads and other changes to the space don't wait for a long
///    read, and each folder is compared with what the index has in it: which folders differ.
/// 2. With the space's lock held, each of those is read again and the index brought up to date with it. An item new
///    in a folder that the index has elsewhere (the same file system identity, created at the same time) was moved
///    there; one gone from a folder, and not found elsewhere by then, was removed.
async fn run_scan(st: &AppState, drive_id: &str) -> AppResult<ScanReport> {
    let drive = folder_drive(st, drive_id).await?;
    let root = PathBuf::from(drive.source_path.clone().unwrap_or_default());
    let mut report = ScanReport { at: now(), ..Default::default() };
    // A space on a location: the location's folder must be its own (storage/markers.rs, `LOCATION_MARKER`). Another disk
    // mounted there, with a folder at the same place, would make every item look deleted.
    if let Some(e) = location_unavailable(st, drive_id).await? {
        report.error = Some(e);
        save_report(st, &drive, &report).await?;
        return Ok(report);
    }
    set_progress(st, drive_id, |_| {});
    let _progress = ProgressGuard(st.clone(), drive_id.to_string());
    let started = std::time::Instant::now();

    // 1. Which folders differ from the index
    let compared = match compare(st, &drive, &root, &mut report).await? {
        Ok(c) => c,
        Err(e) => {
            // The folder is gone (an unmounted disk, say): keep the index rather than removing everything
            report.error = Some(format!("Can't read {}: {e}", root.display()));
            save_report(st, &drive, &report).await?;
            return Ok(report);
        }
    };
    report.read_ms = started.elapsed().as_millis() as u64;
    if let Some(e) = not_the_spaces(st, &drive, &root, &compared).await? {
        report.error = Some(e);
        save_report(st, &drive, &report).await?;
        return Ok(report);
    }
    if compared.marker.is_none()
        && let Err(e) = compared.root.join(MARKER).and_then(|m| crate::beneath::write_new(&m, drive.id.as_bytes()))
    {
        tracing::debug!("Couldn't write the marker file in {}: {e}", root.display());
    }

    // 2. The index brought up to date, folder by folder; first, what changes that didn't finish left on disk is put
    // back (fsops/journal.rs), so it isn't taken for removed
    let indexing = std::time::Instant::now();
    let journal = {
        let root = compared.root.clone();
        tokio::task::spawn_blocking(move || crate::fsops::journal_pending(&root)).await.map_err(AppError::internal)?
    };
    if !compared.differing.is_empty() || journal {
        let _changing = drive_lock(st, &drive.id).lock_owned().await;
        if journal {
            crate::fsops::recover(st, &drive.id, &compared.root).await?;
        }
        if !compared.differing.is_empty() {
            // Through the folder read and checked, not its path again (something else could be there by now)
            let checked = compared.root.as_path().to_path_buf();
            update_index(st, &drive, &checked, compared.differing, compared.any_gone, &mut report).await?;
        }
    }
    crate::fsops::clean_trash(st, &drive.id, &root).await?;
    // In the folder read (whose marker was checked)
    let leftovers: Vec<crate::beneath::Pinned> = report.leftovers.iter().filter_map(|rel| compared.root.join(rel).ok()).collect();
    if !leftovers.is_empty() {
        tokio::task::spawn_blocking(move || crate::fsops::clean_leftovers(leftovers, crate::fsops::TRASH_GRACE)).await.map_err(AppError::internal)?;
    }
    crate::versions::clean_folder(st, &drive.id, &root).await?;
    report.index_ms = indexing.elapsed().as_millis() as u64;
    if report.read_ms + report.index_ms > 10_000 {
        tracing::info!(
            "Scanned the folder space {}: {} items read in {} s, index updated in {} s",
            drive.name,
            compared.found,
            report.read_ms / 1000,
            report.index_ms / 1000
        );
    }
    finish(st, &drive, &report).await?;
    Ok(report)
}

/// Why the folder read isn't the space's, so the index is kept as it is: None when it is. An empty folder where the
/// index has items is what a disk or share that isn't mounted looks like (its mount point is an empty folder): only a
/// folder that has the marker is really empty.
async fn not_the_spaces(st: &AppState, drive: &Drive, root: &Path, compared: &Compared) -> AppResult<Option<String>> {
    if compared.marker.as_ref().is_some_and(|id| *id != drive.id) {
        // Another space's folder: a different disk mounted at the same place, say
        return Ok(Some(format!(
            "{} holds another space's .thirtyfile-space file: if a different disk is mounted there, mount the right one and check again.",
            root.display()
        )));
    }
    let marked = compared.marker.is_some();
    let (has_items,): (bool,) =
        sqlx::query_as("SELECT EXISTS (SELECT 1 FROM nodes WHERE drive_id = ? AND trashed_at IS NULL AND fs_path IS NOT NULL AND fs_path <> '')")
            .bind(&drive.id)
            .fetch_one(&st.db)
            .await?;
    // The folder's identity, as recorded when it was chosen or last found with its marker. Without the marker, a
    // folder that isn't that one (another put in its place, or a link to one) is never taken for the space's
    let now = folder_identity(&compared.root);
    let (dev, ino): (Option<i64>, Option<i64>) = sqlx::query_as("SELECT source_dev, source_ino FROM drives WHERE id = ?").bind(&drive.id).fetch_one(&st.db).await?;
    let recorded = dev.zip(ino);
    if marked {
        record_root(&mut *st.db.acquire().await?, &drive.id, now).await?;
    } else {
        match (recorded, now) {
            (Some(was), Some(is)) if was != is => {
                return Ok(Some(format!(
                    "{} isn't the space's folder any more, and doesn't hold its .thirtyfile-space file: if another folder or disk is there now, put the right one back and check again.",
                    root.display()
                )));
            }
            (Some(_), _) => remember_root(&drive.id, recorded.unwrap_or_default()),
            // Nothing tells this folder is the space's: an empty space that can be written to always has its marker
            // (written when its folder was chosen), and is left as it is without it
            (None, _) if !has_items && !drive.read_only => {
                return Ok(Some(format!(
                    "{} doesn't hold this space's .thirtyfile-space file: if another folder is there now, put the right one back; to use this folder, choose it again for the space.",
                    root.display()
                )));
            }
            // A read-only space made by an earlier version: this folder is the one from now on
            (None, Some(_)) if !has_items || compared.same_folder => record_root(&mut *st.db.acquire().await?, &drive.id, now).await?,
            _ => {}
        }
    }
    if compared.root_empty && has_items && !marked {
        return Ok(Some(format!(
            "{} is empty, but the space still has items: if it is on a disk or network share that isn't mounted, mount it and check again. To empty the space, delete its items in ThirtyFile.",
            root.display()
        )));
    }
    // Without its marker, the folder is taken for the space's only when it holds an item the index knows by its
    // identity (the marker was deleted, say): another folder put in its place (a link elsewhere) is never indexed
    if has_items && !marked && !compared.same_folder {
        return Ok(Some(format!(
            "{} doesn't hold this space's .thirtyfile-space file, nor the items the space has: if another folder or disk is there now, put the right one back and check again.",
            root.display()
        )));
    }
    Ok(None)
}

/// What reading the whole folder found (`compare`)
struct Compared {
    /// The folder, opened when it was read, and the marker it held
    root: crate::beneath::Pinned,
    marker: Option<String>,
    /// Items found
    found: usize,
    /// The folder itself holds nothing
    root_empty: bool,
    /// An item was found at its indexed path with its indexed identity (or there are no identities to tell by)
    same_folder: bool,
    /// Folders whose items differ from what the index has in them (paths below the space's folder), parents first
    differing: Vec<String>,
    /// Whether an indexed item is gone from where the index has it: only then can an item have moved
    any_gone: bool,
}

/// Reads the space's whole folder without its lock, one folder at a time, comparing each with the index. The inner
/// result is the error of a folder that can't be read at all.
async fn compare(st: &AppState, drive: &Drive, root: &Path, report: &mut ScanReport) -> AppResult<std::io::Result<Compared>> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(String, Vec<Entry>)>(4);
    let (root, id) = (root.to_path_buf(), drive.id.clone());
    // One reader per space: one stuck on a disk that stopped answering keeps its thread until the disk answers, and
    // the scans meanwhile don't start another (over days, they would take every blocking thread of the server)
    let Some(reading) = crate::util::claim(format!("scan-read:{id}")) else {
        return Ok(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the folder still doesn't answer")));
    };
    let walker = tokio::task::spawn_blocking(move || {
        let _reading = reading;
        let mut r = ScanReport::default();
        let res = walk_each(&root, None, &mut r, &mut |rel, items| tx.blocking_send((rel.to_string(), items)).is_ok());
        res.map(|opened| (opened, r))
    });
    let (mut found, mut root_empty, mut matched, mut identities, mut any_gone) = (0, false, false, false, false);
    let mut differing = Vec::new();
    // A disk that stops answering (a stale network mount) ends the scan rather than holding the space: the read stays
    // stuck on its thread, and the next scan tries again
    loop {
        let next = match tokio::time::timeout(scan_stall(), rx.recv()).await {
            Ok(next) => next,
            Err(_) => return Ok(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the folder stopped answering"))),
        };
        let Some((rel, items)) = next else { break };
        if rel.is_empty() {
            root_empty = items.is_empty();
        }
        found += items.len();
        set_progress(st, &id, |p| p.found = found);
        identities |= items.iter().any(|e| e.ino != 0);
        let children = indexed_in(st, drive, &rel).await?;
        let (differ, gone) = differs(children.as_deref(), &items, &mut matched);
        any_gone |= gone;
        if differ {
            differing.push(rel);
        }
    }
    let ((opened, marker), r) = match walker.await.map_err(AppError::internal)? {
        Ok(w) => w,
        Err(e) => return Ok(Err(e)),
    };
    report.skipped = r.skipped;
    report.unreadable = r.unreadable;
    report.leftovers = r.leftovers;
    Ok(Ok(Compared { root: opened, marker, found, root_empty, same_folder: matched || !identities, differing, any_gone }))
}

/// What the index has directly in the folder at `rel`; None when it has no folder there
async fn indexed_in(st: &AppState, drive: &Drive, rel: &str) -> AppResult<Option<Vec<Indexed>>> {
    let Some(folder) = folder_at(st, drive, rel).await? else { return Ok(None) };
    Ok(Some(
        sqlx::query_as(
            "SELECT id, parent_id, kind, fs_path, fs_dev, fs_ino, fs_size, fs_mtime_ns, fs_birth_ns FROM nodes WHERE parent_id = ? AND trashed_at IS NULL",
        )
        .bind(&folder)
        .fetch_all(&st.db)
        .await?,
    ))
}

/// The id of the indexed folder at `rel` ("" for the space's root folder)
async fn folder_at(st: &AppState, drive: &Drive, rel: &str) -> AppResult<Option<String>> {
    if rel.is_empty() {
        return Ok(Some(drive.root_id.clone()));
    }
    let row: Option<(String,)> = sqlx::query_as("SELECT id FROM nodes WHERE drive_id = ? AND fs_path = ? AND kind = 'folder' AND trashed_at IS NULL")
        .bind(&drive.id)
        .bind(rel)
        .fetch_optional(&st.db)
        .await?;
    Ok(row.map(|(id,)| id))
}

/// Whether the items of a folder differ from what the index has in it (`children`; None: it has no folder there), and
/// whether one of those is gone. An item found at its indexed path with its indexed identity sets `matched`.
fn differs(children: Option<&[Indexed]>, items: &[Entry], matched: &mut bool) -> (bool, bool) {
    let Some(children) = children else { return (true, false) };
    let by_path: HashMap<&str, &Indexed> = children.iter().filter_map(|n| n.fs_path.as_deref().map(|p| (p, n))).collect();
    let mut differ = false;
    for e in items {
        match by_path.get(e.rel.as_str()) {
            Some(n) if n.kind == e.kind() => {
                let same = e.dev == n.fs_dev.unwrap_or(-1) && e.ino == n.fs_ino.unwrap_or(-1);
                *matched |= same && e.ino != 0;
                let changed = !same || (!e.is_dir && (e.size != n.fs_size.unwrap_or(-1) || e.mtime_ns != n.fs_mtime_ns.unwrap_or(-1)));
                differ |= (changed && !e.settling) || (!changed && e.birth_ns.is_some_and(|b| n.fs_birth_ns != Some(b)));
            }
            Some(_) => differ = true,
            None => differ |= !e.settling,
        }
    }
    let present: HashMap<&str, &str> = items.iter().map(|e| (e.rel.as_str(), e.kind())).collect();
    // Gone, or the other kind now
    let gone = children.iter().any(|n| n.fs_path.as_deref().is_some_and(|p| !p.is_empty() && present.get(p).is_none_or(|k| *k != n.kind)));
    (differ || gone, gone)
}

/// Brings the index up to date with the folders `differing` (parents first), with the space's lock held: each is read
/// again, a few at a time, and its changes made. Items gone from one are removed once all of them were gone through
/// (one may have moved to a folder further on).
/// `may_move`: whether an item may have moved (something was gone when the folder was read); else new items aren't looked
/// for elsewhere in the index, which saves a query per item when a large folder is scanned the first time.
async fn update_index(st: &AppState, drive: &Drive, root: &Path, differing: Vec<String>, may_move: bool, report: &mut ScanReport) -> AppResult<()> {
    set_progress(st, &drive.id, |p| {
        p.phase = ScanPhase::Indexing;
        p.total = differing.len();
    });
    let mut gone: Vec<(String, String)> = Vec::new();
    let mut pending = Vec::new();
    for chunk in differing.chunks(FOLDERS_PER_READ) {
        // Read again, now that nothing else changes the space
        let (root, rels) = (root.to_path_buf(), chunk.to_vec());
        // With the space's lock held: a disk that stops answering ends the scan (and lets the space go)
        let key = format!("scan of {}", drive.id);
        let read = crate::util::blocking_within(key, scan_stall(), move || {
            rels.into_iter()
                .map(|rel| {
                    let mut r = ScanReport::default();
                    let w = walk(&root, Some(&rel), &mut r, None);
                    (rel, w.map(|w| w.entries), r)
                })
                .collect::<Vec<_>>()
        })
        .await
        .ok_or_else(|| AppError::new(axum::http::StatusCode::SERVICE_UNAVAILABLE, "The space's folder stopped answering"))?;
        for (rel, items, r) in read {
            for s in r.skipped {
                report.skip(s);
            }
            // (can't be read now: what the index has in it stays)
            let Ok(items) = items else { continue };
            let mut folder = folder_at(st, drive, &rel).await?;
            // Made by changes not made yet (a new folder in a folder gone through just before)
            if folder.is_none() && !pending.is_empty() {
                {
                    let removed = apply(st, drive, std::mem::take(&mut pending), report).await?;
                    report.removed += removed;
                }
                folder = folder_at(st, drive, &rel).await?;
            }
            let Some(folder) = folder else {
                report.skip(format!("{}: its folder couldn't be indexed", if rel.is_empty() { "/" } else { &rel }));
                continue;
            };
            let (ops, left) = reconcile(st, drive, &folder, items, may_move, report).await?;
            pending.extend(ops);
            gone.extend(left);
            // The changes of several folders together, a batch per transaction
            if pending.len() >= 10 * BATCH {
                {
                    let removed = apply(st, drive, std::mem::take(&mut pending), report).await?;
                    report.removed += removed;
                }
            }
            set_progress(st, &drive.id, |p| p.done += 1);
        }
    }
    {
        let removed = apply(st, drive, pending, report).await?;
        report.removed += removed;
    }
    remove_gone(st, drive, root, gone, report).await
}

/// The changes that make the index's folder `folder` hold what `items` (read from its folder) says; and the items of
/// it that are gone from there, which may have moved elsewhere: (id, path)
async fn reconcile(
    st: &AppState,
    drive: &Drive,
    folder: &str,
    items: Vec<Entry>,
    may_move: bool,
    report: &mut ScanReport,
) -> AppResult<(Vec<Op>, Vec<(String, String)>)> {
    let children: Vec<Indexed> = sqlx::query_as(
        "SELECT id, parent_id, kind, fs_path, fs_dev, fs_ino, fs_size, fs_mtime_ns, fs_birth_ns FROM nodes WHERE parent_id = ? AND trashed_at IS NULL",
    )
    .bind(folder)
    .fetch_all(&st.db)
    .await?;
    let by_path: HashMap<&str, &Indexed> = children.iter().filter_map(|n| n.fs_path.as_deref().map(|p| (p, n))).collect();
    let present: HashMap<String, &'static str> = items.iter().map(|e| (e.rel.clone(), e.kind())).collect();
    let mut ops = Vec::new();
    // A path that holds the other kind now (a file replaced by a folder of the same name): the item goes first
    let mut kind_changed = HashSet::new();
    for n in &children {
        if let Some(p) = n.fs_path.as_deref()
            && present.get(p).is_some_and(|k| *k != n.kind)
        {
            kind_changed.insert(n.id.clone());
            ops.push(Op::Remove { id: n.id.clone() });
        }
    }
    // New items that the index has elsewhere by their identity: moved here, when their old path is gone
    let new: Vec<&Entry> =
        items.iter().filter(|e| may_move && !e.settling && e.ino != 0 && by_path.get(e.rel.as_str()).is_none_or(|n| kind_changed.contains(&n.id))).collect();
    let mut moves = moved_here(st, drive, &new, &present).await?;
    let mut moved = HashSet::new();
    for e in items {
        match by_path.get(e.rel.as_str()) {
            Some(n) if !kind_changed.contains(&n.id) => {
                let changed = e.dev != n.fs_dev.unwrap_or(-1)
                    || e.ino != n.fs_ino.unwrap_or(-1)
                    || (!e.is_dir && (e.size != n.fs_size.unwrap_or(-1) || e.mtime_ns != n.fs_mtime_ns.unwrap_or(-1)));
                if changed && !e.settling {
                    if !e.is_dir {
                        report.changed += 1;
                    }
                    ops.push(Op::Update { id: n.id.clone(), e });
                } else if let Some(birth) = e.birth_ns.filter(|b| !changed && n.fs_birth_ns != Some(*b)) {
                    ops.push(Op::Birth { id: n.id.clone(), birth });
                }
            }
            _ if e.settling => {}
            _ => match moves.remove(&e.rel) {
                Some(n) => {
                    report.moved += 1;
                    moved.insert(n.id.clone());
                    ops.push(Op::Park { id: n.id.clone() });
                    // What is in a moved folder is at new paths too
                    let old = n.fs_path.clone().unwrap_or_default();
                    let folder_moved = e.is_dir.then(|| (old, e.rel.clone()));
                    ops.push(Op::Move { id: n.id, parent: folder.to_string(), e });
                    if let Some((old, new)) = folder_moved {
                        ops.push(Op::Repath { old, new });
                    }
                }
                None => {
                    report.added += 1;
                    ops.push(Op::Create { id: new_id(), parent: folder.to_string(), e });
                }
            },
        }
    }
    let gone = children
        .into_iter()
        .filter(|n| !kind_changed.contains(&n.id) && !moved.contains(&n.id))
        .filter_map(|n| n.fs_path.filter(|p| !p.is_empty() && !present.contains_key(p.as_str())).map(|p| (n.id, p)))
        .collect();
    Ok((ops, gone))
}

/// Of the items `new` in a folder, those the index has elsewhere by their identity, whose old path is gone (not in
/// `present`, the folder read, nor on the disk any more): moved here, by their path here. An item at two paths (a hard
/// link) stays where it is.
async fn moved_here(st: &AppState, drive: &Drive, new: &[&Entry], present: &HashMap<String, &'static str>) -> AppResult<HashMap<String, Indexed>> {
    let mut moves: HashMap<String, Indexed> = HashMap::new();
    for e in new {
        let found: Vec<Indexed> = sqlx::query_as(
            "SELECT id, parent_id, kind, fs_path, fs_dev, fs_ino, fs_size, fs_mtime_ns, fs_birth_ns FROM nodes
             WHERE fs_dev = ? AND fs_ino = ? AND drive_id = ? AND trashed_at IS NULL",
        )
        .bind(e.dev)
        .bind(e.ino)
        .bind(&drive.id)
        .fetch_all(&st.db)
        .await?;
        if let Some(n) =
            found.into_iter().find(|n| n.kind == e.kind() && same_item(n, e) && n.fs_path.as_deref().is_some_and(|p| p != e.rel && !present.contains_key(p)))
        {
            moves.insert(e.rel.clone(), n);
        }
    }
    if !moves.is_empty() {
        let root = drive.source_path.clone().unwrap_or_default();
        let old: Vec<(String, String, i64, i64)> =
            moves.iter().map(|(rel, n)| (rel.clone(), n.fs_path.clone().unwrap_or_default(), n.fs_dev.unwrap_or(0), n.fs_ino.unwrap_or(0))).collect();
        let still: HashSet<String> = tokio::task::spawn_blocking(move || {
            let Ok(top) = crate::beneath::Pinned::root(Path::new(&root)) else { return HashSet::new() };
            old.into_iter()
                .filter(|(_, path, dev, ino)| top.join(path).ok().and_then(|p| crate::fsops::stat(p.as_path()).ok()).is_some_and(|s| (s.dev, s.ino) == (*dev, *ino)))
                .map(|(rel, ..)| rel)
                .collect()
        })
        .await
        .map_err(AppError::internal)?;
        moves.retain(|rel, _| !still.contains(rel));
    }
    Ok(moves)
}

/// Removes what was gone from its folder and wasn't found elsewhere by then: still at its old path in the index, and
/// not on the disk there (or another file system mounted there). Only the topmost of them: what is in them goes with
/// them.
async fn remove_gone(st: &AppState, drive: &Drive, root: &Path, mut gone: Vec<(String, String)>, report: &mut ScanReport) -> AppResult<()> {
    gone.sort_by(|a, b| a.1.cmp(&b.1));
    let mut ops = Vec::new();
    let mut last_removed: Option<String> = None;
    for (id, path) in gone {
        if last_removed.as_deref().is_some_and(|up| path.strip_prefix(up).is_some_and(|rest| rest.starts_with('/'))) {
            continue;
        }
        // Still this space's, at that path (a change may have moved it to another space meanwhile)
        let now: Option<(Option<String>,)> = sqlx::query_as("SELECT fs_path FROM nodes WHERE id = ? AND drive_id = ? AND trashed_at IS NULL")
            .bind(&id)
            .bind(&drive.id)
            .fetch_optional(&st.db)
            .await?;
        if now.is_none_or(|(p,)| p.as_deref() != Some(path.as_str())) {
            continue;
        }
        let (root, rel) = (root.to_path_buf(), path.clone());
        // (a folder another file system is mounted on now isn't the space's any more: it goes from the index)
        let there = tokio::task::spawn_blocking(move || {
            crate::beneath::Pinned::root(&root)
                .is_ok_and(|top| top.join(&rel).is_ok_and(|p| std::fs::symlink_metadata(p.as_path()).is_ok() && !another_file_system(top.as_path(), p.as_path())))
        })
        .await
        .map_err(AppError::internal)?;
        if there {
            continue;
        }
        ops.push(Op::Remove { id });
        last_removed = Some(path);
    }
    {
        let removed = apply(st, drive, ops, report).await?;
        report.removed += removed;
    }
    Ok(())
}

/// How long a scan waits for the next folder read before it gives up (a stale network mount)
fn scan_stall() -> std::time::Duration {
    std::time::Duration::from_secs(if cfg!(test) { 2 } else { 300 })
}

/// New items a folder opened on the web is brought up to date with at most, during the request: more (a large copy
/// made on the server) are left to a scan in the background, and the listing shows the index as it is meanwhile
const SYNC_NEW_LIMIT: usize = 2000;

/// A folder opened again within this long isn't read again: what changed on the server shows at the next opening
/// after that (or the next scan)
const REREAD_AFTER: std::time::Duration = std::time::Duration::from_secs(5);
/// How long opening a folder waits for its disk before showing the index as it is
const OPEN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// How long bringing a folder up to date otherwise (the watcher, a WebDAV name check) waits for its disk
const SYNC_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Tests: every folder counts as not read for a while
#[cfg(test)]
pub fn forget_reads(st: &AppState) {
    st.part::<Memory>().reads.lock().clear();
}

/// A folder of a folder space is opened (listed on the web, or over WebDAV): new and changed items on the server show
/// right away, unless finding them would keep whoever opened it waiting. It isn't read when its space is watched for
/// changes (they are in the index already), when it was read a moment ago, while a change or scan holds its space (a
/// copy of a large folder into it, say), or when its disk doesn't answer within a few seconds: the listing then shows
/// the index as it is.
pub async fn sync_opened(st: &AppState, folder: &Node) {
    if watched(st, folder.drive()) || st.part::<Memory>().reads.lock().get(&folder.id).is_some_and(|t| t.elapsed() < REREAD_AFTER) {
        return;
    }
    if let Err(e) = try_sync_folder(st, folder, false).await {
        tracing::warn!("Couldn't check the folder \"{}\" for changes: {}", folder.name, e.message);
    }
}

/// Brings one folder of a folder space up to date (a change was seen in it): new and changed items right away.
/// Anything that disappeared may have moved elsewhere, which only a scan of the whole space can tell, so that runs in
/// the background.
pub async fn sync_folder(st: &AppState, folder: &Node) {
    if let Err(e) = try_sync_folder(st, folder, true).await {
        tracing::warn!("Couldn't check the folder \"{}\" for changes: {}", folder.name, e.message);
    }
}

/// `wait`: for the space's lock and its disk; else the folder is left as the index has it when either is busy
async fn try_sync_folder(st: &AppState, folder: &Node, wait: bool) -> AppResult<()> {
    let (Some(rel), true) = (folder.fs_path.clone(), folder.is_folder()) else { return Ok(()) };
    let drive = folder_drive(st, folder.drive()).await?;
    // Takes turns with changes from the web and with scans updating the index (both hold the lock only briefly: a
    // scan reads the folder without it), so a change seen here is never skipped
    let lock = drive_lock(st, &drive.id);
    let _scanning = if wait {
        lock.lock_owned().await
    } else {
        match lock.try_lock_owned() {
            Ok(l) => l,
            Err(_) => return Ok(()),
        }
    };
    let root = PathBuf::from(drive.source_path.clone().unwrap_or_default());
    let mut report = ScanReport::default();
    let read_at = std::time::Instant::now();
    let entries = {
        let rel = rel.clone();
        let mut r = ScanReport::default();
        // On a blocking thread, within a time limit: a disk that doesn't answer leaves the index as it is
        let key = format!("read of a folder in {}", drive.id);
        let Some(res) = crate::util::blocking_within(key, if wait { SYNC_WAIT } else { OPEN_WAIT }, move || walk(&root, Some(&rel), &mut r, None)).await else {
            return Ok(());
        };
        match res {
            // Only the space's own folder (a scan looks at one without its marker)
            Ok(w) if w.marker.as_deref() == Some(drive.id.as_str()) => w.entries,
            Ok(_) => {
                drop(_scanning);
                scan_later(st, &drive.id);
                return Ok(());
            }
            Err(_) => return Ok(()),
        }
    };
    let mut indexed: Vec<Indexed> = sqlx::query_as(
        "SELECT id, parent_id, kind, fs_path, fs_dev, fs_ino, fs_size, fs_mtime_ns, fs_birth_ns FROM nodes WHERE (parent_id = ?1 OR id = ?1) AND trashed_at IS NULL",
    )
    .bind(&folder.id)
    .fetch_all(&st.db)
    .await?;
    // New items that already exist elsewhere in the space were moved here: leave them to the full scan. So are many
    // new items (a large copy made on the server): finding them all would keep whoever opened the folder waiting
    let known: HashSet<&str> = indexed.iter().filter_map(|n| n.fs_path.as_deref()).collect();
    let new: Vec<&Entry> = entries.iter().filter(|e| !known.contains(e.rel.as_str())).collect();
    if new.len() > SYNC_NEW_LIMIT {
        drop(_scanning);
        scan_later(st, &drive.id);
        return Ok(());
    }
    let mut moved_in = false;
    for e in new.iter().filter(|e| e.ino != 0) {
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM nodes WHERE drive_id = ? AND fs_dev = ? AND fs_ino = ? AND trashed_at IS NULL")
            .bind(&drive.id)
            .bind(e.dev)
            .bind(e.ino)
            .fetch_one(&st.db)
            .await?;
        if n > 0 {
            moved_in = true;
            break;
        }
    }
    // Paths above this folder aren't part of this look: the planner must not treat them as gone
    indexed.retain(|n| n.parent_id.as_deref() == Some(folder.id.as_str()) || n.id == folder.id);
    let ops = plan(&drive, &indexed, &entries, false, &mut report);
    let gone = ops.iter().any(|op| matches!(op, Op::Remove { .. })) || moved_in || report.removed > 0;
    // Removals wait for the full scan (the item may have moved elsewhere), except where the path now holds the other
    // kind (a file replaced by a folder of the same name): the new item needs its place
    let present: HashSet<&str> = entries.iter().map(|e| e.rel.as_str()).collect();
    let replaced: HashSet<&str> = indexed.iter().filter(|n| n.fs_path.as_deref().is_some_and(|p| present.contains(p))).map(|n| n.id.as_str()).collect();
    let ops: Vec<Op> = if moved_in {
        // Something came from elsewhere: the full scan works out the whole picture
        Vec::new()
    } else {
        ops.into_iter().filter(|op| !matches!(op, Op::Remove { id } if !replaced.contains(id.as_str()))).collect()
    };
    let changed = !ops.is_empty();
    if let Err(e) = apply(st, &drive, ops, &mut report).await.map(|_| ()) {
        drop(_scanning);
        scan_later(st, &drive.id);
        return Err(e);
    }
    if changed {
        refresh_usage(st, &drive).await?;
    }
    drop(_scanning);
    {
        let mut reads = st.part::<Memory>().reads.lock();
        reads.retain(|_, t| t.elapsed() < REREAD_AFTER);
        reads.insert(folder.id.clone(), read_at);
    }
    // Something went away (or came from elsewhere in the space): a scan works out where, also when one is running now
    // (it may have read this folder before the change)
    if gone {
        scan_soon(st, &drive.id);
    }
    Ok(())
}

/// Folder spaces were added, changed or removed: file system watching follows right away
pub fn spaces_changed(st: &AppState) {
    #[cfg(target_os = "linux")]
    crate::watch::spaces_changed(st);
    #[cfg(not(target_os = "linux"))]
    let _ = st;
}

/// Starts a full scan in the background unless one is running. The lock is taken before the task starts, so a scan
/// asked for afterwards waits for this one instead of possibly running first
pub fn scan_later(st: &AppState, drive_id: &str) {
    let Ok(scanning) = scan_lock(st, drive_id).try_lock_owned() else { return };
    let (st, id) = (st.clone(), drive_id.to_string());
    tokio::spawn(async move {
        let _scanning = scanning;
        if let Err(e) = run_scan(&st, &id).await {
            tracing::warn!("Scanning a folder space failed: {}", e.message);
        }
    });
}

/// Starts a full scan in the background, or, when one is running, another once it is done: asked for any number of
/// times meanwhile (the watcher's queue overflowing again and again), only that one more
pub fn scan_soon(st: &AppState, drive_id: &str) {
    if !st.part::<Memory>().again.lock().insert(drive_id.to_string()) {
        return;
    }
    let (st, id) = (st.clone(), drive_id.to_string());
    tokio::spawn(async move {
        let _scanning = scan_lock(&st, &id).lock_owned().await;
        st.part::<Memory>().again.lock().remove(&id);
        if let Err(e) = run_scan(&st, &id).await {
            tracing::warn!("Scanning a folder space failed: {}", e.message);
        }
    });
}

/// Scheduled scans running at once: each space's scan in a task of its own, so one whose disk stops answering doesn't
/// hold up the others
static SCHEDULED_SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// Spaces watched for changes are scanned this many times less often than the interval set in the Control panel
const WATCHED_SCAN_FACTOR: i64 = 4;

fn watched(st: &AppState, drive_id: &str) -> bool {
    #[cfg(target_os = "linux")]
    return crate::watch::is_watched(st, drive_id);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (st, drive_id);
        false
    }
}

/// The actual discovery policy, shared by the scanner and the administrator's space list. Zero disables scheduled
/// scans, but refresh-on-open still works for spaces without reliable watching.
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct FolderChanges {
    pub watching: bool,
    pub scan_minutes: i64,
}

pub fn changes(st: &AppState, drive_id: &str) -> FolderChanges {
    let watching = watched(st, drive_id);
    let minutes = st.system.read().scan_minutes;
    FolderChanges { watching, scan_minutes: if watching { minutes.saturating_mul(WATCHED_SCAN_FACTOR) } else { minutes } }
}

fn scan_due(st: &AppState, drive_id: &str, last: i64, at: i64) -> bool {
    let minutes = changes(st, drive_id).scan_minutes;
    minutes > 0 && last <= at.saturating_sub(minutes.saturating_mul(60))
}

/// Scans every folder space whose last scan is older than the interval set in the Control panel (0 = never)
pub fn spawn_scanner(st: AppState) {
    let first = st.clone();
    tokio::spawn(async move { scan_never_scanned(&first).await });
    crate::util::supervise("scanner", move |_| scan_due_spaces(st.clone()));
}

/// Folder spaces never scanned (shown by single-user mode before the server started, or made just before it stopped)
/// are read now rather than at the first regular scan: once a space is watched, opening its folders doesn't read them
/// (`sync_opened`), so it would look empty until then
async fn scan_never_scanned(st: &AppState) {
    match sqlx::query_as::<_, (String,)>("SELECT id FROM drives WHERE mode = 'folder' AND disabled = 0 AND last_scan_at IS NULL").fetch_all(&st.db).await {
        Ok(spaces) => {
            for (id,) in spaces {
                scan_later(st, &id);
            }
        }
        Err(e) => tracing::warn!("Couldn't list the folder spaces never scanned: {e}"),
    }
}

async fn scan_due_spaces(st: AppState) {
    {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let minutes = st.system.read().scan_minutes;
            if minutes <= 0 {
                continue;
            }
            let due: Vec<(String, i64)> =
                match sqlx::query_as("SELECT id, COALESCE(last_scan_at, 0) FROM drives WHERE mode = 'folder' AND disabled = 0 AND COALESCE(last_scan_at, 0) <= ?")
                    .bind(now() - minutes * 60)
                    .fetch_all(&st.db)
                    .await
                {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::warn!("Couldn't list folder spaces to scan: {e}");
                        continue;
                    }
                };
            for (id, last) in due {
                // Watched spaces only need the regular scan for what watching can miss; one already waiting or
                // running isn't started again
                if !scan_due(&st, &id, last, now()) || !st.part::<Memory>().scheduled.lock().insert(id.clone()) {
                    continue;
                }
                let st = st.clone();
                tokio::spawn(async move {
                    if let Ok(_turn) = SCHEDULED_SCANS.acquire().await
                        && let Err(e) = scan(&st, &id).await
                    {
                        tracing::warn!("Scanning a folder space failed: {}", e.message);
                    }
                    st.part::<Memory>().scheduled.lock().remove(&id);
                });
            }
        }
    }
}

/// The lock a change to a folder space and the index update of a scan or sync take turns with
pub(crate) fn drive_lock(st: &AppState, drive_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    st.part::<Memory>().space_locks.lock().entry(drive_id.to_string()).or_default().clone()
}

/// Holds a folder space still while a move switches it over (moves/): no scan updates its index and no change from the
/// web is made meanwhile (both wait). The scan lock first, as everywhere.
pub(crate) async fn hold(st: &AppState, drive_id: &str) -> (tokio::sync::OwnedMutexGuard<()>, tokio::sync::OwnedMutexGuard<()>) {
    let scanning = scan_lock(st, drive_id).lock_owned().await;
    let changing = drive_lock(st, drive_id).lock_owned().await;
    (scanning, changing)
}

/// Scans of a space, one at a time (a scan asked for while one runs waits for it, `scan_later` skips)
fn scan_lock(st: &AppState, drive_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    st.part::<Memory>().scan_locks.lock().entry(drive_id.to_string()).or_default().clone()
}

/// Why the storage location a folder space is on can't be used now (its folder isn't there, or holds another
/// location's marker); None when it can, or the space is on no location
async fn location_unavailable(st: &AppState, drive_id: &str) -> AppResult<Option<String>> {
    let (location,): (Option<String>,) = sqlx::query_as("SELECT location_id FROM drives WHERE id = ?").bind(drive_id).fetch_one(&st.db).await?;
    let Some(location) = location else { return Ok(None) };
    // Within a time limit: a location that doesn't answer mustn't hold up the scans of every other space
    Ok(crate::locations::ping(st, &location).await.err())
}

async fn folder_drive(st: &AppState, drive_id: &str) -> AppResult<Drive> {
    let drive = tree::get_drive(&mut *st.db.acquire().await?, drive_id).await?.ok_or_else(|| AppError::not_found("Space not found"))?;
    if !drive.is_folder() {
        return Err(AppError::bad_request("This space doesn't show a folder"));
    }
    Ok(drive)
}

/// Works out what to change. `full`: the entries are the whole folder, so indexed items not found were removed.
fn plan(drive: &Drive, indexed: &[Indexed], entries: &[Entry], full: bool, report: &mut ScanReport) -> Vec<Op> {
    let by_path: HashMap<&str, &Indexed> = indexed.iter().filter_map(|n| n.fs_path.as_deref().map(|p| (p, n))).collect();
    // Path → kind of what the folder holds now (a map: looking entries up one by one made unchanged scans of large
    // folders quadratic, over five minutes for 200,000 items)
    let present: HashMap<&str, &str> = entries.iter().map(|e| (e.rel.as_str(), e.kind())).collect();
    let (mut missing, kind_changed) = gone_or_changed(indexed, &present);

    let mut ids: HashMap<String, String> = HashMap::new();
    ids.insert(String::new(), drive.root_id.clone());
    for n in indexed {
        if let Some(p) = &n.fs_path
            && !kind_changed.contains(&n.id)
        {
            ids.insert(p.clone(), n.id.clone());
        }
    }
    let mut parks = Vec::new();
    let mut ops = Vec::new();
    let mut moved: HashSet<String> = HashSet::new();
    for id in &kind_changed {
        ops.push(Op::Remove { id: id.clone() });
        report.removed += 1;
    }
    for e in entries {
        let Some(parent) = ids.get(&e.parent_rel).cloned() else {
            report.skip(format!("{}: its folder couldn't be indexed", e.rel));
            continue;
        };
        match by_path.get(e.rel.as_str()) {
            Some(n) if !kind_changed.contains(&n.id) => {
                let changed = e.dev != n.fs_dev.unwrap_or(-1)
                    || e.ino != n.fs_ino.unwrap_or(-1)
                    || (!e.is_dir && (e.size != n.fs_size.unwrap_or(-1) || e.mtime_ns != n.fs_mtime_ns.unwrap_or(-1)));
                if changed && !e.settling {
                    ops.push(Op::Update { id: n.id.clone(), e: e.clone() });
                    if !e.is_dir {
                        report.changed += 1;
                    }
                } else if let Some(birth) = e.birth_ns.filter(|b| !changed && n.fs_birth_ns != Some(*b)) {
                    ops.push(Op::Birth { id: n.id.clone(), birth });
                }
            }
            _ => {
                if e.settling {
                    continue;
                }
                match missing.remove(&(e.dev, e.ino)).filter(|n| n.kind == e.kind() && same_item(n, e)) {
                    Some(n) => {
                        parks.push(Op::Park { id: n.id.clone() });
                        ops.push(Op::Move { id: n.id.clone(), parent, e: e.clone() });
                        ids.insert(e.rel.clone(), n.id.clone());
                        moved.insert(n.id.clone());
                        report.moved += 1;
                    }
                    None => {
                        let id = new_id();
                        ids.insert(e.rel.clone(), id.clone());
                        ops.push(Op::Create { id, parent, e: e.clone() });
                        report.added += 1;
                    }
                }
            }
        }
    }
    let gone = Gone { present: &present, moved: &moved, kind_changed: &kind_changed };
    if full {
        removed_in_full(indexed, &gone, &mut ops, report);
    } else {
        for n in indexed {
            if let Some(path) = n.fs_path.as_deref()
                && !path.is_empty()
                && !present.contains_key(path)
                && !moved.contains(&n.id)
            {
                ops.push(Op::Remove { id: n.id.clone() });
            }
        }
    }
    // Moves first leave their place with a name nobody has, so the order of the moves doesn't matter
    parks.extend(ops);
    parks
}

/// Indexed items whose path is gone (or now holds the other kind), by device and inode: candidates for a move, else
/// removed; and the ids of those whose path holds the other kind now
fn gone_or_changed<'a>(indexed: &'a [Indexed], present: &HashMap<&str, &str>) -> (HashMap<(i64, i64), &'a Indexed>, HashSet<String>) {
    let mut missing: HashMap<(i64, i64), &Indexed> = HashMap::new();
    let mut kind_changed = HashSet::new();
    for n in indexed {
        let Some(path) = n.fs_path.as_deref() else { continue };
        if path.is_empty() {
            continue;
        }
        let kind_differs = present.get(path).is_some_and(|k| *k != n.kind);
        if kind_differs {
            kind_changed.insert(n.id.clone());
        }
        if (!present.contains_key(path) || kind_differs)
            && let (Some(dev), Some(ino)) = (n.fs_dev, n.fs_ino)
            && ino != 0
        {
            missing.insert((dev, ino), n);
        }
    }
    (missing, kind_changed)
}

/// What a plan knows of the items that aren't where the index has them: the paths there are now, the items found
/// elsewhere, and those whose path holds the other kind now
struct Gone<'a> {
    present: &'a HashMap<&'a str, &'a str>,
    moved: &'a HashSet<String>,
    kind_changed: &'a HashSet<String>,
}

/// A scan of the whole folder: indexed items it didn't find were removed. Only the topmost of them is removed (its
/// contents go with it).
fn removed_in_full(indexed: &[Indexed], gone: &Gone<'_>, ops: &mut Vec<Op>, report: &mut ScanReport) {
    let by_id: HashMap<&str, &Indexed> = indexed.iter().map(|n| (n.id.as_str(), n)).collect();
    // Settling files keep their node: they are still there
    for n in indexed {
        let Some(path) = n.fs_path.as_deref() else { continue };
        if path.is_empty() || gone.present.contains_key(path) || gone.moved.contains(&n.id) || gone.kind_changed.contains(&n.id) {
            continue;
        }
        // In a folder that couldn't be read: still there, as far as anyone can tell
        if report.unreadable.iter().any(|d| path.strip_prefix(d.as_str()).is_some_and(|rest| rest.starts_with('/'))) {
            continue;
        }
        // Only the topmost removed item: its contents go with it
        let parent_gone = n
            .parent_id
            .as_ref()
            .and_then(|p| by_id.get(p.as_str()))
            .is_some_and(|x| x.fs_path.as_deref().is_some_and(|pp| !pp.is_empty() && !gone.present.contains_key(pp) && !gone.moved.contains(&x.id)));
        if !parent_gone {
            ops.push(Op::Remove { id: n.id.clone() });
        }
        report.removed += 1;
    }
}

/// Whether an item found at a new path is the indexed one whose path is gone, rather than a new item that got its inode
/// number after it was deleted (ext4 and XFS give them out again): created at the same time, where the file system
/// tells; else, for a file, of the same size and modification time, which moving or renaming it doesn't change. A
/// folder whose creation time isn't known can't be told apart: it counts as removed and added.
fn same_item(n: &Indexed, e: &Entry) -> bool {
    match (n.fs_birth_ns, e.birth_ns) {
        (Some(was), Some(now)) => was == now,
        _ => !e.is_dir && n.fs_size == Some(e.size) && n.fs_mtime_ns == Some(e.mtime_ns),
    }
}

impl Entry {
    fn kind(&self) -> &'static str {
        if self.is_dir { "folder" } else { "file" }
    }
    fn secs(&self) -> i64 {
        self.mtime_ns.div_euclid(1_000_000_000)
    }
}

/// Makes the changes `ops`, a batch per transaction; returns how many items were removed
async fn apply(st: &AppState, drive: &Drive, ops: Vec<Op>, report: &mut ScanReport) -> AppResult<usize> {
    if ops.is_empty() {
        return Ok(0);
    }
    let owner = sqlx::query_as::<_, (i64,)>("SELECT owner_id FROM nodes WHERE id = ?").bind(&drive.root_id).fetch_one(&st.db).await?.0;
    let mut ops = ops.into_iter().peekable();
    let mut removed = 0;
    while ops.peek().is_some() {
        let mut n = 0;
        let mut after = None;
        {
            let _w = st.write_lock.lock().await;
            let mut tx = crate::db::begin_write(&st.db).await?;
            let mut unused = Vec::new();
            while n < BATCH
                && let Some(op) = ops.next()
            {
                n += 1;
                // An item gone from the folder goes with everything in it, and a moved folder takes what is in it to
                // its new path: that may be a lot, so a batch per transaction of its own (the space's lock is held, so
                // nothing else changes the space meanwhile)
                if matches!(op, Op::Remove { .. } | Op::Repath { .. }) {
                    after = Some(op);
                    break;
                }
                unused.extend(apply_one(&mut tx, drive, owner, op).await?);
            }
            tx.commit().await?;
            tree::schedule_blob_removal(st, unused);
        }
        match after {
            Some(Op::Remove { id }) => {
                carry_protection(st, drive, &id, report).await?;
                removed += tree::changes::purge_now(st, &id, &drive.root_id).await?
            }
            Some(Op::Repath { old, new }) => tree::changes::repath_now(st, &drive.id, &old, &new).await?,
            _ => {}
        }
    }
    Ok(removed)
}

/// A folder gone from the disk that was restricted, or had grants of its own, may have been moved where the scan can't
/// tell (without inode numbers, or to another disk): its protection goes to the folder found in the space with its name
/// and creation time, which a move keeps. Without one, the scan report says so, for its owner to restrict it again
/// where it is now: its content must never come back under wider access unnoticed.
async fn carry_protection(st: &AppState, drive: &Drive, gone: &str, report: &mut ScanReport) -> AppResult<()> {
    const SUBTREE: &str = "WITH RECURSIVE sub(id) AS (SELECT ?1 UNION ALL SELECT n.id FROM nodes n JOIN sub ON n.parent_id = sub.id) SELECT id FROM sub";
    let sql = format!(
        "SELECT n.id, n.restricted, n.name, n.fs_birth_ns, n.fs_path FROM nodes n WHERE n.id IN ({SUBTREE}) AND n.kind = 'folder'
           AND (n.restricted OR EXISTS(SELECT 1 FROM grants g WHERE g.node_id = n.id))"
    );
    #[derive(sqlx::FromRow)]
    struct Protected {
        id: String,
        restricted: bool,
        name: String,
        fs_birth_ns: Option<i64>,
        fs_path: Option<String>,
    }
    let protected: Vec<Protected> = sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(gone).fetch_all(&st.db).await?;
    for Protected { id, restricted, name, fs_birth_ns: birth, fs_path: path } in protected {
        let sql = format!(
            "SELECT id FROM nodes WHERE drive_id = ?1 AND kind = 'folder' AND name = ?2 AND fs_birth_ns = ?3 AND trashed_at IS NULL
               AND id NOT IN ({})",
            SUBTREE.replace("?1", "?4")
        );
        let found: Vec<(String,)> = match birth {
            Some(birth) => sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(&drive.id).bind(&name).bind(birth).bind(gone).fetch_all(&st.db).await?,
            None => Vec::new(),
        };
        if found.is_empty() {
            if restricted {
                report.skip(format!(
                    "{}: a restricted folder is gone from the disk. If it was moved, restrict it again where it is now",
                    path.as_deref().unwrap_or(&name)
                ));
            }
            continue;
        }
        let _w = st.write_lock.lock().await;
        let mut tx = crate::db::begin_write(&st.db).await?;
        for (to,) in &found {
            sqlx::query(
                "INSERT OR IGNORE INTO grants (node_id, principal_type, principal_id, role, granted_by, created_at, expires_at)
                 SELECT ?1, principal_type, principal_id, role, granted_by, created_at, expires_at FROM grants WHERE node_id = ?2",
            )
            .bind(to)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
            if restricted {
                sqlx::query("UPDATE nodes SET restricted = 1 WHERE id = ?").bind(to).execute(&mut *tx).await?;
                if let Some(node) = tree::get_node(&mut tx, to).await? {
                    tree::protect_saved(&mut tx, &node).await?;
                }
            }
        }
        tx.commit().await?;
    }
    Ok(())
}

/// Returns content of the content store no longer used (earlier versions of a removed file kept there, say), to remove
/// after the commit
async fn apply_one(conn: &mut SqliteConnection, drive: &Drive, owner: i64, op: Op) -> AppResult<Vec<tree::BlobRef>> {
    match op {
        Op::Create { id, parent, e } => {
            sqlx::query(
                "INSERT INTO nodes (id, owner_id, parent_id, kind, name, size, mime, drive_id, created_at, updated_at,
                                    fs_path, fs_dev, fs_ino, fs_size, fs_mtime_ns, fs_birth_ns, found)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1)",
            )
            .bind(&id)
            .bind(owner)
            .bind(&parent)
            .bind(e.kind())
            .bind(&e.name)
            .bind(e.size)
            .bind(if e.is_dir { String::new() } else { guess_mime(&e.name) })
            .bind(&drive.id)
            .bind(e.secs())
            .bind(e.secs())
            .bind(&e.rel)
            .bind(e.dev)
            .bind(e.ino)
            .bind(e.size)
            .bind(e.mtime_ns)
            .bind(e.birth_ns)
            .execute(&mut *conn)
            .await?;
        }
        Op::Update { id, e } => {
            // The time is the version the editors compare, so it only moves forward
            sqlx::query(
                "UPDATE nodes SET size = ?, updated_at = MAX(?, updated_at + 1), fs_dev = ?, fs_ino = ?, fs_size = ?, fs_mtime_ns = ?, fs_birth_ns = ?
                 WHERE id = ?",
            )
            .bind(e.size)
            .bind(e.secs())
            .bind(e.dev)
            .bind(e.ino)
            .bind(e.size)
            .bind(e.mtime_ns)
            .bind(e.birth_ns)
            .bind(&id)
            .execute(&mut *conn)
            .await?;
        }
        Op::Birth { id, birth } => {
            sqlx::query("UPDATE nodes SET fs_birth_ns = ? WHERE id = ?").bind(birth).bind(&id).execute(&mut *conn).await?;
        }
        Op::Park { id } => {
            sqlx::query("UPDATE nodes SET name = char(1) || id WHERE id = ?").bind(&id).execute(&mut *conn).await?;
        }
        Op::Move { id, parent, e } => {
            sqlx::query(
                "UPDATE nodes SET parent_id = ?, name = ?, mime = ?, size = ?, fs_path = ?, fs_dev = ?, fs_ino = ?, fs_size = ?, fs_mtime_ns = ?,
                                  fs_birth_ns = ?
                 WHERE id = ?",
            )
            .bind(&parent)
            .bind(&e.name)
            .bind(if e.is_dir { String::new() } else { guess_mime(&e.name) })
            .bind(e.size)
            .bind(&e.rel)
            .bind(e.dev)
            .bind(e.ino)
            .bind(e.size)
            .bind(e.mtime_ns)
            .bind(e.birth_ns)
            .bind(&id)
            .execute(&mut *conn)
            .await?;
        }
        // Removed a batch at a time by `apply` (tree/changes.rs): grants, shares and favourites of the removed items go
        // with them, and so do earlier versions from before a file came into the folder, kept in the content store.
        // Paths below a moved folder change a batch at a time as well.
        Op::Remove { .. } | Op::Repath { .. } => {}
    }
    Ok(Vec::new())
}

/// Space used is what the folder holds, its trash included (like `tree::recompute_usage`)
async fn refresh_usage(st: &AppState, drive: &Drive) -> AppResult<()> {
    let _w = st.write_lock.lock().await;
    sqlx::query("UPDATE drives SET used_bytes = (SELECT COALESCE(SUM(size), 0) FROM nodes WHERE drive_id = ?1 AND kind = 'file') WHERE id = ?1")
        .bind(&drive.id)
        .execute(&st.db)
        .await?;
    Ok(())
}

async fn finish(st: &AppState, drive: &Drive, report: &ScanReport) -> AppResult<()> {
    refresh_usage(st, drive).await?;
    save_report(st, drive, report).await?;
    if report.any_change() {
        let _w = st.write_lock.lock().await;
        let detail = format!("{} added, {} changed, {} moved, {} removed", report.added, report.changed, report.moved, report.removed);
        sqlx::query("INSERT INTO activity (at, user_id, username, drive_id, node_id, node_name, action, detail) VALUES (?, NULL, '', ?, ?, '', 'scan', ?)")
            .bind(now())
            .bind(&drive.id)
            .bind(&drive.root_id)
            .bind(detail)
            .execute(&st.db)
            .await?;
    }
    Ok(())
}

async fn save_report(st: &AppState, drive: &Drive, report: &ScanReport) -> AppResult<()> {
    let _w = st.write_lock.lock().await;
    sqlx::query("UPDATE drives SET last_scan_at = ?, scan_report = ? WHERE id = ?")
        .bind(report.at)
        .bind(serde_json::to_string(report).unwrap())
        .bind(&drive.id)
        .execute(&st.db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
