//! Uploads that pick up where they stopped, in a later run too. While a file is sent, where the server takes it (its
//! upload's address) is kept in the config folder (`uploads/`), under a key made of the server, the file (its full path,
//! size and time of change), where it goes and how a taken name is handled. Running the same command again finds it:
//! the server says how much arrived, and the rest is sent. A file finished in an earlier run is remembered until the
//! whole command is done, so running it again neither sends it twice nor finds its own file in the way. A file that
//! changed meanwhile has another key, and starts again. The server forgets unfinished uploads after a week, and so do
//! these notes.

use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::config;

/// How long the server keeps an unfinished upload (`UPLOAD_TTL`): notes older than that lead nowhere
const KEPT: Duration = Duration::from_secs(7 * 24 * 3600);

/// What is known of one file's upload
#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq)]
pub struct State {
    /// Where the server takes it (`/api/uploads/<id>`), while it isn't finished
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// The file it became, once finished
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
}

/// The note of one file's upload
pub struct Note {
    dir: PathBuf,
    name: String,
}

/// A stable 64-bit hash (FNV-1a): the same key in every release, unlike the standard library's
pub fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// What names a file's upload: everything that has to be the same for it to go on
pub struct Key<'a> {
    pub server: &'a str,
    pub file: &'a Path,
    pub size: u64,
    pub folder: &'a str,
    pub rel: &'a str,
    pub name: &'a str,
    pub on_conflict: &'a str,
}

impl Note {
    /// The note for a file's upload; None when there is no config folder to keep it in
    pub fn of(key: &Key) -> Option<Note> {
        let full = std::fs::canonicalize(key.file).ok()?;
        let changed = std::fs::metadata(&full).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        let text = format!("{}\n{}\n{}\n{changed}\n{}\n{}\n{}\n{}", key.server, full.display(), key.size, key.folder, key.rel, key.name, key.on_conflict);
        Some(Note { dir: config::dir().ok()?.join("uploads"), name: format!("{:016x}.json", fnv(&text)) })
    }

    pub fn load(&self) -> State {
        std::fs::read(self.dir.join(&self.name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Keeps what is known (a note that can't be written only means no resuming later)
    pub fn save(&self, state: &State) {
        let _ = std::fs::remove_file(self.dir.join(&self.name));
        let _ = config::write_private(&self.dir, &self.name, &serde_json::to_vec(state).unwrap_or_default());
    }

    pub fn forget(&self) {
        let _ = std::fs::remove_file(self.dir.join(&self.name));
    }
}

/// Removes the notes older than the server keeps an upload
pub fn clean_old() {
    let Ok(dir) = config::dir().map(|d| d.join("uploads")) else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age > KEPT);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_the_same_in_every_release() {
        assert_eq!(fnv(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv("a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn a_note_keeps_where_an_upload_goes_and_what_it_became() {
        let dir = std::env::temp_dir().join(format!("tfile-resume-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let note = Note { dir: dir.clone(), name: "x.json".into() };
        assert_eq!(note.load(), State::default());
        note.save(&State { location: Some("/api/uploads/u1".into()), node: None });
        assert_eq!(note.load().location.as_deref(), Some("/api/uploads/u1"));
        note.save(&State { location: None, node: Some("n1".into()) });
        assert_eq!(note.load(), State { location: None, node: Some("n1".into()) });
        note.forget();
        assert_eq!(note.load(), State::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
