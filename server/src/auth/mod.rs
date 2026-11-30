use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::{HeaderMap, header, request::Parts},
};
use serde::Serialize;

use crate::{
    error::{AppError, AppResult},
    state::AppState,
    util::{now, sha256_hex},
};

pub mod api_tokens;
pub mod app_passwords;
pub mod pending;
pub mod sftp;

pub const SESSION_COOKIE: &str = "tf_session";
pub(crate) const SESSION_TTL: i64 = 30 * 24 * 3600;
/// A session not used for this long ends before its time (a browser left signed in on a computer no longer used)
pub(crate) const SESSION_IDLE: i64 = 14 * 24 * 3600;

/// Sessions last used (or, never used, made) before this have ended for being idle
pub(crate) fn idle_before() -> i64 {
    now() - SESSION_IDLE
}
const FAIL_WINDOW: i64 = 15 * 60;
/// Limit on consecutive failures for one username from one IP (counted per username + IP, so an attacker can't use it to lock the real user out from elsewhere)
pub const FAIL_LIMIT: usize = 5;
/// Limit on total failures from one IP within the time window (blocks attempts against many usernames)
pub const IP_FAIL_LIMIT: usize = 30;
/// Failures against one account (from any address) before each further attempt has to wait
pub(crate) const ACCOUNT_FREE_FAILURES: usize = 10;
/// The longest wait between attempts against one account; the account itself is never locked
pub(crate) const ACCOUNT_MAX_DELAY: i64 = 60;

pub async fn hash_password(password: String) -> AppResult<String> {
    tokio::task::spawn_blocking(move || {
        // password-hash generates a random 16-byte salt from the OS RNG
        Argon2::default().hash_password(password.as_bytes()).map(|h| h.to_string()).map_err(AppError::internal)
    })
    .await?
}

/// Whether the cookie carries `expected` (an HMAC value): compared in constant time, so response timing can't be used to guess it
pub fn cookie_matches(headers: &HeaderMap, name: &str, expected: &str) -> bool {
    use subtle::ConstantTimeEq;
    get_cookie(headers, name).is_some_and(|v| v.len() == expected.len() && v.as_bytes().ct_eq(expected.as_bytes()).into())
}

/// Password hashing runs on at most this many threads at once: a flood of sign-in attempts queues instead of taking
/// every blocking thread (and all CPU cores) for ~100 ms each
fn hash_permits() -> &'static tokio::sync::Semaphore {
    static S: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    S.get_or_init(|| tokio::sync::Semaphore::new(std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(2, 8)))
}

/// A valid hash no password matches, checked instead of a missing or unusable one, so the time a check takes doesn't
/// reveal whether an account exists or signs in only through single sign-on
pub(crate) const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$dGhpc2lzbm90YXJlYWxoYXNodGhpc2lzbm90";

pub async fn verify_password(password: String, hash: String) -> AppResult<bool> {
    let _permit = hash_permits().acquire().await.map_err(AppError::internal)?;
    Ok(tokio::task::spawn_blocking(move || check_password(&hash, |parsed| Argon2::default().verify_password(password.as_bytes(), parsed).is_ok())).await?)
}

/// Whether the password of which `matches` tells matches `hash`; a hash that isn't valid is checked as `DUMMY_HASH`
fn check_password(hash: &str, matches: impl FnOnce(&PasswordHash) -> bool) -> bool {
    let (usable, parsed) = match PasswordHash::new(hash) {
        Ok(p) => (true, p),
        Err(_) => (false, PasswordHash::new(DUMMY_HASH).expect("valid dummy hash")),
    };
    // Always run the check: `usable && …` would skip it and answer at once
    let matches = matches(&parsed);
    usable && matches
}

/// Stored instead of a password hash for accounts that sign in through a provider only (it isn't a valid hash, so nothing matches it)
pub const NO_PASSWORD: &str = "!";

/// The shortest password allowed, and the highest the minimum can be set to (Control panel › General)
pub const MIN_PASSWORD: usize = 6;
pub const MAX_MIN_PASSWORD: usize = 64;

/// The minimum password length currently set
pub fn min_password(st: &AppState) -> usize {
    st.system.read().min_password_length
}

pub fn validate_password(p: &str, min: usize) -> AppResult<()> {
    if p.chars().count() < min {
        return Err(AppError::bad_request(format!("Password must be at least {min} characters")));
    }
    Ok(())
}

pub fn get_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

pub fn cookie_header(st: &AppState, name: &str, value: &str, path: &str, max_age: i64) -> String {
    let secure = if st.https() { "; Secure" } else { "" };
    format!("{name}={value}; Path={path}; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")
}

pub const USER_COLS: &str = "u.id, u.username, u.display_name, u.role, u.guest, u.can_write, u.can_delete, CASE WHEN u.guest THEN 0 ELSE u.can_share END AS can_share, u.quota_bytes, CASE WHEN u.guest THEN NULL ELSE u.root_id END AS root_id, u.must_change_password";

/// What an account may do (`users.role`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[sqlx(rename_all = "lowercase")]
pub enum UserRole {
    /// An administrator
    Admin,
    /// A standard user
    User,
}

impl UserRole {
    /// A role as a request names it ("admin", "user")
    pub fn parse(s: &str) -> AppResult<UserRole> {
        match s {
            "admin" => Ok(UserRole::Admin),
            "user" => Ok(UserRole::User),
            _ => Err(AppError::bad_request("Invalid role")),
        }
    }
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct User {
    pub id: i64,
    pub username: String,
    /// Shown next to the username; may be blank
    pub display_name: String,
    pub role: UserRole,
    /// Outside account: only explicitly shared access, without a personal space or sharing privileges.
    pub guest: bool,
    pub can_write: bool,
    pub can_delete: bool,
    pub can_share: bool,
    pub quota_bytes: i64,
    /// Root folder of their personal space ("My files"); None when they have none (personal/)
    pub root_id: Option<String>,
    /// An administrator chose the password (a new account, a reset): the person sets their own before anything else
    pub must_change_password: bool,
    /// Root folder id of the shared space; None when the shared space is disabled
    #[sqlx(skip)]
    pub shared_root: Option<String>,
    /// The sign-in session (device) the request came with; None for users loaded by id
    #[sqlx(skip)]
    #[serde(skip)]
    pub session_id: Option<String>,
    /// Verified protocol context for activity records; never credentials or client-supplied headers.
    #[sqlx(skip)]
    #[serde(skip)]
    pub activity_source: Option<String>,
    /// What the API token the request signed in with allows (auth/api_tokens.rs); None for every other way of signing in
    #[sqlx(skip)]
    #[serde(skip)]
    pub api_token: Option<api_tokens::ApiToken>,
    /// A verified protocol actor may act only below this stable folder identity.
    #[sqlx(skip)]
    #[serde(skip)]
    pub protocol_root: Option<String>,
    /// Internal key identity, checked in each transaction; never serialized or accepted from an API.
    #[sqlx(skip)]
    #[serde(skip)]
    pub protocol_key: Option<String>,
    #[sqlx(skip)]
    #[serde(skip)]
    pub sftp_credential: Option<sftp::SftpCredential>,
    #[sqlx(skip)]
    #[serde(skip)]
    pub ftp_credential: Option<crate::ftp::credentials::Credential>,
}

impl User {
    pub fn is_admin(&self) -> bool {
        self.role == UserRole::Admin && !self.guest
    }

    /// Tests: the root folder of the user's personal space, which test users have
    #[cfg(test)]
    pub fn root(&self) -> &str {
        self.root_id.as_deref().expect("the user has a personal space")
    }
}

/// Refreshes account restrictions in the operation's transaction while retaining verified protocol scope.
/// A request never gains permissions that its authenticated actor did not have when it started.
pub async fn current_user(conn: &mut sqlx::SqliteConnection, actor: &User) -> AppResult<User> {
    let sql = format!("SELECT {USER_COLS} FROM users u WHERE u.id = ? AND u.disabled = 0");
    let mut current: User = sqlx::query_as(sqlx::AssertSqlSafe(sql.as_str())).bind(actor.id).fetch_optional(&mut *conn).await?.ok_or_else(AppError::unauthorized)?;
    current.guest |= actor.guest;
    if !actor.is_admin() || current.guest {
        current.role = UserRole::User;
    }
    current.can_write &= actor.can_write;
    current.can_delete &= actor.can_delete;
    current.can_share &= actor.can_share;
    if current.guest {
        current.root_id = None;
        current.can_share = false;
    }
    current.shared_root = actor.shared_root.clone();
    current.session_id = actor.session_id.clone();
    current.activity_source = actor.activity_source.clone();
    current.api_token = actor.api_token.clone();
    current.protocol_root = actor.protocol_root.clone();
    current.protocol_key = actor.protocol_key.clone();
    current.sftp_credential = actor.sftp_credential.clone();
    current.ftp_credential = actor.ftp_credential.clone();
    Ok(current)
}

pub async fn require_admin(conn: &mut sqlx::SqliteConnection, actor: &User) -> AppResult<User> {
    let current = current_user(conn, actor).await?;
    if !current.is_admin() {
        return Err(AppError::forbidden("Administrator permission required"));
    }
    Ok(current)
}

/// A session's "last used" time and address are updated at most this often, so requests don't each write to the database
pub const SESSION_TOUCH: i64 = 5 * 60;

#[derive(sqlx::FromRow)]
struct SessionRow {
    #[sqlx(flatten)]
    user: User,
    session_id: String,
    last_used_at: Option<i64>,
}

impl FromRequestParts<AppState> for User {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        let user = session_user(parts, st).await?;
        // The error log records who a failed request came from
        crate::error::note_user(user.id, &user.username);
        Ok(user)
    }
}

/// The person a request is signed in as: by app password on the routes that allow one, else by session cookie
async fn session_user(parts: &mut Parts, st: &AppState) -> Result<User, AppError> {
    // Single-user mode: nobody signs in, every request is the local user's (single_user/)
    if let Some(single) = st.try_part::<crate::single_user::Memory>() {
        let mut conn = st.db.acquire().await?;
        let mut user = user_by_id(st, &mut conn, single.user_id).await?.ok_or_else(AppError::unauthorized)?;
        user.session_id = None;
        return Ok(user);
    }
    // A request its owner approved runs as the token that asked (approvals.rs); the extension is the server's own
    if let Some(api_tokens::Approving::Run { token, approved_by }) = parts.extensions.get::<api_tokens::Approving>().cloned() {
        return api_tokens::authenticate_approved(parts, st, &token, &approved_by).await;
    }
    // App passwords and API tokens only count on the registered operations (operations/); elsewhere the header is ignored
    if parts.extensions.get::<app_passwords::AllowAppPasswords>().is_some()
        && let Some(credential) = app_passwords::credential(&parts.headers)
    {
        return match &credential {
            app_passwords::Credential::Bearer(token) if token.starts_with(api_tokens::PREFIX) => api_tokens::authenticate(parts, st, token).await,
            _ => app_passwords::authenticate(parts, st, credential).await,
        };
    }
    let token = get_cookie(&parts.headers, SESSION_COOKIE).ok_or_else(AppError::unauthorized)?;
    let sql = format!(
        "SELECT {USER_COLS}, s.id AS session_id, s.last_used_at FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = ? AND s.expires_at > ? AND COALESCE(s.last_used_at, s.created_at) > ? AND u.disabled = 0"
    );
    let ts = now();
    let row = sqlx::query_as::<_, SessionRow>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(sha256_hex(token.as_bytes()))
        .bind(ts)
        .bind(idle_before())
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::unauthorized)?;
    if row.last_used_at.is_none_or(|t| ts - t >= SESSION_TOUCH) {
        let ip = parts.extensions.get::<ConnectInfo<std::net::SocketAddr>>().map(|c| client_ip(st, c.0, &parts.headers));
        touch_session(st.clone(), row.session_id.clone(), ip);
    }
    let mut user = row.user;
    // A password an administrator chose must be changed first: until then only that (and what the page needs for
    // it) is reachable
    if user.must_change_password && !["/auth/me", "/auth/password", "/auth/logout"].iter().any(|p| parts.uri.path().ends_with(p)) {
        return Err(AppError::forbidden("Choose a new password first").with_code("password_change_required"));
    }
    user.shared_root = st.shared_root();
    user.session_id = Some(row.session_id);
    Ok(user)
}

/// Records that a session was used (in the background, so the request doesn't wait for the write)
fn touch_session(st: AppState, id: String, ip: Option<String>) {
    tokio::spawn(async move {
        let _w = st.write_lock.lock().await;
        let res = sqlx::query("UPDATE sessions SET last_used_at = ?, ip = COALESCE(?, ip) WHERE id = ?").bind(now()).bind(ip).bind(&id).execute(&st.db).await;
        if let Err(e) = res {
            tracing::debug!("Couldn't record the use of a session: {e}");
        }
    });
}

/// Loads a (non-disabled) user by id, for permission checks that don't go through a sign-in session, e.g. public share links
pub async fn user_by_id(st: &AppState, conn: &mut sqlx::SqliteConnection, id: i64) -> AppResult<Option<User>> {
    let sql = format!("SELECT {USER_COLS} FROM users u WHERE u.id = ? AND u.disabled = 0");
    let mut user = sqlx::query_as::<_, User>(sqlx::AssertSqlSafe(sql.as_str())).bind(id).fetch_optional(conn).await?;
    if let Some(u) = user.as_mut() {
        u.shared_root = st.shared_root();
    }
    Ok(user)
}

/// Extractor that only allows administrators
pub struct Admin(pub User);

impl FromRequestParts<AppState> for Admin {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        let user = User::from_request_parts(parts, st).await?;
        if !user.is_admin() {
            return Err(AppError::forbidden("Administrator permission required"));
        }
        Ok(Admin(user))
    }
}

/// Counts an attempt against `key` *before* the password is checked, so parallel requests can't all slip past the
/// limit while the first one is still hashing. Returns false (nothing recorded) when the limit is already reached.
/// A successful attempt is taken back with `attempt_succeeded`.
pub fn begin_attempt(st: &AppState, key: &str, limit: usize) -> bool {
    let mut map = st.part::<Memory>().login_failures.lock();
    let cutoff = now() - FAIL_WINDOW;
    let list = map.entry(key.to_string()).or_default();
    list.retain(|t| *t > cutoff);
    if list.len() >= limit {
        return false;
    }
    list.push(now());
    true
}

/// Counts an attempt against one account from any address. After `ACCOUNT_FREE_FAILURES` failures within the window,
/// each attempt must wait twice as long after the previous one as the one before (up to `ACCOUNT_MAX_DELAY`), which
/// slows down guessing from many addresses without letting anyone lock the real user out. Returns the seconds to wait.
pub fn begin_account_attempt(st: &AppState, key: &str) -> Result<(), i64> {
    let mut map = st.part::<Memory>().login_failures.lock();
    let ts = now();
    let list = map.entry(key.to_string()).or_default();
    list.retain(|t| *t > ts - FAIL_WINDOW);
    if list.len() >= ACCOUNT_FREE_FAILURES {
        let extra = (list.len() - ACCOUNT_FREE_FAILURES).min(6) as u32;
        let delay = (1i64 << extra).min(ACCOUNT_MAX_DELAY);
        let since = ts - list.last().copied().unwrap_or(0);
        if since < delay {
            return Err(delay - since);
        }
    }
    list.push(ts);
    Ok(())
}

/// Whether `key` already reached `limit` failures within the window. For checks that are fast (a hash of a random token
/// rather than a password hash): the attempt is checked first and only a failure is counted, with `begin_attempt`.
pub fn attempts_exhausted(st: &AppState, key: &str, limit: usize) -> bool {
    let cutoff = now() - FAIL_WINDOW;
    st.part::<Memory>().login_failures.lock().get(key).is_some_and(|list| list.iter().filter(|t| **t > cutoff).count() >= limit)
}

/// Removes the attempt recorded by `begin_attempt` (the password was right)
pub fn attempt_succeeded(st: &AppState, key: &str) {
    let mut map = st.part::<Memory>().login_failures.lock();
    if let Some(list) = map.get_mut(key) {
        list.pop();
        if list.is_empty() {
            map.remove(key);
        }
    }
}

/// Clears expired failed sign-in records (runs periodically, so large numbers of random usernames can't exhaust memory)
pub fn prune_login_failures(st: &AppState) {
    let cutoff = now() - FAIL_WINDOW;
    st.part::<Memory>().login_failures.lock().retain(|_, list| {
        list.retain(|t| *t > cutoff);
        !list.is_empty()
    });
}

/// What auth keeps in memory (a part of `AppState`)
pub struct Memory {
    /// Trust X-Forwarded-For sent by a reverse proxy
    pub trust_proxy: TrustProxy,
    /// Failed sign-in records: username → failure timestamps
    pub login_failures: crate::sync::Mutex<std::collections::HashMap<String, Vec<i64>>>,
}

impl Memory {
    pub fn new(trust_proxy: TrustProxy) -> Memory {
        Memory { trust_proxy, login_failures: Default::default() }
    }
}

/// Which reverse proxies may tell us the visitor's address (`THIRTYFILE_TRUST_PROXY`)
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TrustProxy {
    /// X-Forwarded-For is ignored
    #[default]
    Off,
    /// `true`: proxies connecting from a private or loopback address (the same host or Docker network)
    Private,
    /// A list of addresses or networks (`203.0.113.7, 10.1.0.0/16`)
    Listed(Vec<(std::net::IpAddr, u8)>),
}

impl TrustProxy {
    pub fn parse(value: &str) -> Result<TrustProxy, String> {
        let v = value.trim().to_ascii_lowercase();
        match v.as_str() {
            "" | "false" | "0" | "no" | "off" => return Ok(TrustProxy::Off),
            "true" | "1" | "yes" | "on" => return Ok(TrustProxy::Private),
            _ => {}
        }
        let invalid = |part: &str| format!("not true, false, or a list of addresses and networks: {part:?}");
        let mut list = Vec::new();
        for part in v.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (ip, bits) = part.split_once('/').unwrap_or((part, ""));
            let ip: std::net::IpAddr = ip.parse().map_err(|_| invalid(part))?;
            let max = if ip.is_ipv4() { 32 } else { 128 };
            let bits = if bits.is_empty() { max } else { bits.parse::<u8>().ok().filter(|b| *b <= max).ok_or_else(|| invalid(part))? };
            // An IPv4-mapped entry (`::ffff:172.18.0.1`, as Docker may show it) is kept as IPv4, so its prefix length
            // counts from the IPv4 part; a shorter prefix reaches past the mapped block and isn't an IPv4 network
            let canonical = ip.to_canonical();
            let bits = if ip.is_ipv6() && canonical.is_ipv4() { bits.checked_sub(96).ok_or_else(|| invalid(part))? } else { bits };
            list.push((canonical, bits));
        }
        Ok(TrustProxy::Listed(list))
    }

    pub fn enabled(&self) -> bool {
        *self != TrustProxy::Off
    }

    /// Whether a connection from `peer` may set the visitor's address
    pub fn trusts(&self, peer: std::net::IpAddr) -> bool {
        let peer = peer.to_canonical();
        match self {
            TrustProxy::Off => false,
            TrustProxy::Private => match peer {
                std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
                std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
            },
            TrustProxy::Listed(list) => list.iter().any(|(net, bits)| in_network(peer, *net, *bits)),
        }
    }
}

fn in_network(ip: std::net::IpAddr, net: std::net::IpAddr, bits: u8) -> bool {
    // A prefix longer than the address matches nothing; shifting by the full width leaves no bits (a /0 matches all)
    let mask = |len: u32| len.checked_sub(bits as u32).map(|shift| u128::MAX.checked_shl(shift).unwrap_or(0));
    match (ip, net) {
        (std::net::IpAddr::V4(a), std::net::IpAddr::V4(b)) => mask(32).is_some_and(|m| {
            let m = m as u32;
            u32::from(a) & m == u32::from(b) & m
        }),
        (std::net::IpAddr::V6(a), std::net::IpAddr::V6(b)) => mask(128).is_some_and(|m| u128::from(a) & m == u128::from(b) & m),
        _ => false,
    }
}

/// The user's IP: the TCP connection address by default; when the connection comes from a trusted reverse proxy, the
/// **last** address in X-Forwarded-For.
///
/// The last one is the connection address the reverse proxy itself saw; earlier addresses may be client-supplied (nginx's
/// `$proxy_add_x_forwarded_for` appends to the value the client sent), so they can't be used for sign-in rate limiting.
/// Connections from anywhere else can't set it, so publishing the port directly doesn't let visitors choose their address.
pub fn client_ip(st: &AppState, addr: std::net::SocketAddr, headers: &HeaderMap) -> String {
    if st.part::<Memory>().trust_proxy.trusts(addr.ip())
        && let Some(ip) = forwarded_ip(headers)
    {
        return ip;
    }
    addr.ip().to_canonical().to_string()
}

/// The part of an address used for rate limits: IPv6 addresses count per /64, the block a single connection usually gets
pub fn limit_key_ip(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>().map(|a| a.to_canonical()) {
        Ok(std::net::IpAddr::V6(v6)) => {
            let prefix = std::net::Ipv6Addr::from(u128::from(v6) & (u128::MAX << 64));
            format!("{prefix}/64")
        }
        Ok(v4) => v4.to_string(),
        Err(_) => ip.to_string(),
    }
}

fn forwarded_ip(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .next_back()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The browser's User-Agent as stored with sessions and log entries (at most 300 characters)
pub fn user_agent(headers: &HeaderMap) -> String {
    headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or_default().chars().take(300).collect()
}

/// Ends a user's sign-in sessions (all but the one whose token hash is `keep`) and removes their app passwords, API
/// tokens and password reset links: after the password changed or was reset, or two-factor sign-in was reset. Sign-ins waiting
/// for their second step end with the password they were started with (`twofactor::ticket`).
pub async fn sign_out_everywhere(conn: &mut sqlx::SqliteConnection, user_id: i64, keep: Option<&str>) -> AppResult<()> {
    sqlx::query("DELETE FROM sessions WHERE user_id = ? AND token_hash IS NOT ?").bind(user_id).bind(keep).execute(&mut *conn).await?;
    sqlx::query("DELETE FROM app_passwords WHERE user_id = ?").bind(user_id).execute(&mut *conn).await?;
    sqlx::query("DELETE FROM api_tokens WHERE user_id = ?").bind(user_id).execute(&mut *conn).await?;
    sqlx::query("DELETE FROM password_resets WHERE user_id = ?").bind(user_id).execute(&mut *conn).await?;
    Ok(())
}

/// Checks the signed-in user's current password before a sensitive change (changing it, two-factor settings).
/// Limited like signing in, so a session in the wrong hands can't be used to guess the password itself.
pub async fn confirm_password(st: &AppState, user_id: i64, password: String) -> AppResult<()> {
    let key = format!("pw:{user_id}");
    if !begin_attempt(st, &key, FAIL_LIMIT) {
        return Err(AppError::new(axum::http::StatusCode::TOO_MANY_REQUESTS, "Too many failed attempts. Try again in 15 minutes."));
    }
    let (hash,): (String,) = sqlx::query_as("SELECT password_hash FROM users WHERE id = ?").bind(user_id).fetch_one(&st.db).await?;
    if !verify_password(password, hash).await? {
        return Err(AppError::bad_request("Current password is incorrect"));
    }
    st.part::<Memory>().login_failures.lock().remove(&key);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_ip_uses_the_address_added_by_the_proxy() {
        let mut h = HeaderMap::new();
        assert_eq!(forwarded_ip(&h), None);
        // The client supplies 1.2.3.4 itself; nginx appends the actual connection address
        h.insert("x-forwarded-for", "1.2.3.4, 203.0.113.9".parse().unwrap());
        assert_eq!(forwarded_ip(&h).as_deref(), Some("203.0.113.9"));
        h.insert("x-forwarded-for", "198.51.100.7".parse().unwrap());
        assert_eq!(forwarded_ip(&h).as_deref(), Some("198.51.100.7"));
    }

    #[test]
    fn only_trusted_proxies_may_set_the_visitor_address() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        for off in ["false", "", "0", "No"] {
            assert_eq!(TrustProxy::parse(off), Ok(TrustProxy::Off));
        }
        let private = TrustProxy::parse("TRUE").unwrap();
        assert_eq!(private, TrustProxy::Private);
        // The same host, a Docker network or a LAN proxy; not a visitor connecting straight to the published port
        for peer in ["127.0.0.1", "172.17.0.1", "10.0.0.5", "192.168.1.2", "::1", "fd00::1", "::ffff:172.18.0.3"] {
            assert!(private.trusts(ip(peer)), "{peer}");
        }
        for peer in ["203.0.113.9", "8.8.8.8", "2001:db8::1", "::ffff:203.0.113.9"] {
            assert!(!private.trusts(ip(peer)), "{peer}");
        }
        let listed = TrustProxy::parse("203.0.113.7, 198.51.100.0/24, 2001:db8::/32").unwrap();
        assert!(listed.trusts(ip("203.0.113.7")) && listed.trusts(ip("198.51.100.200")) && listed.trusts(ip("2001:db8:1::5")));
        assert!(!listed.trusts(ip("203.0.113.8")) && !listed.trusts(ip("10.0.0.1")));
        assert!(TrustProxy::parse("proxy.example.com").is_err());
        assert!(TrustProxy::parse("10.0.0.0/33").is_err());
        assert!(!TrustProxy::Off.trusts(ip("127.0.0.1")));
    }

    #[test]
    fn proxy_entries_written_as_ipv4_mapped_addresses_cover_only_their_ipv4_part() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        // How Docker on a dual-stack host may show the proxy's address
        let one = TrustProxy::parse("::ffff:172.18.0.1").unwrap();
        assert_eq!(one, TrustProxy::Listed(vec![(ip("172.18.0.1"), 32)]));
        assert!(one.trusts(ip("172.18.0.1")) && one.trusts(ip("::ffff:172.18.0.1")));
        for peer in ["172.18.0.2", "203.0.113.9", "8.8.8.8", "::ffff:203.0.113.9"] {
            assert!(!one.trusts(ip(peer)), "{peer}");
        }
        // A mapped network keeps its IPv4 prefix length: /112 is a /16
        let net = TrustProxy::parse("::ffff:172.18.0.0/112").unwrap();
        assert_eq!(net, TrustProxy::Listed(vec![(ip("172.18.0.0"), 16)]));
        assert!(net.trusts(ip("172.18.200.3")) && !net.trusts(ip("172.19.0.1")) && !net.trusts(ip("10.0.0.1")));
        assert_eq!(TrustProxy::parse("::ffff:0.0.0.0/96").unwrap(), TrustProxy::Listed(vec![(ip("0.0.0.0"), 0)]));
        // A prefix shorter than the mapped block isn't an IPv4 network
        assert!(TrustProxy::parse("::ffff:172.18.0.1/64").is_err());
    }

    #[test]
    fn network_masks_never_overflow() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        // Entries can't hold these, but the check stays false instead of trusting everyone or panicking
        assert!(!in_network(ip("203.0.113.9"), ip("172.18.0.1"), 128));
        assert!(!in_network(ip("2001:db8::1"), ip("2001:db8::2"), 200));
        assert!(in_network(ip("203.0.113.9"), ip("203.0.113.9"), 32));
        assert!(in_network(ip("203.0.113.9"), ip("10.0.0.0"), 0));
    }

    #[tokio::test]
    async fn accounts_without_a_password_take_as_long_to_check() {
        // Told by the work done rather than by a clock, which a busy machine makes meaningless: a check costs what the
        // hash's algorithm and parameters say
        let cost = |h: &PasswordHash| (h.algorithm.to_string(), h.version, h.params.to_string());
        let real = hash_password(crate::testutil::password().into()).await.unwrap();
        let real = cost(&PasswordHash::new(&real).unwrap());
        // Accounts that only sign in through single sign-on store "!" as their hash
        let mut checked = None;
        let ok = check_password(NO_PASSWORD, |h| {
            checked = Some((cost(h), h.to_string()));
            true
        });
        assert!(!ok, "nothing matches an account without a password");
        let (none, hash) = checked.expect("a hash is checked all the same");
        assert_eq!(hash, DUMMY_HASH);
        assert_eq!(none, real);
        for hash in [NO_PASSWORD, DUMMY_HASH] {
            assert!(!verify_password(crate::testutil::wrong_password(), hash.into()).await.unwrap());
        }
    }

    #[test]
    fn ipv6_addresses_share_one_limit_per_64_block() {
        assert_eq!(limit_key_ip("2001:db8:1:2:aaaa::1"), limit_key_ip("2001:db8:1:2:bbbb::9"));
        assert_ne!(limit_key_ip("2001:db8:1:2::1"), limit_key_ip("2001:db8:1:3::1"));
        assert_eq!(limit_key_ip("203.0.113.9"), "203.0.113.9");
        assert_eq!(limit_key_ip("::ffff:203.0.113.9"), "203.0.113.9");
    }
}
