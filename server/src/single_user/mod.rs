//! Single-user mode (`THIRTYFILE_SINGLE_USER`): a file manager for one person in a sandbox or another trusted place.
//!
//! The mode is explicit and changes nothing for a normal server. When it is on:
//!
//! - nobody signs in: every request is the one local user, who has one space showing the folder of
//!   `THIRTYFILE_FILES` (a folder space, folders/) as "My files". The user is an ordinary user (not an administrator)
//!   who may not share, with no password and no other way in. A folder that can't be changed (a read-only mount, say)
//!   is shown as a read-only space
//! - the server listens on the loopback address unless `THIRTYFILE_ADDR` says otherwise (`app::startup`)
//! - what needs more than one person is off on the server, not only hidden: accounts, groups, permissions, sharing,
//!   the Control panel, WebDAV, S3, SFTP, FTP and monitoring. `allows` is the list of what is left, and `guard` answers
//!   everything else with 404 (these features don't exist here)
//! - with nobody to sign in, other websites would be the way in, so `guard` also refuses requests that come from
//!   another origin (browsers say so in `Sec-Fetch-Site`) and requests for any name but this computer's
//!   (`localhost`, `127.0.0.1`, `[::1]`, and `THIRTYFILE_ALLOWED_HOSTS`): a page that makes its own name point at
//!   the loopback address (DNS rebinding) is refused. Mutating requests are checked for their origin as always
//!   (`app::middleware::same_origin`).
//!
//! The data folder belongs to one mode: single-user data can't be started as a normal server, and a normal server's
//! data can't be started in single-user mode, so nobody gets in without signing in by mistake.

pub mod links;
pub mod mounts;

use std::path::Path;

use axum::{
    extract::{Request, State},
    http::{Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use sqlx::SqlitePool;

use crate::{
    db::{add_grant, begin_write, create_drive},
    error::{AppError, AppResult},
    state::AppState,
    users::{NewUser, create_user},
};

/// `users.source` of the local user: no sign-in provider and no password
const SOURCE: &str = "single_user";
const USERNAME: &str = "local";

/// What single-user mode keeps (a part of `AppState`; a normal server has none)
pub struct Memory {
    pub user_id: i64,
    /// The folders `THIRTYFILE_FILES` names, as full real paths: what is mounted inside them is shown too (mounts.rs)
    pub roots: Vec<std::path::PathBuf>,
    /// Names the server answers to besides this computer's own, lower case, without port
    allowed_hosts: Vec<String>,
    /// Trash and earlier versions are kept (`THIRTYFILE_KEEP_HISTORY`): when not, deleting is permanent
    pub keep_history: bool,
    /// Folders outside the folders of `THIRTYFILE_FILES` that links may lead to (`THIRTYFILE_LINK_TARGETS`, links.rs)
    pub link_targets: Vec<std::path::PathBuf>,
}

impl Memory {
    pub fn new(local: Local, allowed_hosts: &str, keep_history: bool) -> Memory {
        let allowed_hosts = allowed_hosts.split(',').map(|h| h.trim().trim_matches(['[', ']']).to_ascii_lowercase()).filter(|h| !h.is_empty()).collect();
        Memory { user_id: local.user_id, roots: local.roots, allowed_hosts, keep_history, link_targets: Vec::new() }
    }

    /// With the folders links may lead to (links.rs)
    pub fn with_link_targets(mut self, targets: Vec<std::path::PathBuf>) -> Memory {
        self.link_targets = targets;
        self
    }
}

/// Whether this server keeps a trash and earlier versions: always, but in single-user mode set not to
/// (`THIRTYFILE_KEEP_HISTORY`), where deleting is permanent and a save keeps nothing
pub fn keeps_history(st: &AppState) -> bool {
    st.try_part::<Memory>().is_none_or(|m| m.keep_history)
}

/// The local user and the folders shown (`prepare`)
#[derive(Debug)]
pub struct Local {
    pub user_id: i64,
    /// The folders of `THIRTYFILE_FILES`, as full real paths
    pub roots: Vec<std::path::PathBuf>,
}

/// Before a normal server starts: single-user data (a user nobody can sign in as) isn't for it
pub async fn refuse_single_user_data(db: &SqlitePool) -> AppResult<()> {
    let (found,): (bool,) = sqlx::query_as("SELECT EXISTS (SELECT 1 FROM users WHERE source = ?)").bind(SOURCE).fetch_one(db).await?;
    if found {
        return Err(AppError::bad_request(
            "This data folder belongs to single-user mode (THIRTYFILE_SINGLE_USER). Set it again, or use another data folder for a normal server.",
        ));
    }
    Ok(())
}

/// The folders `THIRTYFILE_FILES` names: a single full path (shown as "My files"), or a list of `Name=/full/path`
/// entries separated by commas, each shown as a space of its own with that name
#[derive(Debug, PartialEq)]
pub enum Folders {
    One(String),
    Named(Vec<(String, String)>),
}

/// Reads `THIRTYFILE_FILES`. A path without a name has no `=` before its first folder separator, so a folder with an `=`
/// in its name still works as the only one.
pub fn parse_folders(spec: &str) -> AppResult<Folders> {
    let spec = spec.trim();
    let named = |entry: &str| entry.split_once('=').filter(|(name, _)| !name.contains(['/', '\\'])).map(|(n, p)| (n.trim().to_string(), p.trim().to_string()));
    if !spec.split(',').any(|e| named(e).is_some()) {
        return Ok(Folders::One(spec.to_string()));
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let Some((name, path)) = named(entry) else {
            return Err(AppError::bad_request(format!("Give every folder in THIRTYFILE_FILES a name, as in Workspace=/workspace: \"{entry}\" has none")));
        };
        let name = crate::util::validate_name(&name)?;
        if path.is_empty() {
            return Err(AppError::bad_request(format!("The folder named \"{name}\" in THIRTYFILE_FILES has no path")));
        }
        if out.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
            return Err(AppError::bad_request(format!("THIRTYFILE_FILES names \"{name}\" twice")));
        }
        out.push((name, path));
    }
    Ok(Folders::Named(out))
}

/// Before the server starts in single-user mode: the local user, and their spaces showing the folders of `files`
/// (`parse_folders`). Returns the user and the folders. Choosing other folders later shows those instead (a folder no
/// longer named is left alone, and shown again if it is named again).
pub async fn prepare(db: &SqlitePool, data_dir: &Path, storage_dir: &Path, files: &str) -> AppResult<Local> {
    let wanted = match parse_folders(files)? {
        Folders::One(path) => vec![(None, path)],
        Folders::Named(list) => list.into_iter().map(|(name, path)| (Some(name), path)).collect(),
    };
    let mut roots: Vec<(Option<String>, String)> = Vec::new();
    for (name, path) in wanted {
        let root = crate::folders::check_source_in(data_dir, storage_dir, &path)?;
        for (other, taken) in &roots {
            if Path::new(&root).starts_with(taken) || Path::new(taken).starts_with(&root) {
                let shown = |n: &Option<String>| n.as_deref().map_or_else(|| "a folder".to_string(), |n| format!("\"{n}\""));
                let (first, second) = (shown(other), shown(&name));
                return Err(AppError::bad_request(format!(
                    "THIRTYFILE_FILES: {first} and {second} are the same folder or one is inside the other. Each name needs a folder of its own."
                )));
            }
        }
        roots.push((name, root));
    }
    let existing: Option<(i64,)> = sqlx::query_as("SELECT id FROM users WHERE source = ?").bind(SOURCE).fetch_optional(db).await?;
    let (others,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users WHERE source <> ?").bind(SOURCE).fetch_one(db).await?;
    if others > 0 {
        return Err(AppError::bad_request(
            "This data folder already has accounts. Single-user mode needs a new data folder (THIRTYFILE_DATA); use another one for it.",
        ));
    }
    let shown = roots.iter().map(|(_, path)| std::path::PathBuf::from(path)).collect();
    // A folder that can't be changed (a read-only mount, say) is shown read-only rather than not at all
    let roots: Vec<Root> = roots
        .into_iter()
        .map(|(name, path)| {
            let why = crate::folders::state::why_read_only(Path::new(&path));
            if let Some(why) = &why {
                tracing::warn!("The folder {path} is shown read-only: {why}");
            }
            Root { name, path, read_only: why.is_some() }
        })
        .collect();
    let mut tx = begin_write(db).await?;
    let user_id = match existing {
        Some((id,)) => id,
        None => {
            create_user(
                &mut tx,
                NewUser {
                    username: USERNAME,
                    // Not a hash: no password matches it (and there is no sign-in)
                    password_hash: crate::auth::NO_PASSWORD,
                    role: crate::auth::UserRole::User,
                    guest: false,
                    can_write: true,
                    can_delete: true,
                    can_share: false,
                    quota_bytes: 0,
                    source: SOURCE,
                    provisioned_by: None,
                    personal_space: None,
                    space_folders: None,
                },
            )
            .await?;
            let (id,): (i64,) = sqlx::query_as("SELECT id FROM users WHERE source = ?").bind(SOURCE).fetch_one(&mut *tx).await?;
            id
        }
    };
    match roots.as_slice() {
        // One folder, shown as "My files"
        [root] if root.name.is_none() => show_as_my_files(&mut tx, user_id, root).await?,
        _ => show_by_name(&mut tx, user_id, &roots).await?,
    }
    tx.commit().await?;
    Ok(Local { user_id, roots: shown })
}

/// A folder to show
struct Root {
    /// None: the only folder, shown as "My files"
    name: Option<String>,
    path: String,
    /// It can't be changed (`folders::state::why_read_only`)
    read_only: bool,
}

/// Records whether the space can be changed, which is looked at again at every start
async fn set_read_only(tx: &mut sqlx::SqliteConnection, drive: &str, read_only: bool) -> AppResult<()> {
    sqlx::query("UPDATE drives SET read_only = ? WHERE id = ?").bind(read_only).bind(drive).execute(tx).await?;
    Ok(())
}

/// Records whether a space already showing the folder can be changed now
async fn keep(tx: &mut sqlx::SqliteConnection, drive: &str, root: &Root) -> AppResult<()> {
    let (was,): (bool,) = sqlx::query_as("SELECT read_only FROM drives WHERE id = ?").bind(drive).fetch_one(&mut *tx).await?;
    set_read_only(tx, drive, root.read_only).await?;
    if was && !root.read_only {
        crate::folders::mark_opened_up(tx, drive, Path::new(&root.path)).await?;
    }
    Ok(())
}

/// Makes the space show the folder. A space whose own files can't be kept where the server is set to keep them is made
/// all the same, so the other folders are shown: `folders::state::attach_all` says why when the server starts
async fn show(tx: &mut sqlx::SqliteConnection, drive: &str, root_id: &str, root: &Root) -> AppResult<()> {
    // Before the folder is set up, which asks less of one that is only read
    set_read_only(tx, drive, root.read_only).await?;
    crate::folders::set_up_anyway(tx, drive, root_id, &root.path, None).await?;
    Ok(())
}

/// "My files" shows `root`; the spaces a list of names made are put away
async fn show_as_my_files(tx: &mut sqlx::SqliteConnection, user_id: i64, root: &Root) -> AppResult<()> {
    let space: Option<(String, String, Option<String>)> =
        sqlx::query_as("SELECT id, root_id, source_path FROM drives WHERE kind = 'personal' AND owner_id = ?").bind(user_id).fetch_optional(&mut *tx).await?;
    let (drive, root_id) = match space {
        Some((drive, root_id, shown)) => {
            // The folder chosen now: a space that showed another one shows this one
            if shown.as_deref() != Some(root.path.as_str()) {
                show(tx, &drive, &root_id, root).await?;
                sqlx::query("UPDATE drives SET last_scan_at = NULL, scan_report = NULL WHERE id = ?").bind(&drive).execute(&mut *tx).await?;
            } else {
                keep(tx, &drive, root).await?;
            }
            (drive, root_id)
        }
        None => {
            let location = crate::locations::default_location(tx).await?;
            let (drive, root_id) = create_drive(tx, crate::personal::NAME, "personal", user_id, 0, &location).await?;
            add_grant(tx, &root_id, "user", user_id, "owner", Some(user_id), None).await?;
            show(tx, &drive, &root_id, root).await?;
            (drive, root_id)
        }
    };
    sqlx::query("UPDATE drives SET disabled = 0 WHERE id = ?").bind(&drive).execute(&mut *tx).await?;
    sqlx::query("UPDATE users SET root_id = ? WHERE id = ?").bind(&root_id).bind(user_id).execute(&mut *tx).await?;
    sqlx::query("UPDATE drives SET disabled = 1 WHERE kind = 'team' AND owner_id = ?").bind(user_id).execute(&mut *tx).await?;
    Ok(())
}

/// Each folder is a space of its own with its name, and there is no "My files": a space of an earlier start that isn't
/// named now is put away (not deleted), and comes back when it is named again
async fn show_by_name(tx: &mut sqlx::SqliteConnection, user_id: i64, roots: &[Root]) -> AppResult<()> {
    sqlx::query("UPDATE drives SET disabled = 1 WHERE owner_id = ? AND kind IN ('personal', 'team')").bind(user_id).execute(&mut *tx).await?;
    sqlx::query("UPDATE users SET root_id = NULL WHERE id = ?").bind(user_id).execute(&mut *tx).await?;
    for root in roots {
        let name = root.name.as_deref().unwrap_or_default();
        let space: Option<(String,)> = sqlx::query_as("SELECT id FROM drives WHERE kind = 'team' AND owner_id = ? AND source_path = ?")
            .bind(user_id)
            .bind(&root.path)
            .fetch_optional(&mut *tx)
            .await?;
        match space {
            Some((drive,)) => {
                sqlx::query("UPDATE drives SET name = ?, disabled = 0 WHERE id = ?").bind(name).bind(&drive).execute(&mut *tx).await?;
                keep(tx, &drive, root).await?;
            }
            None => {
                let location = crate::locations::default_location(tx).await?;
                let (drive, root_id) = create_drive(tx, name, "team", user_id, 0, &location).await?;
                add_grant(tx, &root_id, "user", user_id, "owner", Some(user_id), None).await?;
                show(tx, &drive, &root_id, root).await?;
            }
        }
    }
    Ok(())
}

/// The shared space ("All files") exists in every data folder and has nothing to do here: it is switched off (once
/// it exists, which is after `prepare`)
pub async fn switch_off_shared_space(db: &SqlitePool) -> AppResult<()> {
    sqlx::query("UPDATE drives SET disabled = 1 WHERE kind = 'company'").execute(db).await?;
    Ok(())
}

/// The paths of the API that single-user mode keeps (below `/api`): files and folders, uploads, downloads, search,
/// tags, the trash, favourites, the user's own display settings, and the page's own branding
pub fn allows(method: &Method, path: &str) -> bool {
    let path = path.trim_start_matches('/');
    let mut parts = path.split('/');
    let (first, second, third) = (parts.next().unwrap_or(""), parts.next(), parts.next());
    match first {
        "files" | "uploads" | "folders" | "trash" | "search" | "recent" | "favorites" | "tags" | "smart-folders" | "download" | "archive" | "jobs" | "health"
        | "client-errors" | "branding" | "branding.css" | "spec" => true,
        // Items: everything but who may do what to them
        "nodes" => !matches!(third, Some("access" | "restriction" | "retention" | "activity")),
        // The account's own settings that make sense without an account
        "auth" => matches!((second, method), (Some("me"), &Method::GET) | (Some("language" | "style"), &Method::PUT)),
        // Spaces: the list (the interface asks for it); nothing is created or changed
        "drives" => *method == Method::GET && (second.is_none() || third == Some("analytics")),
        _ => false,
    }
}

/// Whether the request's own name (`Host`) is one the server answers to
fn host_allowed(m: &Memory, host: &str) -> bool {
    // `host` or `host:port`, `[::1]` or `[::1]:port`
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.rsplit_once(':').map_or(host, |(name, port)| if port.chars().all(|c| c.is_ascii_digit()) { name } else { host }),
    }
    .to_ascii_lowercase();
    name == "localhost" || name.ends_with(".localhost") || name == "127.0.0.1" || name == "::1" || m.allowed_hosts.contains(&name)
}

/// Refuses what single-user mode doesn't do, and what another website could make a browser do
pub async fn guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let Some(m) = st.try_part::<Memory>() else { return next.run(req).await };
    let h = req.headers();
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !host_allowed(m, host) {
        return (StatusCode::FORBIDDEN, "unknown host name: add it to THIRTYFILE_ALLOWED_HOSTS").into_response();
    }
    // Browsers say where a request comes from; only the page itself (or the address bar) may ask for anything
    if h.get("sec-fetch-site").and_then(|v| v.to_str().ok()).is_some_and(|site| !matches!(site, "same-origin" | "none")) {
        return (StatusCode::FORBIDDEN, "cross-origin request blocked").into_response();
    }
    let path = req.uri().path();
    let open = match path.strip_prefix("/api") {
        Some(api) => allows(req.method(), api),
        // The web interface (WebDAV and S3 clients use other methods, and `/dav` and `/metrics` are theirs)
        None => matches!(*req.method(), Method::GET | Method::HEAD) && !path.starts_with("/dav") && path != "/metrics",
    };
    if !open {
        return StatusCode::NOT_FOUND.into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_one_person_needs_is_allowed() {
        for (method, path) in [
            (Method::GET, "/nodes/abc/children"),
            (Method::POST, "/nodes/move"),
            (Method::PUT, "/files/abc/content"),
            (Method::POST, "/uploads"),
            (Method::GET, "/download/xyz"),
            (Method::GET, "/search"),
            (Method::GET, "/auth/me"),
            (Method::PUT, "/auth/language"),
            (Method::GET, "/drives"),
            (Method::GET, "/drives/abc/analytics"),
            (Method::GET, "/branding"),
        ] {
            assert!(allows(&method, path), "{method} {path}");
        }
        for (method, path) in [
            (Method::GET, "/admin/users"),
            (Method::GET, "/admin/settings"),
            (Method::POST, "/auth/login"),
            (Method::PUT, "/auth/password"),
            (Method::GET, "/auth/sessions"),
            (Method::POST, "/auth/app-passwords"),
            (Method::GET, "/shares"),
            (Method::POST, "/shares"),
            (Method::GET, "/public/shares/abc"),
            (Method::GET, "/shared-with-me"),
            (Method::GET, "/nodes/abc/access"),
            (Method::PUT, "/nodes/abc/restriction"),
            (Method::GET, "/nodes/abc/activity"),
            (Method::GET, "/directory"),
            (Method::GET, "/activity"),
            (Method::POST, "/drives"),
            (Method::DELETE, "/drives/abc"),
            (Method::PUT, "/grants/abc"),
            (Method::GET, "/s3/buckets"),
            (Method::GET, "/ftp/folders"),
            (Method::GET, "/notifications"),
        ] {
            assert!(!allows(&method, path), "{method} {path}");
        }
    }

    #[test]
    fn only_this_computers_names_are_answered() {
        let m = Memory::new(Local { user_id: 1, roots: vec![] }, "files.example.com, [::2]", true);
        for host in [
            "localhost",
            "localhost:8080",
            "127.0.0.1:18080",
            "[::1]:8080",
            "[::1]",
            "App.LOCALHOST:3000",
            "files.example.com",
            "Files.Example.com:8443",
            "[::2]:80",
        ] {
            assert!(host_allowed(&m, host), "{host}");
        }
        for host in ["", "evil.example.com", "evil.example.com:8080", "localhost.evil.example.com", "127.0.0.1.evil.example.com", "192.168.1.5:8080", "[::3]"] {
            assert!(!host_allowed(&m, host), "{host}");
        }
    }

    #[test]
    fn the_folders_are_one_path_or_a_list_of_named_ones() {
        assert_eq!(parse_folders(" /srv/work ").unwrap(), Folders::One("/srv/work".into()));
        // An `=` in a folder's name isn't a name
        assert_eq!(parse_folders("/srv/a=b").unwrap(), Folders::One("/srv/a=b".into()));
        assert_eq!(parse_folders(r"C:\work=1").unwrap(), Folders::One(r"C:\work=1".into()));
        assert_eq!(
            parse_folders("Workspace=/workspace, Home = /home/sandbox,").unwrap(),
            Folders::Named(vec![("Workspace".into(), "/workspace".into()), ("Home".into(), "/home/sandbox".into())])
        );
        assert_eq!(parse_folders("Work=/srv/a=b").unwrap(), Folders::Named(vec![("Work".into(), "/srv/a=b".into())]));
        for bad in ["Work=/a,/b", "Work=", "Work=/a,work=/b", "=/a", "A:B=/a"] {
            assert!(parse_folders(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn several_named_folders_are_spaces_of_their_own() {
        let (work, home) = (files_folder(), files_folder());
        let spec = format!("Workspace={},Home={}", work.display(), home.display());
        let env = crate::testutil::single_user_env(Path::new(&spec)).await;
        let app = crate::app::routes::router(env.st.clone());
        let (_, me) = call(&app, Method::GET, "/api/auth/me", &[], None).await;
        assert!(me["root_id"].is_null(), "{me}");
        let (status, drives) = call(&app, Method::GET, "/api/drives", &[], None).await;
        assert_eq!(status, StatusCode::OK, "{drives}");
        let mut names: Vec<&str> = drives.as_array().unwrap().iter().filter_map(|d| d["name"].as_str()).collect();
        names.sort();
        assert_eq!(names, ["Home", "Workspace"], "{drives}");
        // Each shows its own folder, and a change is made in that folder
        let workspace = drives.as_array().unwrap().iter().find(|d| d["name"] == "Workspace").unwrap();
        let root = workspace["root_id"].as_str().unwrap().to_string();
        let (drive,): (String,) = sqlx::query_as("SELECT id FROM drives WHERE root_id = ?").bind(&root).fetch_one(&env.st.db).await.unwrap();
        crate::folders::scan(&env.st, &drive).await.unwrap();
        let made = serde_json::json!({ "parent_id": root, "name": "Made" });
        let (status, made) = call(&app, Method::POST, "/api/folders", &[("origin", "http://localhost:8080")], Some(made)).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        assert!(work.join("Made").is_dir() && !home.join("Made").exists());
        // Starting again with one name changed, and one folder left out: that one is put away, not deleted
        let again = format!("Code={}", work.display());
        let id = prepare(&env.st.db, &env.dir, &env.dir.join("blobs"), &again).await.unwrap().user_id;
        let shown: Vec<(String,)> = sqlx::query_as("SELECT name FROM drives WHERE owner_id = ? AND kind <> 'company' AND disabled = 0 ORDER BY name")
            .bind(id)
            .fetch_all(&env.st.db)
            .await
            .unwrap();
        assert_eq!(shown, [("Code".to_string(),)]);
        let (put_away,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM drives WHERE owner_id = ? AND kind = 'team' AND disabled = 1").bind(id).fetch_one(&env.st.db).await.unwrap();
        assert_eq!(put_away, 1);
        // Back to one folder: "My files", and the named spaces go away from the list
        prepare(&env.st.db, &env.dir, &env.dir.join("blobs"), &work.to_string_lossy()).await.unwrap();
        let (_, me) = call(&app, Method::GET, "/api/auth/me", &[], None).await;
        assert!(me["root_id"].is_string(), "{me}");
        let (_, drives) = call(&app, Method::GET, "/api/drives", &[], None).await;
        assert_eq!(drives.as_array().unwrap().len(), 1, "{drives}");
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn folders_that_overlap_are_refused() {
        let work = files_folder();
        let env = crate::testutil::single_user_env(&work).await;
        let inside = work.join("Docs");
        for spec in [
            format!("A={},B={}", work.display(), inside.display()),
            format!("A={},B={}", inside.display(), work.display()),
            format!("A={},B={}", work.display(), work.display()),
        ] {
            let err = prepare(&env.st.db, &env.dir, &env.dir.join("blobs"), &spec).await.unwrap_err();
            assert!(err.message.contains("inside the other"), "{spec}: {}", err.message);
        }
        let _ = std::fs::remove_dir_all(&work);
    }

    /// Takes away, and gives back, the right to make anything in a folder
    fn writable(folder: &Path, yes: bool) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if yes { 0o755 } else { 0o555 };
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(windows)]
        {
            let me = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap(), std::env::var("USERNAME").unwrap());
            let args = if yes { ["/remove:d".to_string(), me] } else { ["/deny".to_string(), format!("{me}:(WD,AD)")] };
            assert!(std::process::Command::new("icacls").arg(folder).args(args).output().unwrap().status.success());
        }
    }

    async fn is_read_only(db: &SqlitePool, name: &str) -> bool {
        let (read_only,): (bool,) = sqlx::query_as("SELECT read_only FROM drives WHERE name = ? AND disabled = 0").bind(name).fetch_one(db).await.unwrap();
        read_only
    }

    #[tokio::test]
    async fn a_folder_that_cant_be_written_to_is_shown_read_only() {
        let (work, assets) = (files_folder(), files_folder());
        writable(&assets, false);
        // The administrator of a Linux system writes anywhere: nothing to try then
        if std::fs::write(assets.join("probe"), b"").is_ok() {
            writable(&assets, true);
            return;
        }
        let spec = format!("Work={},Assets={}", work.display(), assets.display());
        let env = crate::testutil::single_user_env(Path::new(&spec)).await;
        let app = crate::app::routes::router(env.st.clone());
        assert!(!is_read_only(&env.st.db, "Work").await);
        assert!(is_read_only(&env.st.db, "Assets").await);
        // Its files are listed and opened
        let (drive, root): (String, String) = sqlx::query_as("SELECT id, root_id FROM drives WHERE name = 'Assets'").fetch_one(&env.st.db).await.unwrap();
        let report = crate::folders::scan(&env.st, &drive).await.unwrap();
        assert_eq!(report.error, None);
        let (status, list) = call(&app, Method::GET, &format!("/api/nodes/{root}/children"), &[], None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let items = list["items"].as_array().or(list.as_array()).unwrap();
        let top = items.iter().find(|n| n["name"] == "top.txt").unwrap_or_else(|| panic!("{list}"))["id"].as_str().unwrap().to_string();
        let (status, _) = call(&app, Method::GET, &format!("/api/files/{top}/content"), &[], None).await;
        assert_eq!(status, StatusCode::OK);
        // Nothing is changed there
        let made = serde_json::json!({ "parent_id": root, "name": "Made" });
        let (status, made) = call(&app, Method::POST, "/api/folders", &[("origin", "http://localhost:8080")], Some(made)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{made}");
        // Once it can be written to, the next start opens it up
        writable(&assets, true);
        prepare(&env.st.db, &env.dir, &env.dir.join("blobs"), &spec).await.unwrap();
        assert!(!is_read_only(&env.st.db, "Assets").await);
        let made = serde_json::json!({ "parent_id": root, "name": "Made" });
        let (status, made) = call(&app, Method::POST, "/api/folders", &[("origin", "http://localhost:8080")], Some(made)).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        assert!(assets.join("Made").is_dir());
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&assets);
    }

    use axum::{
        body::Body,
        http::{Request, header},
    };
    use serde_json::Value;
    use tower::ServiceExt;

    async fn call(app: &axum::Router, method: Method, uri: &str, headers: &[(&str, &str)], body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri).header(header::HOST, "localhost:8080");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req = req.extension(axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 5000))));
        let req = match body {
            Some(b) => req.header(header::CONTENT_TYPE, "application/json").body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        };
        let res = app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Links to a folder or file in a space shown are shortcuts to it; links elsewhere, and broken ones, aren't
    #[cfg(unix)]
    #[tokio::test]
    async fn links_into_a_space_shown_are_shortcuts() {
        let base = std::env::temp_dir().join(format!("thirtyfile-shortcuts-{}", crate::util::new_id()));
        let home = base.join("home");
        std::fs::create_dir_all(home.join("projects/app")).unwrap();
        // Old enough to be indexed by the scan (files just changed are left for the next one)
        crate::testutil::write_old(&home.join("projects/app/notes.txt"), b"notes");
        std::fs::create_dir_all(base.join("outside")).unwrap();
        let link = |to: std::path::PathBuf, name: &str| std::os::unix::fs::symlink(to, home.join(name)).unwrap();
        link(home.join("projects/app"), "app");
        link(home.join("projects/app/notes.txt"), "notes.txt");
        link(home.clone(), "home");
        link(base.join("outside"), "outside");
        link(base.join("missing"), "broken");
        // Neither a file nor a folder, and a name that can't be shown
        let fifo = std::ffi::CString::new(home.join("pipe").to_string_lossy().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        crate::testutil::write_old(&home.join("two\nlines.txt"), b"x");
        let env = crate::testutil::single_user_env(&home).await;
        let app = crate::app::routes::router(env.st.clone());
        let (_, me) = call(&app, Method::GET, "/api/auth/me", &[], None).await;
        let root = me["root_id"].as_str().unwrap().to_string();
        let drive = env.drive_of(&root).await;
        crate::folders::scan(&env.st, &drive).await.unwrap();
        let (status, body) = call(&app, Method::GET, &format!("/api/nodes/{root}/shortcuts"), &[], None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        // What leads elsewhere, or nowhere, isn't a shortcut: it is named as left out, so the folder doesn't look emptier
        // than it is
        assert_eq!(
            body["left_out"],
            serde_json::json!([
                { "name": "broken", "reason": "link" },
                { "name": "outside", "reason": "link" },
                { "name": "pipe", "reason": "other" },
                { "name": "two\u{fffd}lines.txt", "reason": "name" },
            ]),
            "{body}"
        );
        assert_eq!(body["left_out_total"], 4);
        let found = &body["shortcuts"];
        let names: Vec<&str> = found.as_array().unwrap().iter().filter_map(|s| s["name"].as_str()).collect();
        assert_eq!(names, ["app", "home", "notes.txt"], "{found}");
        let (app_id, _) = env.node_at(&drive, "projects/app").await.unwrap();
        let (notes_id, _) = env.node_at(&drive, "projects/app/notes.txt").await.unwrap();
        assert_eq!(found[0], serde_json::json!({ "name": "app", "kind": "folder", "target_id": app_id, "via": "link" }));
        assert_eq!(found[1]["target_id"], root.as_str());
        assert_eq!(found[2], serde_json::json!({ "name": "notes.txt", "kind": "file", "target_id": notes_id, "via": "link" }));
        // Nothing changes on the disk through them: the listing doesn't hold them
        let (_, listed) = call(&app, Method::GET, &format!("/api/nodes/{root}/children"), &[], None).await;
        let listed: Vec<&str> = listed.as_array().unwrap().iter().filter_map(|n| n["name"].as_str()).collect();
        assert_eq!(listed, ["projects"], "{listed:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Set to keep no history (THIRTYFILE_KEEP_HISTORY=false): deleting is permanent, on the disk too, and leaves
    /// nothing of ThirtyFile's in the folder; a Replace deletes what it replaces; saving keeps no earlier version
    #[tokio::test]
    async fn without_history_deleting_is_permanent_and_saving_keeps_nothing() {
        let dir = std::env::temp_dir().join(format!("thirtyfile-nohistory-{}", crate::util::new_id()));
        std::fs::create_dir_all(dir.join("Docs")).unwrap();
        for (name, text) in [("gone.txt", "a"), ("Docs/inner.txt", "b"), ("kept.txt", "old"), ("over.txt", "new"), ("Docs/over.txt", "there")] {
            crate::testutil::write_old(&dir.join(name), text.as_bytes());
        }
        let env = crate::testutil::single_user_env_without_history(&dir).await;
        let app = crate::app::routes::router(env.st.clone());
        let (_, me) = call(&app, Method::GET, "/api/auth/me", &[], None).await;
        assert_eq!((me["keeps_history"].as_bool(), me["version_keep"].as_i64()), (Some(false), Some(0)), "{me}");
        let root = me["root_id"].as_str().unwrap().to_string();
        let drive = env.drive_of(&root).await;
        crate::folders::scan(&env.st, &drive).await.unwrap();
        let id = |rel: &'static str| {
            let env = &env;
            let drive = drive.clone();
            async move { env.node_at(&drive, rel).await.map(|(id, _)| id) }
        };
        let settle = || async {
            // What a change leaves to do after it is committed (the deletion for good) runs in the background
            for _ in 0..100 {
                if !dir.join(crate::fsops::DELETING_DIR).exists() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };

        // Delete: a file, and a folder with a file in it
        let (gone, docs) = (id("gone.txt").await.unwrap(), id("Docs").await.unwrap());
        let (status, body) = call(&app, Method::POST, "/api/nodes/trash", &[], Some(serde_json::json!({ "ids": [gone, docs.clone()] }))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        settle().await;
        assert!(!dir.join("gone.txt").exists() && !dir.join("Docs").exists());
        let (_, trash) = call(&app, Method::GET, "/api/trash", &[], None).await;
        assert_eq!(trash.as_array().map(Vec::len).unwrap_or_else(|| trash["items"].as_array().unwrap().len()), 0, "{trash}");
        assert!(id("Docs/inner.txt").await.is_none());

        // Saving keeps no earlier version
        let kept = id("kept.txt").await.unwrap();
        let (status, body) = call(&app, Method::PUT, &format!("/api/files/{kept}/content"), &[], Some(serde_json::json!("new text"))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (_, versions) = call(&app, Method::GET, &format!("/api/files/{kept}/versions"), &[], None).await;
        assert_eq!(versions.as_array().unwrap().len(), 0, "{versions}");

        // A move that replaces: what it replaces is deleted for good
        std::fs::create_dir_all(dir.join("Docs")).unwrap();
        crate::testutil::write_old(&dir.join("Docs/over.txt"), b"there");
        crate::folders::scan(&env.st, &drive).await.unwrap();
        let (over, docs) = (id("over.txt").await.unwrap(), id("Docs").await.unwrap());
        let replace = serde_json::json!({ "ids": [over.clone()], "dest_id": docs, "resolutions": { over: "replace" } });
        let (status, body) = call(&app, Method::POST, "/api/nodes/move", &[], Some(replace)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        settle().await;
        assert_eq!(std::fs::read_to_string(dir.join("Docs/over.txt")).unwrap(), "new");
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(!names.iter().any(|n| n.starts_with(".thirtyfile-deleting")), "{names:?}");
        let (_, trash) = call(&app, Method::GET, "/api/trash", &[], None).await;
        assert_eq!(trash.as_array().map(Vec::len).unwrap_or_else(|| trash["items"].as_array().unwrap().len()), 0, "{trash}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A link to a folder in a folder THIRTYFILE_LINK_TARGETS allows opens as a space of its own, which isn't listed
    /// with the others; a link to anywhere else is still only named as left out
    #[cfg(unix)]
    #[tokio::test]
    async fn links_to_allowed_folders_open_as_spaces_of_their_own() {
        let base = std::env::temp_dir().join(format!("thirtyfile-linktargets-{}", crate::util::new_id()));
        let (home, opt) = (base.join("home"), base.join("opt"));
        std::fs::create_dir_all(home.join(".agents/skills")).unwrap();
        std::fs::create_dir_all(opt.join("pdf")).unwrap();
        crate::testutil::write_old(&opt.join("pdf/SKILL.md"), b"skill");
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(opt.join("pdf"), home.join(".agents/skills/pdf")).unwrap();
        std::os::unix::fs::symlink(base.join("elsewhere"), home.join(".agents/skills/other")).unwrap();
        let env = crate::testutil::single_user_env_linking(&home, vec![std::fs::canonicalize(&opt).unwrap()]).await;
        let app = crate::app::routes::router(env.st.clone());
        let (_, me) = call(&app, Method::GET, "/api/auth/me", &[], None).await;
        let root = me["root_id"].as_str().unwrap().to_string();
        crate::folders::scan(&env.st, &env.drive_of(&root).await).await.unwrap();
        let (agents, _) = env.node_at(&env.drive_of(&root).await, ".agents/skills").await.unwrap();
        let (status, body) = call(&app, Method::GET, &format!("/api/nodes/{agents}/shortcuts"), &[], None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["left_out"], serde_json::json!([{ "name": "other", "reason": "link" }]), "{body}");
        let pdf = &body["shortcuts"][0];
        assert_eq!((pdf["name"].as_str(), pdf["kind"].as_str(), pdf["via"].as_str()), (Some("pdf"), Some("folder"), Some("link")), "{body}");
        // The space shows the folder, and is marked as reached through links (the lists leave it out)
        let target = pdf["target_id"].as_str().unwrap().to_string();
        crate::folders::scan(&env.st, &env.drive_of(&target).await).await.unwrap();
        let (_, listed) = call(&app, Method::GET, &format!("/api/nodes/{target}/children"), &[], None).await;
        let names: Vec<&str> = listed.as_array().unwrap().iter().filter_map(|n| n["name"].as_str()).collect();
        assert_eq!(names, ["SKILL.md"], "{listed}");
        let (_, drives) = call(&app, Method::GET, "/api/drives", &[], None).await;
        let shown = drives.as_array().unwrap().iter().find(|d| d["root_id"] == target.as_str()).unwrap();
        assert_eq!(shown["linked"], true, "{shown}");
        // Listed again: the same space
        let (_, again) = call(&app, Method::GET, &format!("/api/nodes/{agents}/shortcuts"), &[], None).await;
        assert_eq!(again["shortcuts"][0]["target_id"], target.as_str());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn files_folder() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("thirtyfile-files-{}", crate::util::new_id()));
        std::fs::create_dir_all(dir.join("Docs")).unwrap();
        std::fs::write(dir.join("Docs").join("note.txt"), b"hello").unwrap();
        std::fs::write(dir.join("top.txt"), b"top").unwrap();
        // Files changed in the last seconds are left for a later scan
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for f in [dir.join("Docs").join("note.txt"), dir.join("top.txt")] {
            std::fs::File::options().write(true).open(f).unwrap().set_modified(old).unwrap();
        }
        dir
    }

    #[tokio::test]
    async fn anyone_reaching_the_server_is_the_local_user_with_the_folder_as_their_files() {
        let files = files_folder();
        let env = crate::testutil::single_user_env(&files).await;
        let app = crate::app::routes::router(env.st.clone());
        let (status, me) = call(&app, Method::GET, "/api/auth/me", &[], None).await;
        assert_eq!(status, StatusCode::OK, "{me}");
        assert_eq!((me["single_user"].clone(), me["role"].clone(), me["can_share"].clone()), (true.into(), "user".into(), false.into()), "{me}");
        assert!(me["shared_root"].is_null(), "{me}");
        // A cookie from an earlier life makes no difference, and nobody can sign in
        let (status, _) = call(&app, Method::GET, "/api/auth/me", &[("cookie", "tf_session=abc")], None).await;
        assert_eq!(status, StatusCode::OK);
        let login = serde_json::json!({ "username": "local", "password": "" });
        assert_eq!(call(&app, Method::POST, "/api/auth/login", &[], Some(login)).await.0, StatusCode::NOT_FOUND);
        // The folder's files are the space's files
        let root = me["root_id"].as_str().unwrap().to_string();
        let (drive,): (String,) = sqlx::query_as("SELECT id FROM drives WHERE root_id = ?").bind(&root).fetch_one(&env.st.db).await.unwrap();
        crate::folders::scan(&env.st, &drive).await.unwrap();
        let (status, list) = call(&app, Method::GET, &format!("/api/nodes/{root}/children"), &[], None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let items = list["items"].as_array().or(list.as_array()).unwrap();
        let names: Vec<&str> = items.iter().filter_map(|n| n["name"].as_str()).collect();
        assert_eq!(names, ["Docs", "top.txt"], "{list}");
        // Making a folder makes it on the disk
        let made = serde_json::json!({ "parent_id": root, "name": "Made" });
        let (status, made) = call(&app, Method::POST, "/api/folders", &[("origin", "http://localhost:8080")], Some(made)).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        assert!(files.join("Made").is_dir());
        let _ = std::fs::remove_dir_all(&files);
    }

    #[tokio::test]
    async fn what_needs_more_than_one_person_isnt_there() {
        let files = files_folder();
        let env = crate::testutil::single_user_env(&files).await;
        let app = crate::app::routes::router(env.st.clone());
        let (_, me) = call(&app, Method::GET, "/api/auth/me", &[], None).await;
        let root = me["root_id"].as_str().unwrap().to_string();
        for (method, uri) in [
            (Method::GET, "/api/admin/users".to_string()),
            (Method::GET, "/api/admin/settings".to_string()),
            (Method::GET, "/api/admin/groups".to_string()),
            (Method::GET, "/api/shares".to_string()),
            (Method::POST, "/api/shares".to_string()),
            (Method::GET, "/api/shared-with-me".to_string()),
            (Method::GET, format!("/api/nodes/{root}/access")),
            (Method::GET, "/api/directory".to_string()),
            (Method::GET, "/api/auth/sessions".to_string()),
            (Method::GET, "/api/s3/buckets".to_string()),
            (Method::GET, "/metrics".to_string()),
            (Method::GET, "/dav/".to_string()),
            (Method::from_bytes(b"PROPFIND").unwrap(), "/".to_string()),
        ] {
            let (status, _) = call(&app, method.clone(), &uri, &[], None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
        }
        let _ = std::fs::remove_dir_all(&files);
    }

    #[tokio::test]
    async fn other_websites_and_other_names_are_refused() {
        let files = files_folder();
        let env = crate::testutil::single_user_env(&files).await;
        let app = crate::app::routes::router(env.st.clone());
        for headers in [&[("sec-fetch-site", "cross-site")][..], &[("sec-fetch-site", "same-site")]] {
            assert_eq!(call(&app, Method::GET, "/api/auth/me", headers, None).await.0, StatusCode::FORBIDDEN, "{headers:?}");
        }
        for headers in [&[("sec-fetch-site", "same-origin")][..], &[("sec-fetch-site", "none")]] {
            assert_eq!(call(&app, Method::GET, "/api/auth/me", headers, None).await.0, StatusCode::OK, "{headers:?}");
        }
        // A name that points at this computer (DNS rebinding) isn't this computer's
        let rebinding = Request::builder()
            .uri("/api/auth/me")
            .header(header::HOST, "rebind.example.com:8080")
            .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 5000))))
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.clone().oneshot(rebinding).await.unwrap().status(), StatusCode::FORBIDDEN);
        // Changes from another origin are refused, as in every mode
        let made = serde_json::json!({ "parent_id": "x", "name": "Evil" });
        assert_eq!(call(&app, Method::POST, "/api/folders", &[("origin", "http://evil.example.com")], Some(made)).await.0, StatusCode::FORBIDDEN);
        assert!(!files.join("Evil").exists());
        let _ = std::fs::remove_dir_all(&files);
    }

    #[tokio::test]
    async fn the_data_folder_belongs_to_one_mode() {
        let files = files_folder();
        let env = crate::testutil::single_user_env(&files).await;
        // A normal server doesn't start on single-user data, and the other way round
        assert!(refuse_single_user_data(&env.st.db).await.is_err());
        let normal = crate::testutil::env().await;
        assert!(refuse_single_user_data(&normal.st.db).await.is_ok());
        let err = prepare(&normal.st.db, &normal.dir, &normal.dir.join("blobs"), &files.to_string_lossy()).await.unwrap_err();
        assert!(err.message.contains("already has accounts"), "{}", err.message);
        // Folders that can't be the files
        let missing = files.join("nothing-here").to_string_lossy().into_owned();
        assert!(prepare(&env.st.db, &env.dir, &env.dir.join("blobs"), &missing).await.is_err());
        assert!(prepare(&env.st.db, &env.dir, &env.dir.join("blobs"), &env.dir.to_string_lossy()).await.is_err());
        // Starting again with another folder shows that one in the same space
        let other = files_folder();
        let id = prepare(&env.st.db, &env.dir, &env.dir.join("blobs"), &other.to_string_lossy()).await.unwrap().user_id;
        let (shown,): (String,) =
            sqlx::query_as("SELECT source_path FROM drives WHERE owner_id = ? AND kind = 'personal'").bind(id).fetch_one(&env.st.db).await.unwrap();
        let expected = crate::folders::check_source_in(&env.dir, &env.dir.join("blobs"), &other.to_string_lossy()).unwrap();
        assert_eq!(shown, expected);
        let _ = std::fs::remove_dir_all(&files);
        let _ = std::fs::remove_dir_all(&other);
    }
}
