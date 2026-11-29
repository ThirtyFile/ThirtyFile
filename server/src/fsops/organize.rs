//! Changes within a space: folders, renaming, moving, the trash

use super::*;

/// A folder `make_dir` made, or found there already
pub struct MadeDir {
    /// Its name on disk: on a disk that ignores letter case, a folder already there may have its name in other case
    pub name: String,
    /// Its path below the space's folder
    pub rel: String,
    pub stat: Stat,
    /// It was there already (made on the server meanwhile, or the same folder by a name in other letter case)
    pub existed: bool,
    /// Where it is
    path: Pinned,
}

/// Makes a folder on disk; one that is there already is used as it is
pub async fn make_dir(parent: &Node, name: &str) -> AppResult<MadeDir> {
    check_name(name)?;
    let (dir, name) = (parent.clone(), name.to_string());
    on_disk(parent.drive(), disk_wait(), move || {
        let inside = abs(&dir)?.dir().map_err(gone_or_disk_error)?;
        let path = inside.join(&name).map_err(gone_or_disk_error)?;
        let existed = match std::fs::create_dir(path.as_path()) {
            Ok(()) => false,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && std::fs::symlink_metadata(path.as_path()).is_ok_and(|m| m.is_dir()) => true,
            Err(e) => return Err(disk_error(e)),
        };
        let name = if existed { name_on_disk(&inside, &name, &path) } else { name };
        Ok(MadeDir { rel: child_rel(rel_of(&dir), &name), stat: stat(path.as_path()).map_err(disk_error)?, name, existed, path })
    })
    .await
}

/// Makes a folder on disk, then in the index, for a change that holds `locks`: should the change fail, the folder is
/// removed from disk again. One there already is used as it is (with the item the index has for it). Returns its id.
pub async fn make_folder(conn: &mut SqliteConnection, locks: &SpaceLocks, owner: i64, parent: &Node, name: &str) -> AppResult<String> {
    let made = make_dir(parent, name).await?;
    if let Some(known) = indexed_dir(conn, parent, &made).await? {
        return Ok(known);
    }
    if !made.existed {
        locks.note_made(made.path.clone());
    }
    let id = new_id();
    insert(conn, &id, owner, parent, &made.name, &made.rel, &made.stat).await?;
    Ok(id)
}

/// The item the index has in `parent` for a folder `make_dir` found there already, if any: by its path on disk, or by
/// its identity where the system tells it
pub async fn indexed_dir(conn: &mut SqliteConnection, parent: &Node, made: &MadeDir) -> AppResult<Option<String>> {
    if !made.existed {
        return Ok(None);
    }
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT id FROM nodes WHERE parent_id = ?1 AND kind = 'folder' AND trashed_at IS NULL
           AND (fs_path = ?2 OR (?4 <> 0 AND fs_dev = ?3 AND fs_ino = ?4))
         ORDER BY fs_path = ?2 DESC LIMIT 1",
    )
    .bind(&parent.id)
    .bind(&made.rel)
    .bind(made.stat.dev)
    .bind(made.stat.ino)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(id,)| id))
}

/// The name the item `path` (found in the folder `dir` by `name`) has there: `name` itself, or, on a disk that ignores
/// letter case, the name in other case it was made with
fn name_on_disk(dir: &Pinned, name: &str, path: &Pinned) -> String {
    let Ok(read) = std::fs::read_dir(dir.as_path()) else { return name.to_string() };
    let lower = name.to_lowercase();
    let wanted = stat(path.as_path()).ok();
    // Where the system tells items apart by identity, the one with the same; elsewhere the disk ignoring letter case
    // is what found it
    let same = |p: &Pinned| match (wanted, stat(p.as_path())) {
        (Some(w), Ok(s)) if w.ino != 0 => (w.dev, w.ino) == (s.dev, s.ino),
        (_, s) => s.is_ok(),
    };
    let mut alike = None;
    for entry in read.flatten() {
        let Ok(found) = entry.file_name().into_string() else { continue };
        if found == name {
            return found;
        }
        if alike.is_none() && found.to_lowercase() == lower && dir.join(&found).is_ok_and(|p| same(&p)) {
            alike = Some(found);
        }
    }
    alike.unwrap_or_else(|| name.to_string())
}

/// Renames `node` to `name` in the folder `dest` on disk, the move written into the space's journal first
/// (journal.rs): should the change not be committed, the next scan puts the item back, or records the move, before it
/// reads the folders. Returns where it is now, where it was, and the entry in the journal.
pub(super) async fn rename_on_disk(node: &Node, dest: &Node, name: &str) -> AppResult<(Pinned, Pinned, Entry)> {
    let (drive, node, dest, name) = (node.drive().to_string(), node.clone(), dest.clone(), name.to_string());
    on_disk(&drive, disk_wait(), move || {
        let root = space_root(&node)?;
        let (from, to) = (abs(&node)?, abs(&dest)?.join(&name).map_err(gone_or_disk_error)?);
        let intent = Intent::Move { node: node.id.clone(), from: rel_of(&node).to_string(), to: child_rel(rel_of(&dest), &name) };
        let entry = write(&root, &intent).map_err(disk_error)?;
        match rename_new(from.as_path(), to.as_path()) {
            #[cfg(test)]
            Ok(()) if testing::stops(node.drive(), testing::Stop::Moved) => Err(testing::stopped()),
            Ok(()) => Ok((to, from, entry)),
            Err(e) => {
                entry.remove();
                Err(disk_error(e))
            }
        }
    })
    .await
}

/// Renames an item, or moves it to another folder of its space: on disk, then in the index (the caller records its
/// new name and folder)
pub async fn rename(conn: &mut SqliteConnection, locks: &SpaceLocks, node: &Node, dest: &Node, name: &str) -> AppResult<()> {
    check_name(name)?;
    let (to, from, entry) = rename_on_disk(node, dest, name).await?;
    locks.note_journaled(to, from, None, Some(entry));
    locks.later(changes::repath(conn, &node.id, node.drive(), rel_of(node), &child_rel(rel_of(dest), name)).await?);
    Ok(())
}

/// Names items step aside to while items are renamed together (`rename_together`); never indexed
pub const RENAME_PREFIX: &str = ".thirtyfile-rename-";

/// An item of a folder space renamed together with others: the item as it was, its folder, and its new name
pub struct Renaming {
    pub node: Node,
    pub folder: Node,
    pub name: String,
}

/// Renames several items of folder spaces, none of them inside another, each in its folder: on disk, then in the index
/// (the caller records their new names). An item whose name another one is to have steps aside first, so names can be
/// swapped or passed along. Each rename is written into the space's journal first, as in `rename`.
pub async fn rename_together(conn: &mut SqliteConnection, locks: &SpaceLocks, items: &[Renaming]) -> AppResult<()> {
    for item in items {
        check_name(&item.name)?;
    }
    // Names are compared regardless of letter case, as some disks hold them
    let key = |folder: &Node, name: &str| (folder.id.clone(), name.to_lowercase());
    let mut wanted: HashMap<(String, String), usize> = HashMap::new();
    for item in items {
        *wanted.entry(key(&item.folder, &item.name)).or_default() += 1;
    }
    let batch = new_id();
    let mut seq = 0;
    // Where each item is now, below its space's folder
    let mut at: Vec<String> = items.iter().map(|i| rel_of(&i.node).to_string()).collect();
    for (i, item) in items.iter().enumerate() {
        let current = key(&item.folder, &item.node.name);
        // (its own new name doesn't count: changing only the letter case is one rename)
        let own = usize::from(key(&item.folder, &item.name) == current);
        if wanted.get(&current).copied().unwrap_or(0) <= own {
            continue;
        }
        let aside = child_rel(rel_of(&item.folder), &format!("{RENAME_PREFIX}{}", new_id()));
        step(locks, &item.node, &batch, seq, &at[i], &aside).await?;
        seq += 1;
        // All of it before another item takes the name: what was left would move along with that one
        changes::repath_all(conn, item.node.drive(), &at[i], &aside).await?;
        at[i] = aside;
    }
    for (i, item) in items.iter().enumerate() {
        let to = child_rel(rel_of(&item.folder), &item.name);
        step(locks, &item.node, &batch, seq, &at[i], &to).await?;
        seq += 1;
        locks.later(changes::repath(conn, &item.node.id, item.node.drive(), &at[i], &to).await?);
    }
    Ok(())
}

/// One rename of `rename_together`, written into the space's journal first
async fn step(locks: &SpaceLocks, node: &Node, batch: &str, seq: u32, from: &str, to: &str) -> AppResult<()> {
    let intent = Intent::Step { batch: batch.into(), seq, node: node.id.clone(), home: rel_of(node).into(), from: from.into(), to: to.into() };
    let (n, from, to) = (node.clone(), from.to_string(), to.to_string());
    let (to, from, entry) = on_disk(node.drive(), disk_wait(), move || {
        let root = space_root(&n)?;
        let (from, to) = (root.join(&from).map_err(gone_or_disk_error)?, root.join(&to).map_err(gone_or_disk_error)?);
        let entry = write(&root, &intent).map_err(disk_error)?;
        match rename_new(from.as_path(), to.as_path()) {
            Ok(()) => Ok((to, from, entry)),
            Err(e) => {
                entry.remove();
                Err(disk_error(e))
            }
        }
    })
    .await?;
    locks.note_journaled(to, from, None, Some(entry));
    #[cfg(test)]
    if testing::stops(node.drive(), testing::Stop::Renamed(seq)) {
        // As if ThirtyFile stopped here: nothing is put back
        locks.commit_started();
        return Err(testing::stopped());
    }
    Ok(())
}

/// Moves an item to the space's trash folder, where it can be restored from (or, when no trash is kept, to
/// `DELETING_DIR`, from which it is deleted for good next). The move is written into the space's journal first
/// (journal.rs), so should the change not be committed, the item is put back.
pub async fn trash(conn: &mut SqliteConnection, locks: &SpaceLocks, node: &Node, trash_id: &str) -> AppResult<()> {
    let (n, id, out) = (node.clone(), trash_id.to_string(), out_dir(&locks.st));
    let moved = on_disk(node.drive(), disk_wait(), move || {
        let root = space_root(&n)?;
        let from = abs(&n)?;
        ensure_dir(&root.join(out).map_err(disk_error)?).map_err(disk_error)?;
        let dir = root.join(&format!("{out}/{id}")).map_err(disk_error)?;
        std::fs::create_dir(dir.as_path()).map_err(disk_error)?;
        let to = dir.join(&n.name).map_err(disk_error)?;
        let intent = Intent::Trash { node: n.id.clone(), from: rel_of(&n).to_string(), to: format!("{out}/{id}/{}", n.name) };
        let entry = match write(&root, &intent) {
            Ok(entry) => entry,
            Err(e) => {
                let _ = std::fs::remove_dir(dir.as_path());
                return Err(disk_error(e));
            }
        };
        match rename_new(from.as_path(), to.as_path()) {
            #[cfg(test)]
            Ok(()) if testing::stops(n.drive(), testing::Stop::Trashed) => Err(testing::stopped()),
            Ok(()) => Ok(Some((to, from, dir, entry))),
            // Already gone from the server: only the index still had it
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                entry.remove();
                Ok(None)
            }
            Err(e) => {
                entry.remove();
                let _ = std::fs::remove_dir(dir.as_path());
                Err(disk_error(e))
            }
        }
    })
    .await?;
    let out = out_dir(&locks.st);
    if let Some((to, from, dir, entry)) = moved {
        locks.note_journaled(to, from, Some(dir), Some(entry));
    }
    locks.later(changes::repath(conn, &node.id, node.drive(), rel_of(node), &format!("{out}/{trash_id}/{}", node.name)).await?);
    Ok(())
}

/// Moves a trashed item back into `dest` as `name`
pub async fn restore(conn: &mut SqliteConnection, locks: &SpaceLocks, node: &Node, dest: &Node, name: &str) -> AppResult<()> {
    let (to, from, entry) = rename_on_disk(node, dest, name).await?;
    // Its emptied trash folder stays until `clean_trash` (should the change fail, the item goes back into it)
    locks.note_journaled(to, from, None, Some(entry));
    locks.later(changes::repath(conn, &node.id, node.drive(), rel_of(node), &child_rel(rel_of(dest), name)).await?);
    Ok(())
}

/// Moves what the folder `from` (in the trash) still holds on disk into `dest`, each item under a name free there:
/// what the index doesn't have, such as names scans skip, links and other special files, and names that aren't text.
/// A folder in the trash merged into another (nodes/trash.rs) would otherwise leave it in its trash folder, removed
/// with it later. Should the change fail, it is put back (a name that isn't text stays in `dest`, as found there).
pub async fn move_unindexed(conn: &mut SqliteConnection, locks: &SpaceLocks, from: &Node, dest: &Node) -> AppResult<()> {
    let dir = from.clone();
    let found: Vec<(std::ffi::OsString, bool)> = on_disk(from.drive(), disk_wait(), move || {
        let dir = match abs(&dir).and_then(|p| p.dir().map_err(gone_or_disk_error)) {
            Ok(dir) => dir,
            // Gone from the disk already: nothing is left in it
            Err(e) if e.status == StatusCode::NOT_FOUND => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let read = std::fs::read_dir(dir.as_path()).map_err(disk_error)?;
        Ok(read.flatten().map(|e| (e.file_name(), e.file_type().is_ok_and(|t| t.is_dir()))).collect())
    })
    .await?;
    for (name, is_dir) in found {
        let free = match name.to_str() {
            Some(text) => Some(free_name(conn, dest, text, is_dir).await?),
            None => None,
        };
        let (src, dst) = (from.clone(), dest.clone());
        let moved = on_disk(from.drive(), disk_wait(), move || {
            let (from_dir, to_dir) = (abs(&src)?.dir().map_err(gone_or_disk_error)?, abs(&dst)?.dir().map_err(gone_or_disk_error)?);
            if let (Some(text), Some(free)) = (name.to_str(), free) {
                let (was, now) = (from_dir.join(text).map_err(disk_error)?, to_dir.join(&free).map_err(disk_error)?);
                rename_new(was.as_path(), now.as_path()).map_err(disk_error)?;
                return Ok(Some((now, was)));
            }
            // A name that isn't text: kept, or with a number at its end, whichever is free
            for n in 0..10_000u32 {
                let mut to = name.clone();
                if n > 0 {
                    to.push(format!(" ({n})"));
                }
                match rename_new(&from_dir.as_path().join(&name), &to_dir.as_path().join(&to)) {
                    Ok(()) => return Ok(None),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(disk_error(e)),
                }
            }
            Err(AppError::conflict("Too many items with the same name"))
        })
        .await?;
        if let Some((now, was)) = moved {
            locks.note(now, was, None);
        }
    }
    Ok(())
}

/// The folder holding a trashed item of a folder space, removed from disk when the item is deleted for good
pub fn trash_folder(n: &Node) -> Option<crate::folders::Below> {
    let mut parts = n.fs_path.as_deref()?.split('/');
    let out = parts.next().filter(|p| [TRASH_DIR, DELETING_DIR].contains(p))?;
    let id = parts.next()?;
    Some(crate::folders::Below::new(n.fs_root.as_deref()?, n.drive(), format!("{out}/{id}")))
}

/// Trash folders younger than this are never removed by `clean_trash`, known or not
pub const TRASH_GRACE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Removes trash folders the index doesn't know (deleted for good while removing them from disk failed, say). Recent
/// ones stay: something that went wrong halfway may still need them. Only folders named by a trash id are ThirtyFile's.
pub async fn clean_trash(st: &AppState, drive_id: &str, root: &Path) -> AppResult<()> {
    for out in [TRASH_DIR, DELETING_DIR] {
        clean_out_dir(st, drive_id, root, out).await?;
    }
    Ok(())
}

/// `clean_trash` for one of the folders items go to when they leave their place
async fn clean_out_dir(st: &AppState, drive_id: &str, root: &Path, out: &'static str) -> AppResult<()> {
    let top = root.to_path_buf();
    let names = tokio::task::spawn_blocking(move || -> Vec<String> {
        let Ok(dir) = Pinned::root(&top).and_then(|r| r.join(out)).and_then(|t| t.dir()) else { return Vec::new() };
        let Ok(read) = std::fs::read_dir(dir.as_path()) else { return Vec::new() };
        read.flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| crate::util::is_new_id(n) && dir.join(n).is_ok_and(|p| older_than(&p, TRASH_GRACE)))
            .collect()
    })
    .await?;
    if names.is_empty() {
        return Ok(());
    }
    let known: HashSet<String> = sqlx::query_as::<_, (String,)>("SELECT DISTINCT trash_id FROM nodes WHERE drive_id = ? AND trash_id IS NOT NULL")
        .bind(drive_id)
        .fetch_all(&st.db)
        .await?
        .into_iter()
        .map(|(t,)| t)
        .collect();
    remove_below_later(names.into_iter().filter(|n| !known.contains(n)).map(|n| crate::folders::Below::new(root, drive_id, format!("{out}/{n}"))).collect());
    Ok(())
}

/// Whether a name scans ignore is something a change left behind when it stopped halfway (a restart, say): one of
/// ThirtyFile's prefixes and a new id, exactly as it names them. An item people named alike is never taken for one.
pub fn is_leftover(name: &str) -> bool {
    [MOVE_PREFIX, COPY_PREFIX, UPLOAD_PREFIX, SAVE_PREFIX].iter().any(|p| name.strip_prefix(p).is_some_and(crate::util::is_new_id))
}

/// Deals with what changes left behind (`is_leftover`, paths found by a scan) once they are old enough that no change
/// can still be using them: an item that was being moved in is put back under its own name, where the next scan
/// shows it; half-made copies, uploads and saves are removed. `age`: how old they must be.
pub fn clean_leftovers(paths: Vec<Pinned>, age: std::time::Duration) {
    for p in paths.into_iter().filter(|p| older_than(p, age)) {
        let name = p.name().unwrap_or_default();
        let (Some(dir), true) = (p.parent(), name.starts_with(MOVE_PREFIX)) else {
            if let Err(e) = remove_all(&p)
                && e.kind() != io::ErrorKind::NotFound
            {
                tracing::warn!("Couldn't remove {name:?} from disk: {e}");
            }
            continue;
        };
        let Ok(inside) = p.dir() else { continue };
        for item in std::fs::read_dir(inside.as_path()).into_iter().flatten().flatten() {
            let Ok(item_name) = item.file_name().into_string() else { continue };
            let Ok(from) = inside.join(&item_name) else { continue };
            let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
            match put_back_into(&from, &dir, &item_name, is_dir) {
                Some(Ok(n)) => tracing::warn!("Put back {n:?}: it was being moved when ThirtyFile stopped"),
                Some(Err(e)) => tracing::warn!("Couldn't put back {item_name:?}: {e}"),
                None => {}
            }
        }
        let _ = std::fs::remove_dir(p.as_path());
    }
}
