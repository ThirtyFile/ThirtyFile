//! Watching folder spaces on local disks (Linux inotify), so changes made outside ThirtyFile show up within seconds
//! instead of at the next regular scan.
//!
//! - Each folder of the space is watched; a changed folder is checked (`folders::sync_folder`) once nothing has
//!   changed in it for a little longer than files need to settle, so files still being written are indexed too.
//! - Shared file systems (NFS, SMB/CIFS, 9P and FUSE, including Docker Desktop host folders) may not report external
//!   changes. Only known local file systems use watching; the rest are checked when opened and by regular scans.
//! - When the event queue overflows, or the number of watches allowed (`fs.inotify.max_user_watches`) is reached, the
//!   spaces fall back to full scans, and the log says so.
//! - All spaces share one thread and one inotify instance.

use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::state::AppState;

/// What file system watching keeps in memory (a part of `AppState`)
#[derive(Default)]
pub struct Memory {
    /// Folder spaces were added, changed or removed: watching follows
    pub spaces_changed: tokio::sync::Notify,
    /// The folder spaces whose every folder is watched for changes now
    pub watched: std::sync::Arc<crate::sync::Mutex<std::collections::HashSet<String>>>,
}

/// A folder is checked this long after its last change (a little longer than files are left to settle)
const QUIET: Duration = Duration::from_secs(12);
/// More changed folders than this at once: one full scan instead
const MAX_FOLDERS: usize = 100;

const WATCH_MASK: u32 =
    libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB | libc::IN_DELETE_SELF | libc::IN_ONLYDIR;

/// A folder space was added, changed or removed: the watchers are updated right away
pub fn spaces_changed(st: &AppState) {
    st.part::<Memory>().spaces_changed.notify_one();
}

/// What the watching thread is told: the folder spaces to watch now (id → folder)
type Spaces = HashMap<String, PathBuf>;

/// While the watch limit is reached, how long until watching every space is tried again, doubled each time it is
/// reached again, up to `LIMITED_RETRY_MAX`
const LIMITED_RETRY: Duration = Duration::from_secs(120);
const LIMITED_RETRY_MAX: Duration = Duration::from_secs(3600);

/// Whether every folder of the space is watched now: changes there show up by themselves, so the regular scan of it
/// runs less often (folders/)
pub fn is_watched(st: &AppState, drive_id: &str) -> bool {
    st.part::<Memory>().watched.lock().contains(drive_id)
}

/// Watches every folder space from one thread with one inotify instance, since every user has a folder space and
/// Linux allows few instances per user (`fs.inotify.max_user_instances`, often 128). The list of spaces is read every
/// minute, and on `spaces_changed`.
pub fn spawn_watchers(st: AppState) {
    let handle = tokio::runtime::Handle::current();
    let (tx, rx) = std::sync::mpsc::channel::<Spaces>();
    {
        let st = st.clone();
        if let Err(e) = std::thread::Builder::new().name("thirtyfile-watch".into()).spawn(move || watch_until_closed(&st, &handle, &rx)) {
            tracing::warn!("Can't watch folder spaces for changes: {e}");
            return;
        }
    }
    crate::util::supervise("folder space list for watching", move |_| {
        let (st, tx) = (st.clone(), tx.clone());
        async move {
            loop {
                let spaces: Vec<(String, String)> =
                    sqlx::query_as("SELECT id, source_path FROM drives WHERE mode = 'folder' AND disabled = 0 AND source_path IS NOT NULL")
                        .fetch_all(&st.db)
                        .await
                        .unwrap_or_default();
                if tx.send(spaces.into_iter().map(|(id, p)| (id, PathBuf::from(p))).collect()).is_err() {
                    return;
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                    _ = st.part::<Memory>().spaces_changed.notified() => {}
                }
            }
        }
    });
}

/// Runs the watcher until the list of spaces stops coming. Should it panic, no space counts as watched (they are
/// scanned as often as the others) and it starts again after a pause, with the next list of spaces.
fn watch_until_closed(st: &AppState, handle: &tokio::runtime::Handle, rx: &std::sync::mpsc::Receiver<Spaces>) {
    let mut pause = Duration::from_secs(5);
    loop {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| watch(st.clone(), handle.clone(), rx)));
        st.part::<Memory>().watched.lock().clear();
        if result.is_ok() {
            return;
        }
        tracing::error!("Watching folder spaces for changes stopped on an error; it starts again in {} s", pause.as_secs());
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_secs(600));
    }
}

/// Unknown or shared file systems cannot establish external event delivery by registering a watch or writing a
/// probe from this process: those operations may work while changes made by the host still produce no event.
fn fallback_fs(path: &Path) -> Option<&'static str> {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return Some("an unidentified file system") };
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a valid path and a writable statfs
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return Some("an unidentified file system");
    }
    #[allow(clippy::unnecessary_cast, reason = "f_type is i64 on some targets and not on others")]
    fallback_kind(st.f_type as i64)
}

fn fallback_kind(kind: i64) -> Option<&'static str> {
    match kind {
        // ext2/3/4, XFS, Btrfs, tmpfs, overlayfs, ZFS, ramfs, F2FS, NTFS, FAT and exFAT: local changes reach inotify.
        0xEF53 | 0x58465342 | 0x9123683E | 0x01021994 | 0x794C7630 | 0x2FC12FC1 | 0x858458F6 | 0xF2F52010 | 0x5346544E | 0x4D44 | 0x2011BAB0 => None,
        0x6969 => Some("NFS"),
        0x517B => Some("SMB"),
        0xFF534D42 => Some("CIFS"),
        0xFE534D42 => Some("SMB2"),
        0x01021997 => Some("9P"),
        0x65735546 => Some("FUSE or virtiofs"),
        _ => Some("an unrecognized file system"),
    }
}

struct Watcher {
    fd: libc::c_int,
    /// Watch descriptor → (space, folder path below the space's folder)
    dirs: HashMap<libc::c_int, (String, String)>,
    /// The watched spaces and their folders
    roots: HashMap<String, PathBuf>,
    /// Watches could not all be added: rely on full scans
    limited: bool,
    /// The spaces of the last update, and when watching all of them is tried again while `limited` (`backoff` from
    /// then on, doubled each time it is reached again)
    wanted: Spaces,
    retry_at: Option<std::time::Instant>,
    backoff: Duration,
    /// Spaces using refresh-on-open and regular scans, with their paths (told in the log once)
    skipped: HashMap<String, PathBuf>,
    /// Where the fully watched spaces are told (`Memory::watched`)
    published: std::sync::Arc<crate::sync::Mutex<HashSet<String>>>,
    /// Folders that came into a watched space, to watch with everything in them, a few at a time (`drain`): a large
    /// tree moved in doesn't stop the events being read meanwhile
    todo: Vec<(String, String)>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // SAFETY: the descriptor is owned by this watcher
        unsafe { libc::close(self.fd) };
    }
}

impl Watcher {
    /// Watches `rel` of a space and every folder below it; false when `rel` itself couldn't be watched (it isn't there)
    fn add_tree(&mut self, drive: &str, rel: &str) -> bool {
        let Some(below) = self.watch_one(drive, rel) else { return false };
        let mut queue = below;
        while let Some(rel) = queue.pop() {
            queue.extend(self.watch_one(drive, &rel).unwrap_or_default());
        }
        true
    }

    /// Watches up to `budget` folders of those waiting in `todo` (and puts the folders in them in it); returns whether
    /// any are left
    fn drain(&mut self, budget: usize) -> bool {
        for _ in 0..budget {
            let Some((drive, rel)) = self.todo.pop() else { return false };
            let below = self.watch_one(&drive, &rel).unwrap_or_default();
            self.todo.extend(below.into_iter().map(|r| (drive.clone(), r)));
        }
        !self.todo.is_empty()
    }

    /// Watches one folder of a space; returns the folders in it, or None when it couldn't be watched
    fn watch_one(&mut self, drive: &str, rel: &str) -> Option<Vec<String>> {
        let root = self.roots.get(drive).cloned()?;
        let pinned = crate::beneath::Pinned::root(&root).ok()?;
        // Reached without following a symbolic link on the way, so a folder swapped for a link isn't watched
        let dir = (if rel.is_empty() { Ok(pinned.clone()) } else { pinned.join(rel).and_then(|d| d.dir()) }).ok()?;
        let path = dir.as_path();
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: an open inotify descriptor and a valid path. The path is `/proc/self/fd/…` of the folder opened just
        // now (without following links), itself a link to it: it must be followed, so no IN_DONT_FOLLOW here
        let wd = unsafe { libc::inotify_add_watch(self.fd, c.as_ptr(), WATCH_MASK | libc::IN_ONLYDIR) };
        if wd < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOSPC) && !self.limited {
                self.limited = true;
                self.retry_at = Some(std::time::Instant::now() + self.backoff);
                self.backoff = (self.backoff * 2).min(LIMITED_RETRY_MAX);
                self.publish();
                tracing::warn!(
                    "Can't watch every folder of the folder spaces (the limit fs.inotify.max_user_watches is reached, at {}): changes there are found by the regular scan",
                    root.join(rel).display()
                );
            }
            return None;
        }
        // A folder reached twice from another space (a bind mount of the same file system inside it, say) keeps its
        // first owner; in the same space it is at its new path now
        match self.dirs.get(&wd) {
            Some((d, _)) if d != drive => {}
            _ => {
                self.dirs.insert(wd, (drive.to_string(), rel.to_string()));
            }
        }
        let mut below = Vec::new();
        let Ok(read) = std::fs::read_dir(path) else { return Some(below) };
        for item in read.flatten() {
            let Ok(name) = item.file_name().into_string() else { continue };
            if crate::folders::ignored(&name) || !item.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            // Another file system mounted inside isn't the space's (single-user mode shows it as a space of its own)
            if crate::folders::another_file_system(pinned.as_path(), &item.path()) {
                continue;
            }
            below.push(if rel.is_empty() { name } else { format!("{rel}/{name}") });
        }
        Some(below)
    }

    /// Starts and stops watching spaces so the watched ones are `wanted`
    fn update(&mut self, wanted: Spaces) {
        self.update_with(wanted, fallback_fs);
    }

    /// Tests can model a mounted file system with no external events without changing the process's environment.
    fn update_with(&mut self, wanted: Spaces, fallback: impl Fn(&Path) -> Option<&'static str>) {
        self.update_inner(wanted.clone(), fallback);
        self.wanted = wanted;
        if !self.limited {
            self.retry_at = None;
            self.backoff = LIMITED_RETRY;
        }
    }

    fn update_inner(&mut self, wanted: Spaces, fallback: impl Fn(&Path) -> Option<&'static str>) {
        // The watch limit was reached: everything is watched again from the start, so spaces gone (or a limit raised
        // meanwhile) let the others be watched in full again. Not on every update (the list comes every minute): only
        // when the spaces changed, or once the time to try again has come
        if self.limited {
            let due = self.retry_at.is_none_or(|at| std::time::Instant::now() >= at);
            if wanted == self.wanted && !due {
                return;
            }
            self.limited = false;
            for wd in self.dirs.keys() {
                // SAFETY: a watch descriptor of this instance
                unsafe { libc::inotify_rm_watch(self.fd, *wd) };
            }
            self.dirs.clear();
            self.roots.clear();
            self.todo.clear();
        }
        self.skipped.retain(|id, path| wanted.get(id) == Some(path));
        let gone: Vec<String> = self.roots.iter().filter(|(id, path)| wanted.get(*id) != Some(*path)).map(|(id, _)| id.clone()).collect();
        for id in &gone {
            self.roots.remove(id);
            let wds: Vec<libc::c_int> = self.dirs.iter().filter(|(_, (d, _))| d == id).map(|(wd, _)| *wd).collect();
            for wd in wds {
                self.dirs.remove(&wd);
                // SAFETY: a watch descriptor of this instance
                unsafe { libc::inotify_rm_watch(self.fd, wd) };
            }
        }
        for (id, path) in wanted {
            if self.roots.contains_key(&id) {
                continue;
            }
            // A shared mount needs no watch at all. Avoid opening its marker over the network on every update.
            if let Some(kind) = fallback(&path) {
                if self.skipped.get(&id) != Some(&path) {
                    tracing::info!("{} is on {kind}: external changes are checked when a folder is opened and by the regular scan", path.display());
                    self.skipped.insert(id, path);
                }
                continue;
            }
            self.skipped.remove(&id);
            // A folder that isn't there, or isn't the space's (a disk not mounted yet: its empty mount point), isn't
            // watched: it is scanned as often as any space, and tried again at the next update
            let marked = crate::beneath::Pinned::root(&path).ok().and_then(|r| crate::folders::space_marker(&r).ok().flatten());
            if marked.as_deref() != Some(id.as_str()) {
                continue;
            }
            self.roots.insert(id.clone(), path);
            if !self.add_tree(&id, "") {
                self.roots.remove(&id);
            }
        }
        self.publish();
    }

    /// Handles one event: keeps the watches in step with folders that come and go, and returns the folder whose
    /// contents changed (space, path below its folder)
    fn event(&mut self, wd: libc::c_int, mask: u32, name: &str) -> Option<(String, String)> {
        if mask & libc::IN_IGNORED != 0 {
            // A space's folder itself no longer watched (removed, or its disk unmounted): the space isn't watched any
            // more, until the next update finds the folder again
            if let Some((drive, rel)) = self.dirs.remove(&wd)
                && rel.is_empty()
                && self.roots.remove(&drive).is_some()
            {
                let wds: Vec<libc::c_int> = self.dirs.iter().filter(|(_, (d, _))| *d == drive).map(|(wd, _)| *wd).collect();
                for wd in wds {
                    self.dirs.remove(&wd);
                    // SAFETY: a watch descriptor of this instance
                    unsafe { libc::inotify_rm_watch(self.fd, wd) };
                }
                self.publish();
            }
            return None;
        }
        let (drive, dir) = self.dirs.get(&wd).cloned()?;
        if !name.is_empty() && crate::folders::ignored(name) {
            return None;
        }
        let child = if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
        if mask & libc::IN_ISDIR != 0 && mask & (libc::IN_DELETE | libc::IN_MOVED_FROM) != 0 {
            self.forget(&drive, &child);
        }
        if mask & libc::IN_ISDIR != 0 && mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
            self.todo.push((drive.clone(), child));
        }
        Some((drive, dir))
    }

    /// Stops watching a folder that left its place (moved away, into the trash, or deleted) and everything in it: their
    /// paths are out of date. A folder moved within the space is watched again at its new path (`add_tree`).
    fn forget(&mut self, drive: &str, rel: &str) {
        let below = format!("{rel}/");
        let wds: Vec<libc::c_int> = self.dirs.iter().filter(|(_, (d, p))| d == drive && (p == rel || p.starts_with(&below))).map(|(wd, _)| *wd).collect();
        for wd in wds {
            self.dirs.remove(&wd);
            // SAFETY: a watch descriptor of this instance
            unsafe { libc::inotify_rm_watch(self.fd, wd) };
        }
    }

    /// Tells the scanner which spaces are fully watched: none once the watch limit was reached
    fn publish(&self) {
        *self.published.lock() = if self.limited { Default::default() } else { self.roots.keys().cloned().collect() };
    }
}

/// Folders a new tree is watched at between two reads of the events
const DRAIN_PER_PASS: usize = 256;

fn watch(st: AppState, handle: tokio::runtime::Handle, rx: &std::sync::mpsc::Receiver<Spaces>) {
    // SAFETY: plain system call
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        tracing::warn!("Can't watch folder spaces for changes: {}", std::io::Error::last_os_error());
        return;
    }
    let mut w = Watcher {
        fd,
        dirs: HashMap::new(),
        roots: HashMap::new(),
        limited: false,
        wanted: Default::default(),
        retry_at: None,
        backoff: LIMITED_RETRY,
        skipped: HashMap::new(),
        published: st.part::<Memory>().watched.clone(),
        todo: Vec::new(),
    };
    // A full check after the queue overflowed: running, and asked for again meanwhile (once is enough)
    let rechecking = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let again = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // (space, folder) → last change
    let mut changed: HashMap<(String, String), Instant> = HashMap::new();
    let mut overflow = false;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match rx.try_recv() {
            Ok(wanted) => w.update(wanted),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        // Folders still to watch: a few hundred between reads of the events, which don't wait meanwhile
        let busy = w.drain(DRAIN_PER_PASS);
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd
        let ready = unsafe { libc::poll(&mut pfd, 1, if busy { 0 } else { 1000 }) };
        if ready > 0 {
            for (wd, mask, name) in read_events(fd, &mut buf) {
                if mask & libc::IN_Q_OVERFLOW != 0 {
                    overflow = true;
                } else if let Some(folder) = w.event(wd, mask, &name) {
                    changed.insert(folder, Instant::now());
                }
            }
        } else if ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
        // Events were lost: every watched space is checked in full
        if overflow {
            overflow = false;
            changed.clear();
            // Overflowing again while that check runs asks for one more after it, not one more each time
            if rechecking.swap(true, std::sync::atomic::Ordering::SeqCst) {
                again.store(true, std::sync::atomic::Ordering::SeqCst);
                continue;
            }
            tracing::info!("Too many changes at once in the folder spaces: checking them in full");
            // One after another: hundreds of spaces read at once would load every index into memory together
            let (st, ids): (AppState, Vec<String>) = (st.clone(), w.roots.keys().cloned().collect());
            let (rechecking, again) = (rechecking.clone(), again.clone());
            handle.spawn(async move {
                loop {
                    for id in &ids {
                        if let Err(e) = crate::folders::scan(&st, id).await {
                            tracing::warn!("Scanning a folder space failed: {}", e.message);
                        }
                    }
                    if !again.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                }
                rechecking.store(false, std::sync::atomic::Ordering::SeqCst);
            });
            continue;
        }
        // Folders quiet long enough are checked, per space
        let mut due: HashMap<String, Vec<String>> = HashMap::new();
        changed.retain(|(drive, dir), t| {
            if t.elapsed() < QUIET {
                return true;
            }
            due.entry(drive.clone()).or_default().push(dir.clone());
            false
        });
        for (drive, dirs) in due {
            let st = st.clone();
            if dirs.len() > MAX_FOLDERS {
                handle.spawn(async move { crate::folders::scan_later(&st, &drive) });
            } else {
                handle.spawn(async move { check_folders(&st, &drive, dirs).await });
            }
        }
    }
}

/// The events waiting on the inotify descriptor: (watch, mask, name)
fn read_events(fd: libc::c_int, buf: &mut [u8]) -> Vec<(libc::c_int, u32, String)> {
    // SAFETY: reading into our buffer from the inotify descriptor
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    let mut out = Vec::new();
    let mut off = 0usize;
    while n > 0 && off + std::mem::size_of::<libc::inotify_event>() <= n as usize {
        // SAFETY: the kernel writes whole events; the header is read unaligned from the buffer
        let ev: libc::inotify_event = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off).cast()) };
        let name_start = off + std::mem::size_of::<libc::inotify_event>();
        let name_bytes = &buf[name_start..name_start + ev.len as usize];
        let name = String::from_utf8_lossy(name_bytes.split(|b| *b == 0).next().unwrap_or_default()).into_owned();
        off = name_start + ev.len as usize;
        out.push((ev.wd, ev.mask, name));
    }
    out
}

async fn check_folders(st: &AppState, drive_id: &str, dirs: Vec<String>) {
    let dirs: HashSet<String> = dirs.into_iter().collect();
    for rel in dirs {
        let node: Option<crate::tree::Node> = {
            let sql =
                format!("SELECT {} FROM nodes n WHERE n.drive_id = ? AND n.fs_path = ? AND n.kind = 'folder' AND n.trashed_at IS NULL", crate::tree::NODE_COLS);
            sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).bind(drive_id).bind(&rel).fetch_optional(&st.db).await.ok().flatten()
        };
        match node {
            Some(folder) => crate::folders::sync_folder(st, &folder).await,
            // Not indexed yet (a new folder inside a new folder): the whole space is checked
            None => crate::folders::scan_later(st, drive_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watcher() -> Watcher {
        // SAFETY: plain system call
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0);
        Watcher {
            fd,
            dirs: HashMap::new(),
            roots: HashMap::new(),
            limited: false,
            wanted: Default::default(),
            retry_at: None,
            backoff: LIMITED_RETRY,
            skipped: HashMap::new(),
            published: Default::default(),
            todo: Vec::new(),
        }
    }

    fn paths(w: &Watcher) -> Vec<String> {
        let mut p: Vec<String> = w.dirs.values().map(|(_, p)| p.clone()).collect();
        p.sort();
        p
    }

    /// Feeds the waiting events to the watcher; returns the folders it reports as changed
    fn settle(w: &mut Watcher) -> HashSet<String> {
        let mut buf = vec![0u8; 64 * 1024];
        let mut changed = HashSet::new();
        for (wd, mask, name) in read_events(w.fd, &mut buf) {
            if let Some((_, dir)) = w.event(wd, mask, &name) {
                changed.insert(dir);
            }
        }
        while w.drain(DRAIN_PER_PASS) {}
        changed
    }

    #[tokio::test]
    async fn while_the_watch_limit_is_reached_spaces_are_watched_again_only_when_they_change_or_in_a_while() {
        let env = crate::testutil::env().await;
        let space = env.folder_space("Watched").await;
        let other = env.folder_space("Other").await;
        std::fs::create_dir_all(space.dir.join("a/b")).unwrap();
        let mut w = watcher();
        let wanted = HashMap::from([(space.drive.clone(), space.dir.clone())]);
        w.update_with(wanted.clone(), |_| None);
        assert_eq!(paths(&w), ["", "a", "a/b"]);
        // As when the limit was reached on the way: the same spaces a minute later change nothing
        w.limited = true;
        w.retry_at = Some(std::time::Instant::now() + Duration::from_secs(600));
        w.update_with(wanted.clone(), |_| None);
        assert!(w.limited, "watched again from the start every minute");
        // Once its time has come, everything is watched again
        w.retry_at = Some(std::time::Instant::now() - Duration::from_secs(1));
        w.update_with(wanted.clone(), |_| None);
        assert!(!w.limited);
        assert_eq!(paths(&w), ["", "a", "a/b"]);
        // And at once when the spaces change
        w.limited = true;
        w.retry_at = Some(std::time::Instant::now() + Duration::from_secs(600));
        let mut more = wanted.clone();
        more.insert(other.drive.clone(), other.dir.clone());
        w.update_with(more, |_| None);
        assert!(!w.limited);
        assert_eq!(paths(&w), ["", "", "a", "a/b"]);
    }

    #[test]
    fn shared_and_unknown_file_systems_do_not_claim_external_event_delivery() {
        for kind in [0x6969, 0x517B, 0xFF534D42, 0xFE534D42, 0x01021997, 0x65735546, 0x12345678] {
            assert!(fallback_kind(kind).is_some());
        }
        for kind in [0xEF53, 0x58465342, 0x9123683E, 0x01021994, 0x794C7630] {
            assert!(fallback_kind(kind).is_none());
        }
    }

    #[tokio::test]
    async fn no_external_events_falls_back_to_opening_and_the_normal_scan_interval() {
        use axum::extract::{Path as UrlPath, Query, State};
        let env = crate::testutil::env().await;
        let space = env.folder_space("Host files").await;
        let admin = env.admin().await;
        let mut w = watcher();
        w.published = env.st.part::<Memory>().watched.clone();
        let wanted = || HashMap::from([(space.drive.clone(), space.dir.clone())]);
        w.update_with(wanted(), |_| Some("9P"));
        assert!(paths(&w).is_empty());
        assert!(!is_watched(&env.st, &space.drive));
        assert_eq!(crate::folders::changes(&env.st, &space.drive).scan_minutes, 15);
        let list = || async {
            let axum::Json(l) = crate::nodes::children(State(env.st.clone()), admin.clone(), UrlPath(space.root.clone()), Query(Default::default())).await.unwrap();
            l.into_items().into_iter().map(|n| n.name).collect::<Vec<_>>()
        };
        crate::testutil::write_old(&space.dir.join("host.txt"), b"host");
        assert_eq!(list().await, ["host.txt"]);
        std::fs::rename(space.dir.join("host.txt"), space.dir.join("renamed.txt")).unwrap();
        crate::folders::forget_reads(&env.st);
        tokio::time::timeout(Duration::from_secs(5), async {
            while list().await != ["renamed.txt"] {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("opening reconciles the host rename");
        std::fs::remove_file(space.dir.join("renamed.txt")).unwrap();
        crate::folders::forget_reads(&env.st);
        // A missing item may have moved elsewhere, so opening starts the existing background scan before removing
        // its index entry. Wait for that reconciliation, without invoking a manual scan.
        tokio::time::timeout(Duration::from_secs(5), async {
            while !list().await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("opening reconciles the host deletion");
        // Reconsider the same path: a share remounted as a local disk must not remain in the skipped set forever.
        w.update_with(wanted(), |_| None);
        assert!(is_watched(&env.st, &space.drive));
        assert!(!w.skipped.contains_key(&space.drive));
    }

    #[tokio::test]
    async fn real_local_watching_keeps_the_fast_listing_and_longer_scan_interval() {
        let env = crate::testutil::env().await;
        let space = env.folder_space("Local files").await;
        let root = crate::tree::get_node(&mut env.st.db.acquire().await.unwrap(), &space.root).await.unwrap().unwrap();
        let mut w = watcher();
        w.published = env.st.part::<Memory>().watched.clone();
        w.update(HashMap::from([(space.drive.clone(), space.dir.clone())]));
        assert!(is_watched(&env.st, &space.drive));
        assert_eq!(crate::folders::changes(&env.st, &space.drive).scan_minutes, 60);
        crate::testutil::write_old(&space.dir.join("event.txt"), b"event");
        // Opening the watched folder skips a redundant read; the real inotify event drives its update.
        crate::folders::sync_opened(&env.st, &root).await;
        assert!(env.node_at(&space.drive, "event.txt").await.is_none());
        assert!(settle(&mut w).contains(""));
        crate::folders::sync_folder(&env.st, &root).await;
        assert!(env.node_at(&space.drive, "event.txt").await.is_some());
    }

    #[test]
    fn folders_that_move_are_watched_at_their_new_path() {
        let dir = std::env::temp_dir().join(format!("thirtyfile-watch-{}", crate::util::new_id()));
        std::fs::create_dir_all(dir.join("Sub/Inner")).unwrap();
        std::fs::write(dir.join(crate::folders::MARKER), "d1").unwrap();
        let mut w = watcher();
        w.update(HashMap::from([("d1".to_string(), dir.clone())]));
        assert_eq!(paths(&w), ["", "Sub", "Sub/Inner"]);
        assert!(w.published.lock().contains("d1"));

        // Renamed: the old paths go, the new ones come (not a lookup of a missing path at every change)
        std::fs::rename(dir.join("Sub"), dir.join("Moved")).unwrap();
        assert!(settle(&mut w).contains(""));
        assert_eq!(paths(&w), ["", "Moved", "Moved/Inner"]);
        std::fs::write(dir.join("Moved/Inner/a.txt"), b"a").unwrap();
        assert!(settle(&mut w).contains("Moved/Inner"));

        // Moved into the trash (not watched) or deleted: nothing left watching the old paths
        std::fs::create_dir(dir.join(crate::fsops::TRASH_DIR)).unwrap();
        std::fs::rename(dir.join("Moved"), dir.join(crate::fsops::TRASH_DIR).join("Moved")).unwrap();
        settle(&mut w);
        assert_eq!(paths(&w), [""]);
        std::fs::create_dir(dir.join("Gone")).unwrap();
        settle(&mut w);
        std::fs::remove_dir(dir.join("Gone")).unwrap();
        settle(&mut w);
        assert_eq!(paths(&w), [""]);

        // Spaces that go stop being watched
        w.update(HashMap::new());
        assert!(w.dirs.is_empty() && !w.published.lock().contains("d1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_space_whose_folder_isnt_there_isnt_taken_for_watched() {
        let dir = std::env::temp_dir().join(format!("thirtyfile-watch-{}", crate::util::new_id()));
        let spaces = || HashMap::from([("d2".to_string(), dir.clone())]);
        let mut w = watcher();
        // Not there when watching starts (a disk that isn't mounted yet): scanned as often as any other space
        w.update(spaces());
        assert!(!w.roots.contains_key("d2") && w.dirs.is_empty());
        // Only its empty mount point: the same
        std::fs::create_dir_all(dir.join("Sub")).unwrap();
        w.update(spaces());
        assert!(!w.roots.contains_key("d2") && w.dirs.is_empty());
        // Its folder there at the next look: watched from then on
        std::fs::write(dir.join(crate::folders::MARKER), "d2").unwrap();
        w.update(spaces());
        assert!(w.roots.contains_key("d2"));
        assert_eq!(paths(&w), ["", "Sub"]);
        // Gone again (unmounted): no longer watched, and watched again once it is back
        std::fs::remove_dir_all(&dir).unwrap();
        settle(&mut w);
        assert!(!w.roots.contains_key("d2") && w.dirs.is_empty());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(crate::folders::MARKER), "d2").unwrap();
        w.update(spaces());
        assert!(w.roots.contains_key("d2"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
