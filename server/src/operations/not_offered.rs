//! The routes that take no token: every route that isn't in the registry (list.rs) is listed here with why, or is one only
//! a person does in the browser (browser_only.rs), and a test fails for one that is in none of them.

/// The account itself and its sign-in methods: only in a browser
pub const ACCOUNT: &[&str] = &[
    "POST /auth/login",
    "GET /auth/options",
    "POST /auth/forgot",
    "POST /auth/reset",
    "POST /auth/login/2fa",
    "POST /auth/login/2fa/setup",
    "POST /auth/passkey/options",
    "POST /auth/passkey/login",
    "POST /auth/passkey/second/options",
    "POST /auth/passkey/second",
    "GET /auth/passkeys",
    "POST /auth/passkeys",
    "POST /auth/passkeys/options",
    "PATCH /auth/passkeys/{id}",
    "DELETE /auth/passkeys/{id}",
    "POST /auth/logout",
    "PUT /auth/password",
    "PUT /auth/language",
    "PUT /auth/style",
    "GET /auth/sessions",
    "POST /auth/sessions/others",
    "DELETE /auth/sessions/{id}",
    "GET /auth/app-passwords",
    "POST /auth/app-passwords",
    "DELETE /auth/app-passwords/{id}",
    "GET /auth/api-tokens",
    "POST /auth/api-tokens",
    "DELETE /auth/api-tokens/{id}",
    "POST /auth/device",
    "GET /oauth/authorize",
    "POST /oauth/authorize",
    "GET /approvals/{id}/details",
    "POST /approvals/{id}/approve",
    "POST /approvals/{id}/refuse",
    "POST /auth/device/token",
    "GET /auth/device/{code}",
    "POST /auth/device/{code}/approve",
    "POST /auth/device/{code}/deny",
    "GET /auth/sftp-keys",
    "POST /auth/sftp-keys",
    "DELETE /auth/sftp-keys/{id}",
    "GET /auth/2fa",
    "POST /auth/2fa/setup",
    "POST /auth/2fa/enable",
    "POST /auth/2fa/disable",
    "POST /auth/2fa/recovery-codes",
    "GET /auth/sso/providers",
    "GET /auth/sso/{provider}/start",
    "POST /auth/sso/{provider}/link",
    "GET /auth/sso/{provider}/callback",
    "GET /auth/identities",
    "DELETE /auth/identities/{provider}",
];

/// For the visitors of a share link
pub const VISITORS: &[&str] = &[
    "GET /public/shares/{token}/nodes/{id}/thumbnail",
    "POST /public/shares/{token}/uploads",
    "OPTIONS /public/shares/{token}/uploads",
    "HEAD /public/shares/{token}/uploads/{id}",
    "PATCH /public/shares/{token}/uploads/{id}",
    "DELETE /public/shares/{token}/uploads/{id}",
    "GET /public/shares/{token}",
    "POST /public/shares/{token}/unlock",
    "GET /public/shares/{token}/download",
    "POST /public/shares/{token}/download",
    "GET /public/shares/{token}/download/{link}",
    "GET /public/shares/{token}/nodes/{id}",
    "GET /public/shares/{token}/nodes/{id}/children",
    "GET /public/shares/{token}/nodes/{id}/content",
    "GET /public/shares/{token}/nodes/{id}/content/{name}",
];

/// For the web interface: its look, notifications and error reports
pub const WEB: &[&str] = &[
    "GET /notifications",
    "DELETE /notifications",
    "POST /notifications/read",
    "GET /notifications/settings",
    "PUT /notifications/settings",
    "DELETE /notifications/{id}",
    "GET /branding",
    "GET /branding.css",
    "GET /branding/logo",
    "GET /branding/background",
    "GET /branding/manifest.webmanifest",
    "POST /client-errors",
];

/// Needs no sign-in
pub const OPEN: &[&str] = &["GET /health"];

/// About files, but not offered to tokens yet
pub const LATER: &[&str] = &["GET /drives/{id}/analytics", "POST /drives/{id}/analytics", "GET /nodes/{id}/activity", "GET /nodes/{id}/retention"];

/// Sharing, access and published folders: not offered to tokens yet
pub const SHARING: &[&str] = &["POST /s3/buckets", "POST /s3/buckets/{id}/keys", "POST /ftp/folders", "POST /ftp/folders/{id}/password"];

/// All of them
pub fn all() -> impl Iterator<Item = &'static str> {
    [ACCOUNT, VISITORS, WEB, OPEN, LATER, SHARING].into_iter().flatten().copied()
}
