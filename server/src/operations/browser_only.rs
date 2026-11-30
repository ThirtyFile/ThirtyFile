//! What only a person signed in to the browser does in the Control panel (#758): no token ever runs it, but it is
//! described (`x-thirtyfile-browser-only` in `GET /api/spec`), so that `tfile cli search`, `tfile schema` and MCP's
//! `search` can say where to do it and why. A token or an app password asking for one is answered 403 `browser_only`.
//!
//! Only some fields of an operation can be for the browser too: those are `BrowserOnlyField`s of the operation.

use axum::http::Method;

/// A route only the browser takes, and why
#[derive(Debug)]
pub struct BrowserOnly {
    pub method: &'static str,
    /// The route below `/api`
    pub path: &'static str,
    /// What a command would be called (`settings.email.update`): never one of the registry's ids
    pub id: &'static str,
    pub summary: &'static str,
    /// Why it stays in the browser
    pub reason: &'static str,
}

const SERVICE: &str = "it opens or changes a service others connect to";
const SIGN_IN: &str = "it affects sign-in, email or outside access";

const fn entry(method: &'static str, path: &'static str, id: &'static str, summary: &'static str, reason: &'static str) -> BrowserOnly {
    BrowserOnly { method, path, id, summary, reason }
}

pub const BROWSER_ONLY: &[BrowserOnly] = &[
    entry("PUT", "/admin/email", "settings.email.update", "Change the email server", SIGN_IN),
    entry("PUT", "/admin/sso", "settings.sso.update", "Change single sign-on", SIGN_IN),
    entry("PUT", "/admin/directory", "settings.directory.update", "Change the directory (LDAP) accounts come from", SIGN_IN),
    entry("POST", "/admin/directory/test", "settings.directory.test", "Try settings of the directory (LDAP)", "it carries a connection password"),
    entry("PUT", "/admin/monitoring", "settings.monitoring.update", "Change monitoring, and its token", SIGN_IN),
    entry("PUT", "/admin/sftp", "settings.sftp.update", "Change the SFTP service", SERVICE),
    entry("PUT", "/admin/s3", "settings.s3.update", "Change the S3 service", SERVICE),
    entry("PUT", "/admin/ftp", "settings.ftp.update", "Change the FTP service", SERVICE),
    entry("PUT", "/admin/logs", "logs.settings.update", "Change how long logs are kept", "it can shorten how long logs are kept"),
    entry("DELETE", "/admin/logs/archives/{id}", "logs.archive.delete", "Delete an archive of old log entries", "it deletes records"),
    entry("DELETE", "/admin/users/{id}/2fa", "users.two-factor.delete", "Turn off an account's two-factor sign-in", "it amounts to taking over an account"),
    entry("POST", "/admin/holds/{id}/release", "holds.release", "Release a legal hold", "it releases what a hold keeps"),
    entry("POST", "/admin/access-review/reviewed", "access-review.complete", "Record that access was reviewed", "a person attests it"),
    entry("PUT", "/admin/backups/database", "backups.database.update", "Change database backups", "it carries the encryption passphrase"),
    entry("POST", "/admin/storage", "storage.create", "Add a storage location", "it takes storage credentials"),
    entry("POST", "/admin/storage/test", "storage.test-new", "Try the settings of a new storage location", "it takes arbitrary connection settings"),
    entry(
        "GET",
        "/admin/storage/{id}/download",
        "storage.objects.download",
        "Download one stored object of a storage location as it is",
        "it reads a stored file as it is, outside the permissions of spaces",
    ),
];

/// The browser-only entry a request of this method to this route (below `/api`) is
pub fn find(method: &Method, path: &str) -> Option<&'static BrowserOnly> {
    BROWSER_ONLY.iter().find(|b| b.path == path && (b.method == method.as_str() || (method == Method::HEAD && b.method == "GET")))
}

/// The refusal of a token or an app password asking for one
pub fn refusal(entry: &BrowserOnly) -> crate::error::AppError {
    crate::error::AppError::forbidden(format!("Only a person can do this, in the web interface: {}", entry.reason)).with_code("browser_only")
}
