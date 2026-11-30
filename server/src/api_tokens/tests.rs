use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use tower::ServiceExt;

use super::*;
use crate::{
    app::routes::router,
    auth::{self, api_tokens::ApiToken},
    operations::{Level, OPERATIONS},
    testutil::{self, TestEnv},
};

const READ: &[&str] = &["files.read"];
const WRITE: &[&str] = &["files.read", "files.write"];
const TRASH: &[&str] = &["files.read", "files.write", "files.trash"];
const PURGE: &[&str] = &["files.read", "files.write", "files.trash", "files.purge"];
const SHARE: &[&str] = &["files.read", "files.write", "files.trash", "shares.read", "shares.manage", "access.manage"];
const VIEW_ADMIN: &[&str] = &["files.read", "admin.read"];
const ADMINISTER: &[&str] = &["files.read", "admin.read", "admin.users", "admin.spaces", "admin.storage", "admin.settings"];

fn addr() -> ConnectInfo<SocketAddr> {
    ConnectInfo("203.0.113.9:5000".parse().unwrap())
}

fn request(body: Value) -> Json<CreateReq> {
    Json(serde_json::from_value(body).unwrap())
}

/// A new token of `user` with these permissions: (token, id)
async fn token(env: &TestEnv, user: &User, permissions: &[&str]) -> (String, String) {
    let body = json!({ "name": "Agent", "permissions": permissions, "password": testutil::password() });
    let Json(v) = create(State(env.st.clone()), user.clone(), addr(), HeaderMap::new(), request(body)).await.unwrap();
    (v["token"].as_str().unwrap().to_string(), v["api_token"]["id"].as_str().unwrap().to_string())
}

async fn send(app: &Router, method: &str, uri: &str, authorization: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(Method::from_bytes(method.as_bytes()).unwrap()).uri(uri).header(header::AUTHORIZATION, authorization).extension(addr());
    let req = match body {
        Some(b) => req.header(header::CONTENT_TYPE, "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    };
    let res: Response = app.clone().oneshot(req.unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// A path with something that names nothing in place of each parameter
fn sample(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').map(|p| if p.starts_with('{') { "1" } else { p }).collect();
    format!("/api{}", parts.join("/"))
}

#[tokio::test]
async fn making_a_token_asks_who_it_is_and_keeps_only_its_hash() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let (session, _) = env.sign_in(&amy, "Browser").await;
    let make = |body: Value| create(State(env.st.clone()), session.clone(), addr(), HeaderMap::new(), request(body));
    let with = |name: &str, permissions: &[&str], days: Option<i64>| json!({ "name": name, "permissions": permissions, "expires_days": days, "password": testutil::password() });

    assert!(make(json!({ "name": "Agent", "permissions": READ })).await.is_err(), "a session alone isn't enough");
    assert!(make(json!({ "name": "Agent", "permissions": READ, "password": testutil::wrong_password() })).await.is_err());
    assert!(make(with(" ", READ, None)).await.is_err());
    assert!(make(with(&"x".repeat(61), READ, None)).await.is_err());
    assert!(make(with("ok", READ, Some(0))).await.is_err());
    assert!(make(with("ok", READ, Some(366))).await.is_err());
    // Each permission builds on the one before it; nothing else can be asked for
    for refused in [&[][..], &["files.write"], &["files.read", "files.trash"], &["files.read", "files.purge"], &["files.read", "admin.read"], &["any"]] {
        assert!(make(with("ok", refused, None)).await.is_err(), "{refused:?}");
    }

    // Thirty days unless asked otherwise, and never without an end
    let Json(v) = make(with("Agent", &["files.write", "files.read", "files.read"], None)).await.unwrap();
    let info = &v["api_token"];
    assert_eq!(info["permissions"], json!(WRITE));
    assert!((info["expires_at"].as_i64().unwrap() - now() - 30 * 86400).abs() < 5);
    let Json(v2) = make(with("Long", TRASH, Some(365))).await.unwrap();
    assert!((v2["api_token"]["expires_at"].as_i64().unwrap() - now() - 365 * 86400).abs() < 5);

    let token = v["token"].as_str().unwrap();
    assert!(token.starts_with("tft_") && token.len() > 50);
    let (hash,): (String,) = sqlx::query_as("SELECT token_hash FROM api_tokens WHERE name = 'Agent'").fetch_one(&env.st.db).await.unwrap();
    assert_eq!(hash, sha256_hex(token.as_bytes()));
    let Json(listed) = list(State(env.st.clone()), amy.clone()).await.unwrap();
    let shown = serde_json::to_string(&listed).unwrap();
    assert!(!shown.contains(token) && !shown.contains(&hash) && listed.len() == 2);
    // The owner is told, in the app
    let (kind, data): (String, String) =
        sqlx::query_as("SELECT kind, data FROM notifications WHERE user_id = ? LIMIT 1").bind(amy.id).fetch_one(&env.st.db).await.unwrap();
    assert_eq!(kind, "app_password");
    assert!(data.contains("\"api_token\":true"), "{data}");

    for _ in listed.len() as i64..MAX_PER_USER {
        let _ = make(with("More", READ, None)).await.unwrap();
    }
    assert!(make(with("One too many", READ, None)).await.is_err());
}

/// Every operation of the registry, with a token of each kind: it runs the ones its permissions cover, and no other
#[tokio::test]
async fn each_permission_opens_its_operations_and_no_others() {
    let env = testutil::env().await;
    let admin = env.admin().await;
    let app = router(env.st.clone());
    let mut refusals = 0;
    for granted in [READ, WRITE, TRASH, PURGE, SHARE, VIEW_ADMIN, ADMINISTER] {
        let (token, _) = token(&env, &admin, granted).await;
        for o in OPERATIONS {
            // (answered without signing in at all; and the token stopping itself comes last)
            if o.id == "files.uploads.options" || o.id == "auth.token.revoke" {
                continue;
            }
            let (status, body) = send(&app, o.method, &sample(o.path), &bearer(&token), None).await;
            let name = format!("{} with {granted:?}", o.id);
            let covered = o.permission == Permission::Any || granted.contains(&o.permission.name());
            if o.level == Level::Approval && covered {
                // Kept for the owner to approve (approvals.rs), or turned away after five wait
                if status == StatusCode::TOO_MANY_REQUESTS {
                    assert_eq!(body["code"], "too_many_approvals", "{name}: {body}");
                } else {
                    assert_eq!(status, StatusCode::ACCEPTED, "{name}: {body}");
                    assert_eq!(body["approval"]["stage"], "waiting", "{name}: {body}");
                }
            } else if covered {
                assert_ne!(status, StatusCode::UNAUTHORIZED, "{name}");
                assert!(!["token_permission", "approval_required"].contains(&body["code"].as_str().unwrap_or_default()), "{name}: {body}");
            } else {
                assert_eq!(status, StatusCode::FORBIDDEN, "{name}");
                // (an answer to HEAD has no body)
                if o.method != "HEAD" {
                    assert_eq!(body["code"], "token_permission", "{name}: {body}");
                }
                refusals += 1;
            }
        }
        // Any token can stop itself, and then nothing works with it
        assert_eq!(send(&app, "DELETE", "/api/auth/token", &bearer(&token), None).await.0, StatusCode::OK);
        assert_eq!(send(&app, "GET", "/api/auth/me", &bearer(&token), None).await.0, StatusCode::UNAUTHORIZED);
    }
    assert!(refusals > 20, "the refusals were really tried: {refusals}");
}

#[tokio::test]
async fn a_token_signs_in_nothing_but_the_api_operations() {
    let env = testutil::env().await;
    let admin = env.admin().await;
    let app = router(env.st.clone());
    let (token, _) = token(&env, &admin, TRASH).await;
    let basic = format!("Basic {}", STANDARD.encode(format!("{}:{token}", admin.username)));

    assert_eq!(send(&app, "GET", "/api/auth/me", &bearer(&token), None).await.0, StatusCode::OK);
    // Not as a password: neither on the API nor on WebDAV
    assert_eq!(send(&app, "GET", "/api/auth/me", &basic, None).await.0, StatusCode::UNAUTHORIZED);
    for authorization in [&basic, &bearer(&token)] {
        assert_eq!(send(&app, "PROPFIND", "/dav/", authorization, None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&app, "GET", "/dav/My%20files/", authorization, None).await.0, StatusCode::UNAUTHORIZED);
    }
    // The account and tokens themselves stay for a browser; changing the Control panel needs a permission for it, and
    // some of it is the browser's only (#758)
    let (status, body) = send(&app, "PATCH", "/api/admin/users/1", &bearer(&token), Some(json!({ "display_name": "X" }))).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("token_permission")));
    let (status, body) = send(&app, "PUT", "/api/admin/email", &bearer(&token), None).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("browser_only")));
    for (method, uri) in [("GET", "/api/auth/api-tokens"), ("POST", "/api/auth/api-tokens"), ("POST", "/api/auth/app-passwords"), ("GET", "/api/auth/sessions")] {
        assert_eq!(send(&app, method, uri, &bearer(&token), None).await.0, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }
}

#[tokio::test]
async fn wrong_expired_removed_and_disabled_tokens_are_refused() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let bob = env.user("bob", true).await;
    let app = router(env.st.clone());
    let me = |token: String| {
        let app = app.clone();
        async move { send(&app, "GET", "/api/auth/me", &bearer(&token), None).await.0 }
    };
    let (token_, id) = token(&env, &amy, READ).await;
    assert_eq!(me(token_.clone()).await, StatusCode::OK);
    let last = if token_.ends_with('x') { 'y' } else { 'x' };
    assert_eq!(me(format!("{}{last}", &token_[..token_.len() - 1])).await, StatusCode::UNAUTHORIZED);

    // Only its owner removes it, and then it stops working
    let removed = delete(State(env.st.clone()), bob, Path(id.clone()), addr(), HeaderMap::new()).await;
    assert_eq!(removed.unwrap_err().status, StatusCode::NOT_FOUND);
    let _ = delete(State(env.st.clone()), amy.clone(), Path(id), addr(), HeaderMap::new()).await.unwrap();
    assert_eq!(me(token_).await, StatusCode::UNAUTHORIZED);

    let (expired, id) = token(&env, &amy, READ).await;
    sqlx::query("UPDATE api_tokens SET expires_at = ? WHERE id = ?").bind(now() - 1).bind(id).execute(&env.st.db).await.unwrap();
    assert_eq!(me(expired).await, StatusCode::UNAUTHORIZED);

    let (disabled, _) = token(&env, &amy, READ).await;
    sqlx::query("UPDATE users SET disabled = 1 WHERE id = ?").bind(amy.id).execute(&env.st.db).await.unwrap();
    assert_eq!(me(disabled).await, StatusCode::UNAUTHORIZED);

    // A password change or reset removes them, as it does app passwords
    sqlx::query("UPDATE users SET disabled = 0 WHERE id = ?").bind(amy.id).execute(&env.st.db).await.unwrap();
    let (before, _) = token(&env, &amy, READ).await;
    auth::sign_out_everywhere(&mut env.st.db.acquire().await.unwrap(), amy.id, None).await.unwrap();
    assert_eq!(me(before).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn guessing_api_tokens_is_limited() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let app = router(env.st.clone());
    let (right, _) = token(&env, &amy, READ).await;
    for i in 0..auth::IP_FAIL_LIMIT {
        let guess = bearer(&format!("tft_{}_{i}", random_token(ID_LEN)));
        assert_eq!(send(&app, "GET", "/api/auth/me", &guess, None).await.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(send(&app, "GET", "/api/auth/me", &bearer(&right), None).await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_token_does_no_more_than_its_account_may_do_now() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let app = router(env.st.clone());
    let (token, _) = token(&env, &amy, TRASH).await;
    let folder = |name: &str| json!({ "parent_id": amy.root(), "name": name });
    assert_eq!(send(&app, "POST", "/api/folders", &bearer(&token), Some(folder("Before"))).await.0, StatusCode::OK);
    sqlx::query("UPDATE users SET can_write = 0 WHERE id = ?").bind(amy.id).execute(&env.st.db).await.unwrap();
    assert_eq!(send(&app, "POST", "/api/folders", &bearer(&token), Some(folder("After"))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(send(&app, "GET", &format!("/api/nodes/{}/children", amy.root()), &bearer(&token), None).await.0, StatusCode::OK);
}

/// Replacing an item moves it to the trash, and so does moving one to another space: both need that permission even
/// though the operation itself only changes files
#[tokio::test]
async fn changing_files_without_the_trash_permission_trashes_nothing() {
    let env = testutil::env().await;
    let admin = env.admin().await;
    let app = router(env.st.clone());
    let (writes, _) = token(&env, &admin, WRITE).await;
    let (trashes, _) = token(&env, &admin, TRASH).await;
    let a = env.folder(&admin, admin.root(), "a").await;
    let b = env.folder(&admin, admin.root(), "b").await;
    let incoming = env.upload(&admin, &a, "report.txt", b"new").await;
    let existing = env.upload(&admin, &b, "report.txt", b"old").await;
    let replace = json!({ "ids": [incoming], "dest_id": b, "resolutions": { incoming.clone(): "replace" } });
    let trashed = |id: String| {
        let db = env.st.db.clone();
        async move { sqlx::query_scalar::<_, bool>("SELECT trashed_at IS NOT NULL FROM nodes WHERE id = ?").bind(id).fetch_one(&db).await.unwrap() }
    };

    let (status, body) = send(&app, "POST", "/api/nodes/move", &bearer(&writes), Some(replace.clone())).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("token_permission")), "{body}");
    let (status, body) = send(&app, "POST", "/api/nodes/copy", &bearer(&writes), Some(replace.clone())).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("token_permission")), "{body}");
    assert!(!trashed(existing.clone()).await);

    let space = env.st.shared_root().unwrap();
    let away = json!({ "ids": [incoming], "dest_id": space });
    let (status, body) = send(&app, "POST", "/api/nodes/move", &bearer(&writes), Some(away)).await;
    assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("token_permission")), "{body}");

    let (status, body) = send(&app, "POST", "/api/nodes/move", &bearer(&trashes), Some(replace)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(trashed(existing).await);
}

#[tokio::test]
async fn the_activity_log_names_the_token() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let app = router(env.st.clone());
    let (token, _) = token(&env, &amy, TRASH).await;
    let (status, made) = send(&app, "POST", "/api/folders", &bearer(&token), Some(json!({ "parent_id": amy.root(), "name": "From an agent" }))).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let (status, body) = send(&app, "POST", "/api/nodes/trash", &bearer(&token), Some(json!({ "ids": [made["id"]] }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let details: Vec<(String, String)> =
        sqlx::query_as("SELECT action, detail FROM activity WHERE user_id = ? ORDER BY id").bind(amy.id).fetch_all(&env.st.db).await.unwrap();
    assert_eq!(details.len(), 2, "{details:?}");
    assert!(details.iter().all(|(_, d)| d.ends_with("through API token Agent")), "{details:?}");
}

/// Naming itself in the log doesn't make a token's batches check one item at a time, as a protocol credential's do
#[tokio::test]
async fn a_batch_to_the_trash_checks_a_token_like_a_session() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let mut ids = Vec::new();
    for i in 0..40 {
        ids.push(env.folder(&amy, amy.root(), &format!("f{i}")).await);
    }
    let mut acting = amy.clone();
    acting.api_token = Some(ApiToken { id: "t".into(), permissions: vec![Permission::FilesRead, Permission::FilesWrite, Permission::FilesTrash], folder: None });
    acting.activity_source = Some("API token Agent".into());
    let before = crate::tree::NODE_FOR_CALLS.with(|n| n.get());
    let req = serde_json::from_value(json!({ "ids": ids })).unwrap();
    let _ = crate::nodes::trash(State(env.st.clone()), acting.clone(), Json(req)).await.unwrap();
    let calls = crate::tree::NODE_FOR_CALLS.with(|n| n.get()) - before;
    assert!(calls < ids.len(), "{calls} lookups for {} items", ids.len());

    // Without the permission, the same batch is refused item by item all the same
    acting.api_token = Some(ApiToken { id: "t".into(), permissions: vec![Permission::FilesRead, Permission::FilesWrite], folder: None });
    let more = env.folder(&amy, amy.root(), "kept").await;
    let req = serde_json::from_value(json!({ "ids": [more] })).unwrap();
    let refused = crate::nodes::trash(State(env.st.clone()), acting, Json(req)).await.unwrap_err();
    assert_eq!(refused.code, Some("token_permission"));
}

#[tokio::test]
async fn the_access_review_lists_tokens() {
    let env = testutil::env().await;
    let admin = env.admin().await;
    let amy = env.user("amy", true).await;
    let _ = token(&env, &amy, WRITE).await;
    let Json(review) = crate::access_review::get(State(env.st.clone()), auth::Admin(admin)).await.unwrap();
    let review = serde_json::to_value(&review).unwrap();
    let person = review["people"].as_array().unwrap().iter().find(|p| p["username"] == "amy").unwrap().clone();
    assert_eq!(person["api_tokens"][0]["name"], "Agent");
    assert_eq!(person["api_tokens"][0]["permissions"], json!(WRITE));
}
