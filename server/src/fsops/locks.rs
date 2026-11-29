//! Taking turns with scans: a change to a folder space holds the space's lock, and undoes its renames if it fails

use super::*;

/// A rename made on disk by a change that isn't committed yet
pub(super) struct Renamed {
    /// Where the item is now, and where it was
    pub(super) now: Pinned,
    pub(super) was: Pinned,
    /// A folder made for the rename (a trash folder), removed again when undoing
    pub(super) made: Option<Pinned>,
    /// Its entry in the space's journal, removed once the change is committed or the rename undone
    pub(super) journal: Option<Entry>,
}

/// Scan locks of the folder spaces a change touches, held until it is done. They also keep the renames the change
/// made on disk, and the folders it made: unless `committed` is called, dropping them puts those renames back (still
/// holding the locks), newest first, then removes those folders.
/// And they keep what the change left to finish after its transaction (tree/changes.rs): once it is committed, that is
/// finished in the background, the locks held until it is done.
pub struct SpaceLocks {
    pub(super) st: AppState,
    pub(super) held: Vec<(String, OwnedMutexGuard<()>)>,
    pub(super) renamed: crate::sync::Mutex<Vec<Renamed>>,
    pub(super) made: crate::sync::Mutex<Vec<Pinned>>,
    pub(super) unfinished: crate::sync::Mutex<Vec<changes::Unfinished>>,
    pub(super) committed: std::sync::atomic::AtomicBool,
    /// The change's commit is under way (`commit`): dropped then, it may be in the database or not
    pub(super) committing: std::sync::atomic::AtomicBool,
}

impl SpaceLocks {
    /// Whether the server keeps a trash (`single_user::keeps_history`)
    pub fn keeps_history(&self) -> bool {
        crate::single_user::keeps_history(&self.st)
    }

    /// An item of a folder space must be in a locked space (it could have moved to another one meanwhile)
    pub fn check(&self, n: &Node) -> AppResult<()> {
        if n.in_folder_space() && !self.held.iter().any(|(d, _)| d == n.drive()) {
            return Err(AppError::conflict("Something changed at the same time. Try again."));
        }
        Ok(())
    }

    pub(super) fn note(&self, now: Pinned, was: Pinned, made: Option<Pinned>) {
        self.note_journaled(now, was, made, None);
    }

    /// `note`, for a rename written into the space's journal (`journal`)
    pub(super) fn note_journaled(&self, now: Pinned, was: Pinned, made: Option<Pinned>, journal: Option<Entry>) {
        self.renamed.lock().push(Renamed { now, was, made, journal });
    }

    /// A folder the change made, removed again (when empty) should it fail
    pub(super) fn note_made(&self, dir: Pinned) {
        self.made.lock().push(dir);
    }

    /// What the change leaves to finish after its transaction, if anything
    pub fn later(&self, unfinished: Option<changes::Unfinished>) {
        self.unfinished.lock().extend(unfinished);
    }

    /// Commits `tx`, the change these locks hold, then `committed`. Dropped while the commit is under way (its request
    /// given up, a timeout), the change may well be in the database: its renames then stay as they are, with their
    /// entries in the journal, for the next scan to settle by what the index says (journal.rs), rather than be put
    /// back under an index that has them.
    pub async fn commit(&self, tx: sqlx::Transaction<'_, sqlx::Sqlite>) -> AppResult<()> {
        self.commit_started();
        match tx.commit().await {
            Ok(()) => {
                self.committed();
                Ok(())
            }
            // Refused: rolled back, so its renames are put back as for any failed change
            Err(e) => {
                self.committing.store(false, std::sync::atomic::Ordering::SeqCst);
                Err(e.into())
            }
        }
    }

    pub(super) fn commit_started(&self) {
        self.committing.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The change is in the index: its renames stay, and what it left to finish is finished once the locks go
    pub fn committed(&self) {
        let renamed = std::mem::take(&mut *self.renamed.lock());
        remove_entries_later(renamed.into_iter().filter_map(|r| r.journal).collect());
        self.made.lock().clear();
        self.committed.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for SpaceLocks {
    fn drop(&mut self) {
        let unfinished = std::mem::take(self.unfinished.get_mut());
        if *self.committed.get_mut() && !unfinished.is_empty() {
            let held = std::mem::take(&mut self.held).into_iter().map(|(_, g)| g).collect();
            changes::finish_later(&self.st, unfinished, held);
        }
        let renamed = std::mem::take(self.renamed.get_mut());
        let made = std::mem::take(self.made.get_mut());
        if renamed.is_empty() && made.is_empty() {
            return;
        }
        // Dropped while committing: left for the journal (`commit`)
        if !*self.committed.get_mut() && *self.committing.get_mut() {
            tracing::warn!("A change to a folder space stopped while it was being committed: the next scan settles its {} rename(s)", renamed.len());
            return;
        }
        let undo = move || {
            put_back(renamed);
            // What was put in them is back where it was
            for dir in made.into_iter().rev() {
                let _ = std::fs::remove_dir(dir.as_path());
            }
        };
        // A disk that doesn't answer is waited for on a blocking thread, the locks held until it is done
        if self.held.iter().any(|(d, _)| stuck(d)) {
            let held = std::mem::take(&mut self.held);
            tokio::task::spawn_blocking(move || {
                undo();
                drop(held);
            });
            return;
        }
        // Else undone before the change reports its failure, the async worker handing its other tasks to another
        // thread meanwhile (the server's runtime; tests run on one thread)
        match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
            Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(undo),
            _ => undo(),
        }
    }
}

pub(super) fn put_back(renamed: Vec<Renamed>) {
    for r in renamed.into_iter().rev() {
        match rename_new(r.now.as_path(), r.was.as_path()) {
            Ok(()) => {
                if let Some(made) = r.made {
                    let _ = std::fs::remove_dir(made.as_path());
                }
                if let Some(entry) = r.journal {
                    entry.remove();
                }
            }
            Err(e) => tracing::error!("Couldn't put {:?} back after a failed change: {e}", r.was.name().unwrap_or_default()),
        }
    }
}

/// Locks the folder spaces holding these items (ids, or aliases such as `root`), always in the same order
pub async fn lock(st: &AppState, user: &User, ids: &[&str]) -> AppResult<SpaceLocks> {
    let ids: Vec<&str> = ids.iter().filter_map(|id| tree::resolve_alias(user, id).ok()).collect();
    let drives: Vec<(String, bool)> = sqlx::query_as(
        "SELECT DISTINCT n.drive_id, d.read_only FROM nodes n JOIN drives d ON d.id = n.drive_id
         WHERE d.mode = 'folder' AND n.id IN (SELECT value FROM json_each(?)) ORDER BY n.drive_id",
    )
    .bind(serde_json::to_string(&ids).unwrap())
    .fetch_all(&st.db)
    .await?;
    let mut held = Vec::with_capacity(drives.len());
    let mut changed = Vec::with_capacity(drives.len());
    for (d, read_only) in drives {
        let guard = lock_space(st, &d).await;
        if !read_only {
            changed.push(d.clone());
        }
        held.push((d, guard));
    }
    // Their folders answer, before the change takes the write lock. A read-only space is never changed: its folder isn't
    // looked at, so the change is refused for what it is, also where the folder couldn't be given its marker
    for d in &changed {
        ready(st, d).await?;
    }
    Ok(SpaceLocks {
        st: st.clone(),
        held,
        renamed: Default::default(),
        made: Default::default(),
        unfinished: Default::default(),
        committed: Default::default(),
        committing: Default::default(),
    })
}

/// `lock`, for a request about these items: only the spaces where the user may see one of them. Holding a space's
/// lock, and waiting for its disk to answer, isn't for anyone who knows an item's id; the change then finds the items
/// it can't see, as it would without the lock.
pub async fn lock_seen(st: &AppState, user: &User, ids: &[&str]) -> AppResult<SpaceLocks> {
    let ids: Vec<&str> = ids.iter().filter_map(|id| tree::resolve_alias(user, id).ok()).collect();
    let in_folders: Vec<(String,)> = sqlx::query_as(
        "SELECT n.id FROM nodes n JOIN drives d ON d.id = n.drive_id
         WHERE d.mode = 'folder' AND n.id IN (SELECT value FROM json_each(?)) ORDER BY n.drive_id",
    )
    .bind(serde_json::to_string(&ids).unwrap())
    .fetch_all(&st.db)
    .await?;
    let mut c = st.db.acquire().await?;
    let mut seen: Vec<String> = Vec::new();
    let mut spaces = std::collections::HashSet::new();
    for (id,) in in_folders {
        let Some(node) = tree::get_node(&mut c, &id).await? else { continue };
        // One item the user may see is enough for its space
        if !spaces.contains(node.drive()) && tree::role_on(&mut c, user, &node).await?.is_some() {
            spaces.insert(node.drive().to_string());
            seen.push(id);
        }
    }
    drop(c);
    lock(st, user, &seen.iter().map(String::as_str).collect::<Vec<_>>()).await
}

pub async fn lock_space(st: &AppState, drive_id: &str) -> OwnedMutexGuard<()> {
    #[cfg(test)]
    let _waiting = testing::Waiting::new(drive_id);
    crate::folders::drive_lock(st, drive_id).lock_owned().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    /// Renames `from` to `to` in the space's folder `root` (making the folder `made` for it first), as a change does,
    /// and notes it in `locks`
    fn rename(locks: &SpaceLocks, root: &Path, from: &str, to: &str, made: Option<&str>) {
        let root = Pinned::root(root).unwrap();
        let made = made.map(|m| {
            std::fs::create_dir(root.as_path().join(m)).unwrap();
            root.join(m).unwrap()
        });
        let (was, now) = (root.join(from).unwrap(), root.join(to).unwrap());
        rename_new(was.as_path(), now.as_path()).unwrap();
        locks.note(now, was, made);
    }

    #[tokio::test]
    async fn renames_of_a_change_that_fails_are_put_back_even_when_the_disk_hangs() {
        let env = testutil::env().await;
        let admin = env.admin().await;
        let space = env.folder_space("Shared").await;
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(space.dir.join(name), name).unwrap();
        }

        // A change that fails: its renames are put back, newest first, and the folders it made removed
        let locks = lock(&env.st, &admin, &[&space.root]).await.unwrap();
        rename(&locks, &space.dir, "a.txt", "trash/a.txt", Some("trash"));
        rename(&locks, &space.dir, "b.txt", "a.txt", None);
        drop(locks);
        assert_eq!(std::fs::read(space.dir.join("a.txt")).unwrap(), b"a.txt");
        assert_eq!(std::fs::read(space.dir.join("b.txt")).unwrap(), b"b.txt");
        assert!(!space.dir.join("trash").exists());

        // A change that was committed keeps them
        let locks = lock(&env.st, &admin, &[&space.root]).await.unwrap();
        rename(&locks, &space.dir, "c.txt", "d.txt", None);
        locks.committed();
        drop(locks);
        assert!(space.dir.join("d.txt").exists() && !space.dir.join("c.txt").exists());

        // One dropped while its commit was under way may be in the index: its renames stay for the journal to settle
        let locks = lock(&env.st, &admin, &[&space.root]).await.unwrap();
        rename(&locks, &space.dir, "d.txt", "c.txt", None);
        locks.commit_started();
        drop(locks);
        assert!(space.dir.join("c.txt").exists() && !space.dir.join("d.txt").exists());
        std::fs::rename(space.dir.join("c.txt"), space.dir.join("d.txt")).unwrap();

        // The disk stops answering while a change holds the lock: the change fails, and the space counts as stuck
        let locks = lock(&env.st, &admin, &[&space.root]).await.unwrap();
        rename(&locks, &space.dir, "d.txt", "e.txt", None);
        let _short = testing::short_waits();
        let hung = testing::hang(&space.drive, Duration::from_secs(2));
        assert_eq!(ready(&env.st, &space.drive).await.unwrap_err().status, StatusCode::SERVICE_UNAVAILABLE);
        drop(hung);
        assert!(stuck(&space.drive));
        // Its renames are put back on a blocking thread, which the async worker doesn't wait for…
        let started = std::time::Instant::now();
        drop(locks);
        assert!(started.elapsed() < Duration::from_millis(500));
        // …and the space stays locked until they are
        let _turn = tokio::time::timeout(Duration::from_secs(10), lock_space(&env.st, &space.drive)).await.unwrap();
        assert!(space.dir.join("d.txt").exists() && !space.dir.join("e.txt").exists());
    }
}
