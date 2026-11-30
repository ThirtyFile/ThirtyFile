//! Starting the server: the data folder, the database, the settings and the background tasks, then serving until
//! a stop signal.

use std::path::PathBuf;

#[cfg(target_os = "linux")]
use crate::watch;
use crate::{
    auth, backups, branding, db, downloads, folders, jobs, location_tools, locations, logs, moves, personal, replicas, secrets, shares, sso,
    state::{AppState, Parts, Setup},
    thumbnails, tree, twofactor, upload, usage, util,
};

use super::{maintenance::spawn_maintenance, routes::router, serve::serve};

/// The server's settings: flags and THIRTYFILE_* variables (the command line is in cli.rs)
#[derive(clap::Args)]
pub struct Settings {
    /// Listen address
    /// (default 0.0.0.0:8080, and 127.0.0.1:8080 in single-user mode)
    #[arg(long, env = "THIRTYFILE_ADDR")]
    pub addr: Option<String>,
    /// Single-user mode: no sign-in, one folder (THIRTYFILE_FILES) as the files, or several named ones, no accounts, permissions or sharing.
    /// For a sandbox or another place only one trusted person reaches (the guide "Single-user mode")
    #[arg(long, env = "THIRTYFILE_SINGLE_USER", default_value = "false", value_parser = clap::builder::BoolishValueParser::new(), action = clap::ArgAction::Set)]
    pub single_user: bool,
    /// Single-user mode: the folder whose files are managed, as a full path; or several, each with a name for its
    /// space: `Workspace=/workspace,Home=/home/sandbox`
    #[arg(long, env = "THIRTYFILE_FILES")]
    pub files: Option<String>,
    /// Single-user mode: names the site answers to besides localhost, separated by commas (a host name given by
    /// port forwarding or a reverse proxy)
    #[arg(long, env = "THIRTYFILE_ALLOWED_HOSTS", default_value = "")]
    pub allowed_hosts: String,
    /// Single-user mode: `false` keeps no trash and no earlier versions. Deleting is then permanent, and a folder whose
    /// THIRTYFILE_FOLDER_STATE is on another mount can still be changed (trash and versions are what need the same
    /// mount)
    #[arg(long, env = "THIRTYFILE_KEEP_HISTORY", default_value = "true", value_parser = clap::builder::BoolishValueParser::new(), action = clap::ArgAction::Set)]
    pub keep_history: bool,
    /// Single-user mode: folders outside THIRTYFILE_FILES that symbolic links may lead to, as full paths separated by
    /// commas (`/opt/skills`). A link to a folder in one of them opens it; links elsewhere aren't followed
    #[arg(long, env = "THIRTYFILE_LINK_TARGETS")]
    pub link_targets: Option<String>,
    /// SSH file transfer listen address; access is enabled separately in Control panel
    #[arg(long, env = "THIRTYFILE_SFTP_ADDR", default_value = "0.0.0.0:2022")]
    pub sftp_addr: String,
    /// FTP receive folder listen address; disabled until enabled in Control panel
    #[arg(long, env = "THIRTYFILE_FTP_ADDR", default_value = "0.0.0.0:21")]
    pub ftp_addr: String,
    /// Ports clients connect to for passive FTP transfers
    #[arg(long, env = "THIRTYFILE_FTP_PASSIVE", default_value = "30000-30009")]
    pub ftp_passive: String,
    /// Public hostname or IPv4 address advertised for passive transfers behind NAT
    #[arg(long, env = "THIRTYFILE_FTP_PASSIVE_HOST", default_value = "")]
    pub ftp_passive_host: String,
    /// Mounted PEM certificate chain for explicit FTPS
    #[arg(long, env = "THIRTYFILE_FTP_CERT")]
    pub ftp_cert: Option<PathBuf>,
    /// Mounted PEM private key for explicit FTPS
    #[arg(long, env = "THIRTYFILE_FTP_KEY")]
    pub ftp_key: Option<PathBuf>,
    /// Keep what folder spaces that show a chosen folder keep of their own (trash, versions, the journal and the marker)
    /// in this folder instead of inside theirs, so those folders hold only their files. A full path of a folder on the
    /// same file system and mount as the spaces' folders (the guide "Storage locations")
    #[arg(long, env = "THIRTYFILE_FOLDER_STATE")]
    pub folder_state: Option<PathBuf>,
    /// Data directory (database, files, thumbnails)
    #[arg(long, env = "THIRTYFILE_DATA", default_value = "./data")]
    pub data: PathBuf,
    /// Folder for the file contents of the built-in storage location (default: blobs in the data directory)
    #[arg(long, env = "THIRTYFILE_STORAGE")]
    pub storage: Option<PathBuf>,
    /// Administrator password on first startup; if not set, a random one is generated and printed to the log
    #[arg(long, env = "THIRTYFILE_ADMIN_PASSWORD", hide_env_values = true)]
    pub admin_password: Option<String>,
    /// A file holding the administrator password for the first startup (for Docker secrets)
    #[arg(long, env = "THIRTYFILE_ADMIN_PASSWORD_FILE")]
    pub admin_password_file: Option<PathBuf>,
    /// Key that encrypts the passwords and keys saved in the database (64 hex characters); default: secret.key in the
    /// data folder, created on first start
    #[arg(long, env = "THIRTYFILE_SECRET_KEY", hide_env_values = true)]
    pub secret_key: Option<String>,
    /// A file holding that key instead (for example a Docker secret)
    #[arg(long, env = "THIRTYFILE_SECRET_KEY_FILE")]
    pub secret_key_file: Option<PathBuf>,
    /// Enable when serving over HTTPS; cookies get the Secure attribute (true/false, also 1/0, yes/no, on/off)
    #[arg(long, env = "THIRTYFILE_SECURE_COOKIE", default_value = "false", value_parser = clap::builder::BoolishValueParser::new(), action = clap::ArgAction::Set)]
    pub secure_cookie: bool,
    /// Enable when behind a reverse proxy (nginx, Caddy…): take the user's real IP from X-Forwarded-For (for sign-in rate
    /// limiting). `true` trusts proxies on private and loopback addresses; or list the proxies' addresses or networks
    #[arg(long, env = "THIRTYFILE_TRUST_PROXY", default_value = "false", value_parser = crate::auth::TrustProxy::parse)]
    pub trust_proxy: crate::auth::TrustProxy,
    /// Days to keep items in the trash, 0 = until emptied
    #[arg(long, env = "THIRTYFILE_TRASH_DAYS", default_value_t = 30, value_parser = clap::value_parser!(i64).range(0..=36500))]
    pub trash_days: i64,
    /// Upload size limit per file (MB), 0 = unlimited
    #[arg(long, env = "THIRTYFILE_MAX_UPLOAD_MB", default_value_t = 0)]
    pub max_upload_mb: u64,
    /// SQLite page cache per database connection (MB); up to 8 connections are open
    #[arg(long, env = "THIRTYFILE_DB_CACHE_MB", default_value_t = 16, value_parser = clap::value_parser!(u32).range(1..=1024))]
    pub db_cache_mb: u32,
    /// Thumbnails made at the same time (default: 1 with less than 2 GB of memory, else 2)
    #[arg(long, env = "THIRTYFILE_THUMBNAIL_JOBS", value_parser = clap::value_parser!(u32).range(1..=16))]
    pub thumbnail_jobs: Option<u32>,
}

impl Settings {
    /// Keeping no trash and no versions is for single-user mode only: a server for several people keeps them
    pub fn check_history(&self) -> Result<(), String> {
        if !self.keep_history && !self.single_user {
            return Err(
                "THIRTYFILE_KEEP_HISTORY=false is for single-user mode (THIRTYFILE_SINGLE_USER): a server for several people keeps its trash and versions".into()
            );
        }
        if self.link_targets.as_deref().is_some_and(|t| !t.trim().is_empty()) && !self.single_user {
            return Err("THIRTYFILE_LINK_TARGETS is for single-user mode (THIRTYFILE_SINGLE_USER)".into());
        }
        Ok(())
    }

    /// Where the server listens: the loopback address only in single-user mode, unless the address is set
    pub fn listen_addr(&self) -> String {
        listen_addr(self.addr.as_deref(), self.single_user)
    }
}

/// The listen address of the settings given (`Settings::listen_addr`)
pub fn listen_addr(addr: Option<&str>, single_user: bool) -> String {
    addr.map(str::to_string).unwrap_or_else(|| if single_user { "127.0.0.1:8080" } else { "0.0.0.0:8080" }.to_string())
}

/// Whether the address only reaches this computer
fn loopback(addr: &str) -> bool {
    addr.parse::<std::net::SocketAddr>().is_ok_and(|a| a.ip().is_loopback())
}

/// Holds `thirtyfile.lock` in the data folder while the server runs, so two never run on the same data at the same
/// time. Where the file system can't lock files, nothing is held.
fn lock_data(data: &std::path::Path) -> Result<Option<std::fs::File>, Box<dyn std::error::Error>> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(data.join("thirtyfile.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Err("ThirtyFile is already running with this data folder. Stop it first.".into()),
        Err(std::fs::TryLockError::Error(e)) => {
            tracing::warn!("Couldn't lock the data folder ({e}); make sure only one ThirtyFile uses it");
            Ok(None)
        }
    }
}

/// A server that has started: its data folder is locked, its background tasks run, and it is ready to serve
pub struct Server {
    pub state: AppState,
    addr: String,
    log_writer: logs::LogWriter,
    _lock: Option<std::fs::File>,
    sftp_addr: String,
    ftp: crate::ftp::Settings,
}

/// Opens the database of the data folder, with the key of the secrets saved in it
pub async fn open(cfg: &Settings) -> Result<(sqlx::SqlitePool, secrets::KeySource), Box<dyn std::error::Error>> {
    for dir in ["tmp", "thumbs"] {
        std::fs::create_dir_all(cfg.data.join(dir))?;
    }
    let key_source = secrets::KeySource::from_settings(cfg.secret_key.clone(), cfg.secret_key_file.clone(), &cfg.data);
    let key = key_source.load()?;
    secrets::init(&key);
    let db = db::connect(&cfg.data.join("drive.db"), cfg.db_cache_mb).await?;
    Ok((db, key_source))
}

/// The accounts a server starts with: the administrator (first start), or in single-user mode its one local user
/// (single_user/); and the shared space, which single-user mode switches off. Returns the local user and folders.
async fn accounts(
    cfg: &Settings,
    db: &sqlx::SqlitePool,
    storage: &std::path::Path,
    space_folders: &std::path::Path,
    addr: &str,
) -> Result<Option<crate::single_user::Local>, Box<dyn std::error::Error>> {
    let single_user = if cfg.single_user {
        let Some(files) = cfg.files.as_deref().map(str::trim).filter(|f| !f.is_empty()) else {
            return Err(
                "THIRTYFILE_SINGLE_USER needs THIRTYFILE_FILES: the full path of the folder whose files are managed, or several as Name=/path,Name=/path".into()
            );
        };
        if !loopback(addr) {
            tracing::warn!(
                "Single-user mode has no sign-in and listens on {addr}, which isn't a loopback address: everyone who can reach it can read and change the files. Make sure only you can (in Docker, publish the port as -p 127.0.0.1:8080:8080), or isolate the network"
            );
        }
        Some(crate::single_user::prepare(db, &cfg.data, storage, files).await.map_err(|e| e.message)?)
    } else {
        crate::single_user::refuse_single_user_data(db).await.map_err(|e| e.message)?;
        let password = match (&cfg.admin_password, &cfg.admin_password_file) {
            (Some(p), _) => Some(p.clone()),
            (None, Some(file)) => Some(
                std::fs::read_to_string(file)
                    .map_err(|e| format!("Can't read THIRTYFILE_ADMIN_PASSWORD_FILE {}: {e}", file.display()))?
                    .trim_end_matches(['\r', '\n'])
                    .to_string(),
            ),
            (None, None) => None,
        };
        crate::settings::bootstrap_admin(db, password.as_deref(), Some(space_folders)).await.map_err(|e| e.message)?;
        None
    };
    crate::settings::create_company_space(db, Some(space_folders)).await.map_err(|e| e.message)?;
    if single_user.is_some() {
        crate::single_user::switch_off_shared_space(db).await.map_err(|e| e.message)?;
    }
    Ok(single_user)
}

/// Starts the server on the database `open` opened: locks the data folder, loads the settings and starts the
/// background tasks
pub async fn start(cfg: Settings, storage: PathBuf, db: sqlx::SqlitePool) -> Result<Server, Box<dyn std::error::Error>> {
    let lock = lock_data(&cfg.data)?;
    let addr = cfg.listen_addr();
    // The storage folder: made with its marker on a new install. When the database records files or spaces there, a
    // missing or empty folder (a volume that isn't mounted) or one without the marker stops the start.
    let (recorded,): (bool,) =
        sqlx::query_as("SELECT EXISTS (SELECT 1 FROM blobs WHERE location_id = 'local') OR EXISTS (SELECT 1 FROM drives WHERE location_id = 'local')")
            .fetch_one(&db)
            .await?;
    crate::storage::prepare_builtin(&storage, recorded)?;
    // New spaces of the built-in location get their folders in the storage folder
    let space_folders = std::path::absolute(&storage)?;
    cfg.check_history()?;
    let link_targets = match cfg.link_targets.as_deref() {
        Some(spec) => crate::single_user::links::parse_targets(spec, &cfg.data, &storage)?,
        None => Vec::new(),
    };
    crate::folders::state::configure(cfg.folder_state.as_deref())?;
    crate::folders::state::configure_history(cfg.keep_history);
    let single_user = accounts(&cfg, &db, &storage, &space_folders, &addr).await?;
    crate::folders::state::attach_all(&db).await?;
    let secret = crate::settings::load_secret(&db).await?;
    let system = crate::settings::load_system_settings(&db).await?;
    // Settings that are probably wrong together: said once at startup
    if !cfg.secure_cookie && cfg.trust_proxy.enabled() {
        tracing::warn!("THIRTYFILE_TRUST_PROXY is on but THIRTYFILE_SECURE_COOKIE is off: if the proxy serves HTTPS, set THIRTYFILE_SECURE_COOKIE=true");
    }
    let storages = locations::load_all(&db, &storage).await?;
    let log_settings = logs::load_settings(&db).await;
    let branding = branding::load(&db).await;
    let sso_settings = sso::load(&db).await;
    let metrics_settings = crate::metrics::load(&db).await;
    if sso_settings.password_sign_in != sso::PasswordSignIn::Everyone {
        tracing::warn!(
            "Password sign-in is {} (Control panel › Single sign-on). If nobody can sign in, run `thirtyfile password-sign-in everyone`",
            sso_settings.password_sign_in.name()
        );
    }
    let (log_tx, log_rx) = logs::channel();
    // Thumbnails read the image into memory and decode it: fewer at a time, and a lower decoding limit, on small servers
    let memory = util::memory_limit();
    let small = memory.is_some_and(|m| m < 2 * 1024 * 1024 * 1024);
    let thumb_jobs = cfg.thumbnail_jobs.unwrap_or(if small { 1 } else { 2 });
    let thumb_decode_bytes = memory.map_or(thumbnails::MAX_THUMB_DECODE_BYTES, |m| (m / 8).clamp(64 * 1024 * 1024, thumbnails::MAX_THUMB_DECODE_BYTES));
    tracing::info!(
        "Memory: {}, {thumb_jobs} thumbnail(s) at a time, {} MB database cache per connection",
        memory.map_or("unknown".to_string(), util::format_bytes_u64),
        cfg.db_cache_mb
    );
    let state = AppState::new(Setup {
        db,
        storages,
        data_dir: cfg.data.clone(),
        storage_dir: storage,
        space_folders: Some(space_folders),
        secret,
        secure_cookie: cfg.secure_cookie,
        trash_days: cfg.trash_days,
        max_upload: cfg.max_upload_mb.checked_mul(1024 * 1024).ok_or("THIRTYFILE_MAX_UPLOAD_MB is too large")?,
        system,
        parts: parts(Loaded {
            trust_proxy: cfg.trust_proxy,
            thumb_jobs: thumb_jobs as usize,
            thumb_decode_bytes,
            logs: log_settings,
            log_tx,
            branding,
            sso: sso_settings,
            metrics: metrics_settings,
            single_user: single_user.map(|local| crate::single_user::Memory::new(local, &cfg.allowed_hosts, cfg.keep_history).with_link_targets(link_targets)),
        }),
    });

    let log_writer = logs::spawn_writer(state.clone(), log_rx);
    if let Err(e) = tree::recompute_usage(&state).await {
        tracing::warn!("Couldn't recompute space usage: {}", e.message);
    }
    match upload::clean_tmp(&state).await {
        Ok(n) if n > 0 => tracing::info!("Removed {n} leftover temporary files"),
        Err(e) => tracing::warn!("Couldn't clean the temporary directory: {}", e.message),
        _ => {}
    }
    // Changes of many items that a stop left unfinished: before anything scans the folder spaces they change
    if let Err(e) = tree::changes::resume(&state).await {
        tracing::warn!("Couldn't finish the changes left unfinished: {}", e.message);
    }
    spawn_maintenance(state.clone(), cfg.trash_days);
    locations::spawn_health_monitor(state.clone());
    usage::sample::spawn(state.clone());
    crate::metrics::spawn_collector(state.clone());
    crate::metrics::spawn_dashboard(state.clone());
    moves::spawn_runner(state.clone());
    backups::spawn_runner(state.clone());
    crate::access_review::spawn_reminder(state.clone());
    crate::alerts::spawn(state.clone());
    crate::file_hooks::spawn(state.clone());
    crate::directory::spawn(state.clone());
    crate::contentsearch::spawn(state.clone());
    replicas::spawn_runner(state.clone());
    personal::spawn_retry(state.clone());
    folders::spawn_scanner(state.clone());
    // Single-user mode: what is mounted inside its folders is shown too
    crate::single_user::mounts::spawn(state.clone());
    // Folder spaces on local disks report changes as they happen
    #[cfg(target_os = "linux")]
    watch::spawn_watchers(state.clone());

    let ftp = crate::ftp::Settings { address: cfg.ftp_addr, passive: cfg.ftp_passive, host: cfg.ftp_passive_host, cert: cfg.ftp_cert, key: cfg.ftp_key };
    Ok(Server { state, addr, log_writer, _lock: lock, sftp_addr: cfg.sftp_addr, ftp })
}

/// What the features' parts start with: settings, and what startup loaded from the database
pub struct Loaded {
    pub trust_proxy: auth::TrustProxy,
    /// Thumbnails made at the same time
    pub thumb_jobs: usize,
    pub thumb_decode_bytes: u64,
    pub logs: logs::LogSettings,
    pub log_tx: tokio::sync::mpsc::Sender<logs::LogEvent>,
    pub branding: branding::Branding,
    pub sso: sso::SsoSettings,
    pub metrics: crate::metrics::Settings,
    /// Single-user mode only
    pub single_user: Option<crate::single_user::Memory>,
}

/// What each feature keeps in memory: the parts of `AppState` (`state::Parts`)
pub fn parts(l: Loaded) -> Parts {
    let parts = Parts::default()
        .with(auth::Memory::new(l.trust_proxy))
        .with(thumbnails::Memory::new(l.thumb_jobs, l.thumb_decode_bytes))
        .with(logs::Memory::new(l.logs, l.log_tx))
        .with(branding::Memory::new(l.branding))
        .with(sso::Memory::new(l.sso))
        .with(crate::metrics::Memory::new(l.metrics))
        .with(twofactor::Memory::default())
        .with(crate::passkeys::state::Memory::default())
        .with(crate::directory::Memory::default())
        .with(moves::Memory::default())
        .with(backups::Memory::default())
        .with(backups::database::Memory::default())
        .with(crate::alerts::Memory::default())
        .with(crate::file_hooks::Memory::default())
        .with(crate::contentsearch::Memory::default())
        .with(replicas::Memory::default())
        .with(upload::Memory::default())
        .with(downloads::Memory::default())
        .with(jobs::Memory::default())
        .with(crate::device_login::Memory::default())
        .with(crate::approvals::Memory::default())
        .with(crate::mcp::oauth::Memory::default())
        .with(tree::Memory::default())
        // Moves, replicas and backups keep content the tree no longer refers to
        .with(tree::Keepers(vec![moves::KEEPER, replicas::KEEPER, backups::KEEPER]))
        .with(usage::Memory::default())
        .with(locations::Memory::default())
        .with(folders::Memory::default())
        .with(location_tools::Memory::default())
        .with(crate::sftp::Memory::default())
        .with(crate::s3::config::Memory::default())
        .with(crate::ftp::Memory::default())
        .with(shares::Memory::default());
    #[cfg(target_os = "linux")]
    let parts = parts.with(watch::Memory::default());
    match l.single_user {
        Some(m) => parts.with(m),
        None => parts,
    }
}

impl Server {
    /// The routes, answering with this server's state
    pub fn router(&self) -> axum::Router {
        router(self.state.clone())
    }

    /// Serves on the listen address until a stop signal
    pub async fn serve(self) -> Result<(), Box<dyn std::error::Error>> {
        // JSON requests that take longer than this are cut off (a stuck storage service, a slow provider). Requests that
        // carry a body to store, and thumbnails (which queue), are outside the limit (`untimed`); downloads stream after
        // the handler returned, so the limit doesn't apply to them either
        let db_pool = self.state.db.clone();
        let app = self.router();

        let listener = tokio::net::TcpListener::bind(&self.addr).await?;
        // They stay off in single-user mode: switching them on is part of the Control panel, which isn't there
        let sftp = crate::sftp::supervise(self.state.clone(), &self.sftp_addr);
        let ftp = crate::ftp::supervise(self.state.clone(), self.ftp.clone());
        tracing::info!("ThirtyFile started: http://{}", self.addr);
        serve(listener, app).await?;
        sftp.finish().await;
        ftp.finish().await;
        // Background loops end, giving back the connections they hold
        crate::util::stop_background();
        // Sign-in and share access events still queued are written before exiting
        self.log_writer.finish().await;
        // Let SQLite update its statistics and fold the write-ahead log into the database file
        let _ = sqlx::query("PRAGMA optimize").execute(&db_pool).await;
        // A job still running (a backup, say) holds a connection until it reaches a pause: it isn't waited for past a
        // few seconds, and continues from what it recorded at the next start
        if tokio::time::timeout(std::time::Duration::from_secs(5), db_pool.close()).await.is_err() {
            tracing::warn!("Background jobs were still running when ThirtyFile stopped; they continue at the next start");
        }
        tracing::info!("Stopped");
        Ok(())
    }
}
