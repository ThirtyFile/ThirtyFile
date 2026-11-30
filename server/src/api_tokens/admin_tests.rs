//! #757: reading the Control panel with an API token (`admin.read`). Only an administrator makes such a token, for at
//! most 90 days, never limited to a folder; it stops when the account is no longer an administrator; app passwords never
//! reach these operations. And no answer of an `admin.read` operation holds a secret the Control panel keeps: every one
//! of them is called with every secret set, and an operation added without cases here fails the test.

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use tower::ServiceExt;

use super::*;
use crate::{
    app::routes::router,
    auth::Admin,
    operations::{Level, OPERATIONS},
    testutil::{self, TestEnv},
};

const VIEW: &[&str] = &["files.read", "admin.read"];
const ADMINISTER: &[&str] = &["files.read", "admin.read", "admin.users", "admin.spaces", "admin.storage", "admin.settings"];

fn addr() -> ConnectInfo<SocketAddr> {
    ConnectInfo("203.0.113.9:5000".parse().unwrap())
}

async fn make(env: &TestEnv, user: &User, body: Value) -> AppResult<Value> {
    let mut body = body;
    body["password"] = testutil::password().into();
    create(State(env.st.clone()), user.clone(), addr(), HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.map(|Json(v)| v)
}

async fn view_token(env: &TestEnv, user: &User) -> String {
    make(env, user, json!({ "name": "Admin agent", "permissions": VIEW })).await.unwrap()["token"].as_str().unwrap().to_string()
}

/// A request signed in with `authorization` (a header value) or a session cookie: (status, body as text)
async fn send(app: &Router, method: &str, uri: &str, auth: (header::HeaderName, &str), body: Option<&Value>) -> (StatusCode, String) {
    let req = Request::builder().method(Method::from_bytes(method.as_bytes()).unwrap()).uri(uri).header(auth.0, auth.1).extension(addr());
    let req = match body {
        Some(b) => req.header(header::CONTENT_TYPE, "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    };
    let res = app.clone().oneshot(req.unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn code(text: &str) -> String {
    serde_json::from_str::<Value>(text).ok().and_then(|v| v["code"].as_str().map(str::to_string)).unwrap_or_default()
}

#[tokio::test]
async fn only_administrators_make_a_token_for_administration_briefly_and_for_the_whole_server() {
    let env = testutil::env().await;
    let admin = env.admin().await;
    let amy = env.user("amy", true).await;

    let refused = make(&env, &amy, json!({ "name": "Agent", "permissions": VIEW })).await.unwrap_err();
    assert_eq!((refused.status, refused.code), (StatusCode::FORBIDDEN, Some("token_admin_only")));
    // It builds on reading files, as everything does
    assert!(make(&env, &admin, json!({ "name": "Agent", "permissions": ["admin.read"] })).await.is_err());
    // 30 days unless asked otherwise, at most 90
    let made = make(&env, &admin, json!({ "name": "Agent", "permissions": VIEW })).await.unwrap();
    assert_eq!(made["api_token"]["permissions"], json!(VIEW));
    assert!((made["api_token"]["expires_at"].as_i64().unwrap() - now() - 30 * 86400).abs() < 5);
    assert!(make(&env, &admin, json!({ "name": "Agent", "permissions": VIEW, "expires_days": 90 })).await.is_ok());
    let long = make(&env, &admin, json!({ "name": "Agent", "permissions": VIEW, "expires_days": 91 })).await.unwrap_err();
    assert_eq!(long.status, StatusCode::BAD_REQUEST);
    // (other tokens still last up to a year)
    assert!(make(&env, &admin, json!({ "name": "Agent", "permissions": ["files.read"], "expires_days": 365 })).await.is_ok());
    // Never limited to a folder
    let folder = env.folder(&admin, admin.root(), "Work").await;
    let limited = make(&env, &admin, json!({ "name": "Agent", "permissions": VIEW, "folder_id": folder })).await.unwrap_err();
    assert_eq!(limited.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_token_for_administration_stops_when_the_account_is_no_longer_an_administrator() {
    let env = testutil::env().await;
    let app = router(env.st.clone());
    let admin = env.admin().await;
    let token = view_token(&env, &admin).await;
    let bearer = format!("Bearer {token}");
    let (status, text) = send(&app, "GET", "/api/admin/users", (header::AUTHORIZATION, &bearer), None).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains(&admin.username));
    let (status, _) = send(&app, "GET", "/api/drives", (header::AUTHORIZATION, &bearer), None).await;
    assert_eq!(status, StatusCode::OK);

    sqlx::query("UPDATE users SET role = 'user' WHERE id = ?").bind(admin.id).execute(&env.st.db).await.unwrap();
    for uri in ["/api/admin/users", "/api/drives", "/api/auth/me"] {
        let (status, text) = send(&app, "GET", uri, (header::AUTHORIZATION, &bearer), None).await;
        assert_eq!((status, code(&text).as_str()), (StatusCode::UNAUTHORIZED, "token_not_admin"), "{uri}: {text}");
    }
    // An administrator again: it works again (until it expires)
    sqlx::query("UPDATE users SET role = 'admin' WHERE id = ?").bind(admin.id).execute(&env.st.db).await.unwrap();
    assert_eq!(send(&app, "GET", "/api/admin/users", (header::AUTHORIZATION, &bearer), None).await.0, StatusCode::OK);
}

#[tokio::test]
async fn reading_the_control_panel_needs_its_permission_and_an_api_token() {
    let env = testutil::env().await;
    let app = router(env.st.clone());
    let admin = env.admin().await;
    // A token of an administrator without the permission
    let files = make(&env, &admin, json!({ "name": "Files", "permissions": ["files.read", "files.write"] })).await.unwrap()["token"].as_str().unwrap().to_string();
    let (status, text) = send(&app, "GET", "/api/admin/users", (header::AUTHORIZATION, &format!("Bearer {files}")), None).await;
    assert_eq!((status, code(&text).as_str()), (StatusCode::FORBIDDEN, "token_permission"), "{text}");
    // An app password of an administrator, even one that writes
    let body = json!({ "name": "NAS", "scope": "write", "password": testutil::password() });
    let Json(made) =
        crate::tokens::create(State(env.st.clone()), admin.clone(), addr(), HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.unwrap();
    let basic = format!("Basic {}", STANDARD.encode(format!("{}:{}", admin.username, made["token"].as_str().unwrap())));
    let (status, text) = send(&app, "GET", "/api/admin/users", (header::AUTHORIZATION, &basic), None).await;
    assert_eq!((status, code(&text).as_str()), (StatusCode::FORBIDDEN, "token_permission"), "{text}");
    assert_eq!(send(&app, "GET", "/api/drives", (header::AUTHORIZATION, &basic), None).await.0, StatusCode::OK);
    // Changing the Control panel needs a permission of its own (#758)
    let bearer = format!("Bearer {}", view_token(&env, &admin).await);
    let (status, text) = send(&app, "PATCH", "/api/admin/settings", (header::AUTHORIZATION, &bearer), Some(&json!({ "allow_user_drives": true }))).await;
    assert_eq!((status, code(&text).as_str()), (StatusCode::FORBIDDEN, "token_permission"), "{text}");
}

/// Everything the Control panel keeps that must never be answered, as set up by `secrets`
struct World {
    app: Router,
    token: String,
    /// A token that changes the Control panel (#758)
    administer: String,
    cookie: String,
    secrets: Vec<String>,
    amy: i64,
    hold: String,
    s3: String,
    sftp: String,
}

/// Stores every secret the Control panel keeps, as its pages would: sealed where they seal them
async fn secrets(env: &TestEnv) -> World {
    let app = router(env.st.clone());
    let admin = env.admin().await;
    let amy = env.user("amy", true).await;
    let mut secrets: Vec<String> = Vec::new();
    let mut keep = |plain: &str, sealed: Option<String>| {
        secrets.push(plain.to_string());
        secrets.extend(sealed);
    };
    let mut conn = env.st.db.acquire().await.unwrap();

    // Email (SMTP)
    let smtp = "smtp-pass-0f3c9a71";
    let settings = serde_json::from_value(
        json!({ "enabled": true, "host": "smtp.example.com", "port": 587, "username": "mailer", "password": smtp, "from": "files@example.com" }),
    )
    .unwrap();
    crate::mail::store(&mut conn, &settings).await.unwrap();
    keep(smtp, crate::db::get_setting(&env.st.db, "smtp").await.unwrap());
    // Single sign-on: each provider's client secret
    {
        let mut sso = crate::sso::SsoSettings::default();
        for (p, c) in [("microsoft", &mut sso.microsoft), ("google", &mut sso.google), ("github", &mut sso.github), ("oidc", &mut sso.oidc)] {
            c.enabled = true;
            c.client_id = format!("{p}-client");
            c.client_secret = format!("sso-secret-{p}-5b2e91");
        }
        *env.st.part::<crate::sso::Memory>().settings.write() = sso;
    }
    for p in crate::sso::PROVIDERS {
        let secret = format!("sso-secret-{p}-5b2e91");
        keep(&secret, Some(crate::secrets::seal(&format!("sso:{p}"), &secret)));
    }
    // The directory's service account
    let bind = "ldap-bind-77d1e0c4";
    let sealed = crate::secrets::seal(crate::directory::SEAL, bind);
    let directory = json!({ "enabled": true, "url": "ldaps://ldap.example.com", "bind_dn": "cn=reader,dc=example,dc=com", "bind_password": sealed });
    crate::db::set_setting(&mut conn, "directory", &directory.to_string()).await.unwrap();
    keep(bind, Some(sealed));
    // Monitoring: the token is shown once; its hash is kept
    let monitoring = "tfm_monitoring-token-9a8b7c6d";
    env.st.part::<crate::metrics::Memory>().settings.write().token_hash = sha256_hex(monitoring.as_bytes());
    env.st.part::<crate::metrics::Memory>().settings.write().enabled = true;
    keep(monitoring, Some(sha256_hex(monitoring.as_bytes())));
    // Storage locations: an S3 secret key, an SFTP password, private key and its passphrase
    let location = |id: &str, kind: &str, config: Value| {
        let (id, kind) = (id.to_string(), kind.to_string());
        let db = env.st.db.clone();
        async move {
            let mut config = config;
            let mut sealed = Vec::new();
            for field in crate::locations::SECRET_FIELDS {
                if let Some(Value::String(v)) = config.get_mut(field) {
                    *v = crate::secrets::seal(&format!("location:{id}:{field}"), v);
                    sealed.push(v.clone());
                }
            }
            sqlx::query("INSERT INTO storage_locations (id, name, kind, config, is_default, created_at) VALUES (?, ?, ?, ?, 0, 0)")
                .bind(&id)
                .bind(format!("Offsite {kind}"))
                .bind(&kind)
                .bind(config.to_string())
                .execute(&db)
                .await
                .unwrap();
            sealed
        }
    };
    let s3_key = "s3-location-secret-4c1d8e2f";
    let sealed = location(
        "offsite-s3",
        "s3",
        json!({ "endpoint": "https://s3.example.com", "bucket": "files", "region": "us-east-1", "access_key_id": "AKIAEXAMPLE", "secret_access_key": s3_key }),
    )
    .await;
    keep(s3_key, None);
    secrets.extend(sealed);
    let (sftp_password, sftp_key, sftp_phrase) = ("sftp-location-pass-2e6f", "sftp-private-key-8a9b0c1d", "sftp-key-phrase-3c4d5e");
    let sealed = location(
        "offsite-sftp",
        "sftp",
        json!({ "host": "sftp.example.com", "port": 22, "username": "backup", "password": sftp_password, "private_key": sftp_key, "key_passphrase": sftp_phrase }),
    )
    .await;
    secrets.extend([sftp_password, sftp_key, sftp_phrase].map(str::to_string));
    secrets.extend(sealed);
    let ftp_password = "ftp-location-pass-1a2b3c";
    let sealed = location("offsite-ftp", "ftp", json!({ "host": "ftp.example.com", "port": 21, "username": "backup", "password": ftp_password })).await;
    secrets.push(ftp_password.into());
    secrets.extend(sealed);
    // The passphrase database backups are encrypted with
    let phrase = "db-backup-phrase-6e7f8a9b";
    let sealed = crate::secrets::seal("settings:database_backup", phrase);
    crate::db::set_setting(&mut conn, "database_backup_key", &sealed).await.unwrap();
    crate::db::set_setting(&mut conn, "database_backup", &json!({ "enabled": true, "location": "offsite-s3" }).to_string()).await.unwrap();
    secrets.extend([phrase.to_string(), sealed]);
    // Administrator alerts' webhook, and its shared secret
    let alert = "alert-hook-secret-0123456789";
    let sealed = crate::secrets::seal("settings:admin_alerts", alert);
    crate::db::set_setting(&mut conn, "admin_alerts_secret", &sealed).await.unwrap();
    crate::db::set_setting(&mut conn, "admin_alerts", &json!({ "webhook_url": "https://hooks.example.com/alerts" }).to_string()).await.unwrap();
    secrets.extend([alert.to_string(), sealed]);
    drop(conn);
    // A file webhook's shared secret
    let hook = "file-hook-secret-abcdef012345";
    let change = serde_json::from_value(json!({ "url": "https://hooks.example.com/files", "secret": hook, "events": ["upload"], "enabled": true })).unwrap();
    let _ = crate::file_hooks::create(State(env.st.clone()), Admin(admin.clone()), Json(change)).await.unwrap();
    secrets.push(hook.into());
    let (stored,): (String,) = sqlx::query_as("SELECT secret FROM file_webhooks").fetch_one(&env.st.db).await.unwrap();
    secrets.push(stored);
    // A published S3 bucket's key and an FTP receive folder's password (the access review lists them)
    let folder = env.folder(&amy, amy.root(), "Published").await;
    let bucket_key = "bucket-key-secret-55667788";
    let sealed = crate::secrets::seal("s3-key:k1", bucket_key);
    sqlx::query("INSERT INTO s3_buckets (id, name, node_id, creator_id, created_at) VALUES ('b1', 'client-files', ?, ?, ?)")
        .bind(&folder)
        .bind(amy.id)
        .bind(now())
        .execute(&env.st.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO s3_keys (id, bucket_id, access_key, secret, description, writable, created_at) VALUES ('k1', 'b1', 'AK1', ?, 'Reader', 0, ?)")
        .bind(&sealed)
        .bind(now())
        .execute(&env.st.db)
        .await
        .unwrap();
    secrets.extend([bucket_key.to_string(), sealed]);
    let receive = "ftp-folder-hash-77889900";
    sqlx::query(
        "INSERT INTO ftp_receive_folders (id, node_id, creator_id, name, username, password_hash, enabled, allow_list, allow_read, replace_existing, created_at)
         VALUES ('f1', ?, ?, 'Scanner', 'ftp-scan', ?, 1, 0, 0, 1, ?)",
    )
    .bind(&folder)
    .bind(amy.id)
    .bind(receive)
    .bind(now())
    .execute(&env.st.db)
    .await
    .unwrap();
    secrets.push(receive.into());
    // Everyone's password hash
    let hashes: Vec<(String,)> = sqlx::query_as("SELECT password_hash FROM users").fetch_all(&env.st.db).await.unwrap();
    secrets.extend(hashes.into_iter().map(|(h,)| h).filter(|h| h.len() > 8));
    // The server's signing secret
    let signing = crate::settings::load_secret(&env.st.db).await.unwrap();
    secrets.push(String::from_utf8(signing).unwrap());
    let (stored,): (String,) = sqlx::query_as("SELECT value FROM settings WHERE key = 'secret'").fetch_one(&env.st.db).await.unwrap();
    secrets.push(stored);
    // The credentials of the people: an app password, another API token, a browser session
    let body = json!({ "name": "NAS", "scope": "write", "password": testutil::password() });
    let Json(made) = crate::tokens::create(State(env.st.clone()), amy.clone(), addr(), HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.unwrap();
    secrets.push(made["token"].as_str().unwrap().into());
    let other = make(env, &amy, json!({ "name": "Other", "permissions": ["files.read"] })).await.unwrap();
    secrets.push(other["token"].as_str().unwrap().into());
    let (_, cookie) = env.sign_in(&admin, "Browser").await;
    secrets.push(cookie.split_once('=').unwrap().1.to_string());
    let hashes: Vec<(String,)> =
        sqlx::query_as("SELECT token_hash FROM app_passwords UNION ALL SELECT token_hash FROM api_tokens UNION ALL SELECT token_hash FROM sessions")
            .fetch_all(&env.st.db)
            .await
            .unwrap();
    secrets.extend(hashes.into_iter().map(|(h,)| h));

    // Things to read: a hold, a sign-in in the log
    let place = serde_json::from_value(json!({ "scope": "user", "user_id": amy.id, "reason": "Audit" })).unwrap();
    let Json(hold) = crate::holds::place(State(env.st.clone()), Admin(admin.clone()), Json(place)).await.unwrap();
    let hold = serde_json::to_value(&hold).unwrap()["id"].as_str().unwrap().to_string();
    let token = view_token(env, &admin).await;
    secrets.extend([sha256_hex(token.as_bytes()), token.clone()]);
    let administer = make(env, &admin, json!({ "name": "Admin agent", "permissions": ADMINISTER })).await.unwrap()["token"].as_str().unwrap().to_string();
    secrets.extend([sha256_hex(administer.as_bytes()), administer.clone()]);
    // A person's two-factor secret (last: it asks a code of whatever amy does after)
    let totp = "JBSWY3DPEHPK3PXPTOTPSECRET";
    let sealed = crate::secrets::seal(&format!("user:{}:totp", amy.id), totp);
    sqlx::query("UPDATE users SET totp_secret = ? WHERE id = ?").bind(&sealed).bind(amy.id).execute(&env.st.db).await.unwrap();
    secrets.extend([totp.to_string(), sealed]);
    World { app, token, administer, cookie, secrets, amy: amy.id, hold, s3: "offsite-s3".into(), sftp: "offsite-sftp".into() }
}

/// The requests to make of an operation: (method, uri, JSON body); None for an operation nobody wrote cases for
fn cases(w: &World, id: &str) -> Option<Vec<(&'static str, String, Option<Value>)>> {
    let get = |uri: String| ("GET", uri, None);
    let post = |uri: String, body: Value| ("POST", uri, Some(body));
    let (amy, s3, sftp) = (w.amy, &w.s3, &w.sftp);
    Some(match id {
        "settings.get" => vec![get("/api/admin/settings".into())],
        "settings.email.get" => vec![get("/api/admin/email".into())],
        "settings.sso.get" => vec![get("/api/admin/sso".into())],
        "settings.directory.get" => vec![get("/api/admin/directory".into())],
        "settings.monitoring.get" => vec![get("/api/admin/monitoring".into())],
        "settings.sftp.get" => vec![get("/api/admin/sftp".into())],
        "settings.s3.get" => vec![get("/api/admin/s3".into())],
        "settings.ftp.get" => vec![get("/api/admin/ftp".into())],
        "dashboard.get" => vec![get("/api/admin/dashboard".into()), get("/api/admin/dashboard?span=604800".into())],
        "usage.get" => vec![get("/api/admin/usage".into())],
        "usage.history.list" => vec![get("/api/admin/usage/history".into())],
        "users.list" => vec![get("/api/admin/users".into()), get("/api/admin/users?q=amy".into())],
        "users.update-preview" => vec![get(format!("/api/admin/users/{amy}/guest-conversion"))],
        "users.sessions.list" => vec![get("/api/admin/users/1/sessions".into()), get(format!("/api/admin/users/{amy}/sessions"))],
        "groups.list" => vec![get("/api/admin/groups".into())],
        "spaces.all.list" => vec![get("/api/admin/drives".into())],
        "access-review.get" => vec![get("/api/admin/access-review".into())],
        "holds.list" => vec![get("/api/admin/holds".into()), get("/api/admin/holds?state=all".into())],
        "holds.items.list" => vec![get(format!("/api/admin/holds/{}/items", w.hold))],
        "content-search.get" => vec![get("/api/admin/content-search".into())],
        "alerts.get" => vec![get("/api/admin/alerts".into())],
        "webhooks.list" => vec![get("/api/admin/file-webhooks".into())],
        "logs.sign-ins.list" => vec![get("/api/login-log".into())],
        "logs.sign-ins.export" => vec![get("/api/login-log/export".into())],
        "logs.errors.list" => vec![get("/api/admin/errors".into())],
        "logs.errors.export" => vec![get("/api/admin/errors/export".into())],
        "logs.settings.get" => vec![get("/api/admin/logs".into())],
        "logs.archive.download" => vec![get("/api/admin/logs/archives/1".into())],
        "storage.list" => vec![get("/api/admin/storage".into())],
        "storage.spaces.list" => vec![get("/api/admin/storage/local/spaces".into()), get(format!("/api/admin/storage/{s3}/spaces"))],
        "storage.objects.list" => vec![get("/api/admin/storage/local/browse".into()), get(format!("/api/admin/storage/{sftp}/browse"))],
        "storage.unused.get" => vec![get(format!("/api/admin/storage/{s3}/unused"))],
        "moves.list" => vec![get("/api/admin/moves".into())],
        "backups.list" => vec![get("/api/admin/backups".into())],
        "backups.copies.create-preview" => vec![post("/api/admin/backups/copies/preview".into(), json!({ "source": "local", "dest": s3 }))],
        "backups.policies.next-runs" => {
            vec![post("/api/admin/backups/policies/next-runs".into(), json!({ "schedule": { "daily": "02:30" }, "tz": "UTC" }))]
        }
        "backups.snapshots.browse" => vec![get("/api/admin/backups/snapshots/x/browse?space=y".into())],
        "backups.snapshots.restore-preview" => vec![post("/api/admin/backups/snapshots/x/restore/preview".into(), json!({}))],
        "backups.database.get" => vec![get("/api/admin/backups/database".into())],
        "backups.database.list" => vec![get("/api/admin/backups/database/copies".into())],
        "replicas.list" => vec![get("/api/admin/replicas".into())],
        "replicas.promote-preview" => vec![get("/api/admin/replicas/x/promote?target=y".into())],
        "holds.export" => vec![get(format!("/api/admin/holds/{}/export", w.hold))],
        "spaces.update-preview" => vec![get("/api/drives/x/links-stopping".into())],
        // Changes that run at once (#758), with the token for them: what they answer holds no secret either
        "spaces.create" => vec![post("/api/drives".into(), json!({ "name": "Agent space" }))],
        "spaces.scan" => vec![post("/api/admin/drives/x/scan".into(), json!({}))],
        "branding.update" => vec![(
            "PUT",
            "/api/admin/branding".into(),
            Some(json!({
                "site_name": "Files", "show_name": true, "light_brand": "#2563eb", "dark_brand": "#60a5fa", "default_mode": "system",
                "allow_toggle": true, "login_title": "", "login_subtitle": "", "login_footer": ""
            })),
        )],
        "branding.logo.update" => vec![("PUT", "/api/admin/branding/logo/light".into(), Some(json!({})))],
        "branding.logo.delete" => vec![("DELETE", "/api/admin/branding/logo/light".into(), None)],
        "branding.background.update" => vec![("PUT", "/api/admin/branding/background".into(), Some(json!({})))],
        "branding.background.delete" => vec![("DELETE", "/api/admin/branding/background".into(), None)],
        "usage.thresholds.update" => vec![("PUT", "/api/admin/usage/thresholds".into(), Some(json!({ "disk_percent": 90.0, "error_percent": 5.0 })))],
        "access-review.reminder.update" => vec![("PUT", "/api/admin/access-review/reminder".into(), Some(json!({ "every_days": 90 })))],
        "content-search.update" => vec![("PUT", "/api/admin/content-search".into(), Some(json!({ "enabled": true })))],
        "content-search.rebuild" => vec![post("/api/admin/content-search/rebuild".into(), json!({}))],
        "storage.test" => vec![post("/api/admin/storage/local/test".into(), json!({}))],
        "storage.test-steps" => vec![post("/api/admin/storage/local/test-steps".into(), json!({}))],
        "storage.unused.find" => vec![post("/api/admin/storage/local/unused".into(), json!({}))],
        "moves.settings.update" => vec![("PUT", "/api/admin/moves/settings".into(), Some(json!({ "concurrency": 2 })))],
        "moves.pause" => vec![post("/api/admin/moves/x/pause".into(), json!({}))],
        "moves.resume" => vec![post("/api/admin/moves/x/resume".into(), json!({}))],
        "backups.policies.run" => vec![post("/api/admin/backups/policies/x/run".into(), json!({}))],
        "backups.jobs.pause" => vec![post("/api/admin/backups/jobs/x/pause".into(), json!({}))],
        "backups.jobs.resume" => vec![post("/api/admin/backups/jobs/x/resume".into(), json!({}))],
        "backups.sets.verify" => vec![post("/api/admin/backups/sets/x/verify".into(), json!({}))],
        // (not run: it would copy the database to the location set up with secrets, over the network)
        "backups.database.run" => vec![],
        "replicas.sync" => vec![post("/api/admin/replicas/x/sync".into(), json!({}))],
        "replicas.verify" => vec![post("/api/admin/replicas/x/verify".into(), json!({}))],
        "replicas.jobs.pause" => vec![post("/api/admin/replicas/jobs/x/pause".into(), json!({}))],
        "replicas.jobs.resume" => vec![post("/api/admin/replicas/jobs/x/resume".into(), json!({}))],
        _ => return None,
    })
}

#[tokio::test]
async fn no_answer_of_the_control_panel_holds_a_secret() {
    let env = testutil::env().await;
    let w = secrets(&env).await;
    let view = format!("Bearer {}", w.token);
    let administer = format!("Bearer {}", w.administer);
    let mut problems = Vec::new();
    let mut tried = 0;
    let mut answers = std::collections::HashMap::new();
    // Reading, and the changes that run at once (what waits for an approval answers what its reading counterpart does)
    for op in OPERATIONS.iter().filter(|o| o.permission == Permission::AdminRead || (o.permission.admin() && o.level == Level::Direct)) {
        let bearer = if op.permission == Permission::AdminRead { &view } else { &administer };
        let Some(cases) = cases(&w, op.id) else {
            problems.push(format!("{}: no cases (add them in api_tokens/admin_tests.rs)", op.id));
            continue;
        };
        for (method, uri, body) in cases {
            let line = format!("{} {method} {uri}", op.id);
            // Through the token: it signs in (what waits for an approval is kept, 202), and through the browser, which
            // gets the same answers (and those of what waits for an approval)
            let (status, text) = send(&w.app, method, &uri, (header::AUTHORIZATION, &bearer), body.as_ref()).await;
            if status == StatusCode::UNAUTHORIZED || (status == StatusCode::FORBIDDEN && code(&text).starts_with("token_")) {
                problems.push(format!("{line}: the token is refused: {status} {text}"));
            }
            if op.level == Level::Approval && status != StatusCode::ACCEPTED {
                problems.push(format!("{line}: expected to wait for an approval, got {status} {text}"));
            }
            let (_, browser) = send(&w.app, method, &uri, (header::COOKIE, &w.cookie), body.as_ref()).await;
            answers.entry(op.id).or_insert_with(|| browser.clone());
            for answer in [&text, &browser] {
                for secret in &w.secrets {
                    if answer.contains(secret.as_str()) {
                        problems.push(format!("{line}: answers the secret {secret}: {}", answer.chars().take(300).collect::<String>()));
                    }
                }
            }
            tried += 1;
        }
    }
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    assert!(tried >= 42, "{tried}");
    // What was set up is what was read: the settings are there, without their secrets
    for (id, shown) in [
        ("settings.email.get", "smtp.example.com"),
        ("settings.sso.get", "oidc-client"),
        ("settings.directory.get", "cn=reader"),
        ("settings.monitoring.get", "\"has_token\":true"),
        ("storage.list", "AKIAEXAMPLE"),
        ("backups.database.get", "\"has_passphrase\":true"),
        ("alerts.get", "\"has_secret\":true"),
        ("webhooks.list", "hooks.example.com/files"),
        ("access-review.get", "ftp-scan"),
        ("users.list", "amy"),
    ] {
        assert!(answers[id].contains(shown), "{id}: {}", answers[id]);
    }
}
