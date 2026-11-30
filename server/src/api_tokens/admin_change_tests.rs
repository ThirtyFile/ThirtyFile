//! #758: changing the Control panel with an API token (`admin.users`, `admin.spaces`, `admin.storage`, `admin.settings`).
//! What waits for an approval is kept and changes nothing until its owner approves; what only a person does in the
//! browser is refused to every token and app password; the fields a token may not send are refused before an approval is
//! even kept. Every such operation, entry and field is tried, so a new one can't be added without being covered.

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
    operations::{BROWSER_ONLY, Level, OPERATIONS},
    testutil::{self, TestEnv},
};

const ADMINISTER: &[&str] = &["files.read", "admin.read", "admin.users", "admin.spaces", "admin.storage", "admin.settings"];

fn addr() -> ConnectInfo<SocketAddr> {
    ConnectInfo("203.0.113.9:5000".parse().unwrap())
}

async fn make(env: &TestEnv, user: &User, name: &str, permissions: &[&str]) -> String {
    let body = json!({ "name": name, "permissions": permissions, "password": testutil::password() });
    let Json(v) = create(State(env.st.clone()), user.clone(), addr(), HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.unwrap();
    v["token"].as_str().unwrap().to_string()
}

/// A request signed in with this Authorization header: (status, JSON answer)
async fn send(app: &Router, method: &str, uri: &str, authorization: &str, body: Option<&Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(Method::from_bytes(method.as_bytes()).unwrap()).uri(uri).header(header::AUTHORIZATION, authorization).extension(addr());
    let req = match body {
        Some(b) => req.header(header::CONTENT_TYPE, "application/json").body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    };
    let res = app.clone().oneshot(req.unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A path with something in place of each parameter
fn sample(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').map(|p| if p.starts_with('{') { "2" } else { p }).collect();
    format!("/api{}", parts.join("/"))
}

/// A body with `field` (`config.password` inside `config`) set to `value`
fn with_field(field: &str, value: Value) -> Value {
    field.rsplit('.').fold(value, |inner, part| json!({ part: inner }))
}

/// The entries of the activity log of what a token did
async fn done_by_tokens(env: &TestEnv) -> i64 {
    sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM activity WHERE detail LIKE '%through API token%'").fetch_one(&env.st.db).await.unwrap().0
}

async fn send_cookie(app: &Router, method: &str, uri: &str, cookie: &str, body: &Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).unwrap())
        .uri(uri)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .extension(addr())
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Tokens that ask, a new one every five approvals (no more wait for one token at a time)
struct Asking<'a> {
    env: &'a TestEnv,
    admin: &'a User,
    token: String,
    asked: usize,
}

impl Asking<'_> {
    async fn bearer(&mut self) -> String {
        if self.asked == 5 {
            self.token = make(self.env, self.admin, "Admin agent", ADMINISTER).await;
            self.asked = 0;
        }
        self.asked += 1;
        format!("Bearer {}", self.token)
    }
}

#[tokio::test]
async fn each_approval_and_browser_only_operation_refuses_a_token_without_approval() {
    let env = testutil::env().await;
    let app = router(env.st.clone());
    let admin = env.admin().await;
    let token = make(&env, &admin, "Admin agent", ADMINISTER).await;
    let mut asking = Asking { env: &env, admin: &admin, token, asked: 0 };
    let users = || async { sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM users").fetch_one(&env.st.db).await.unwrap().0 };
    let accounts = users().await;
    let mut problems = Vec::new();

    // Every change of the Control panel that waits for an approval is kept, and nothing runs
    let mut kept = 0;
    for o in OPERATIONS.iter().filter(|o| o.permission.admin() && o.level == Level::Approval) {
        let body = (o.method != "GET").then(|| json!({}));
        let (status, answer) = send(&app, o.method, &sample(o.path), &asking.bearer().await, body.as_ref()).await;
        if status != StatusCode::ACCEPTED || answer["approval"]["stage"] != "waiting" || answer["approval"]["operation"] != o.id {
            problems.push(format!("{}: expected to wait for an approval, got {status} {answer}", o.id));
        }
        kept += 1;
    }
    assert!(kept >= 40, "{kept}");

    // What only a person does in the browser: refused to an API token and to an app password, whatever they send
    let body = json!({ "name": "NAS", "scope": "write", "password": testutil::password() });
    let Json(made) =
        crate::tokens::create(State(env.st.clone()), admin.clone(), addr(), HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.unwrap();
    let basic = format!("Basic {}", STANDARD.encode(format!("{}:{}", admin.username, made["token"].as_str().unwrap())));
    for b in BROWSER_ONLY {
        for authorization in [asking.bearer().await, basic.clone()] {
            let (status, answer) = send(&app, b.method, &sample(b.path), &authorization, Some(&json!({ "enabled": true }))).await;
            let message = answer["error"].as_str().unwrap_or_default();
            if (status, answer["code"].as_str()) != (StatusCode::FORBIDDEN, Some("browser_only")) || !message.contains(b.reason) {
                problems.push(format!("{} {} {}: expected browser_only, got {status} {answer}", b.id, b.method, b.path));
            }
        }
    }

    // A field only the browser sends is refused, whole, before anything is kept; without it the operation goes on
    let mut fields = 0;
    for o in OPERATIONS.iter().filter(|o| !o.browser_only_fields.is_empty()) {
        for f in o.browser_only_fields {
            let refused_value = match f.allowed.map(|a| serde_json::from_str::<Value>(a).unwrap()) {
                Some(Value::Bool(b)) => Value::Bool(!b),
                Some(_) => json!("admin"),
                None => json!("example"),
            };
            let line = format!("{} {}", o.id, f.field);
            let (status, answer) = send(&app, o.method, &sample(o.path), &asking.bearer().await, Some(&with_field(f.field, refused_value))).await;
            let message = answer["error"].as_str().unwrap_or_default();
            if (status, answer["code"].as_str()) != (StatusCode::FORBIDDEN, Some("browser_only_field")) || !message.contains(f.field) {
                problems.push(format!("{line}: expected browser_only_field, got {status} {answer}"));
            }
            // (null and "" are no value; the one value allowed is allowed)
            for sent in [Value::Null, json!("")].into_iter().chain(f.allowed.map(|a| serde_json::from_str(a).unwrap())) {
                let (status, answer) = send(&app, o.method, &sample(o.path), &asking.bearer().await, Some(&with_field(f.field, sent.clone()))).await;
                if answer["code"] == "browser_only_field" || (o.level == Level::Approval && status != StatusCode::ACCEPTED) {
                    problems.push(format!("{line} = {sent}: refused, {status} {answer}"));
                }
            }
            fields += 1;
        }
    }
    assert!(fields >= 20, "{fields}");
    // A token that doesn't sign in is told that first, not which field it may not send
    let (status, _) = send(&app, "POST", "/api/admin/users", "Bearer tft_000000000000_nothing", Some(&json!({ "username": "x", "password": "y" }))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // A token without the permission is told it lacks it
    let view = make(&env, &admin, "Viewer", &["files.read", "admin.read"]).await;
    let (status, answer) = send(&app, "POST", "/api/admin/users", &format!("Bearer {view}"), Some(&json!({ "username": "x", "role": "admin" }))).await;
    assert_eq!((status, answer["code"].as_str()), (StatusCode::FORBIDDEN, Some("token_permission")), "{answer}");
    // The browser itself does them, as always
    let (_, cookie) = env.sign_in(&admin, "Browser").await;
    let (status, answer) = send_cookie(&app, "POST", "/api/admin/users", &cookie, &json!({ "username": "carol", "password": testutil::password() })).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let (_, answer) = send_cookie(&app, "PUT", "/api/admin/email", &cookie, &json!({ "enabled": false, "my_password": testutil::password() })).await;
    assert_ne!(answer["code"], "browser_only", "{answer}");

    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    assert_eq!(done_by_tokens(&env).await, 0, "nothing ran as a token");
    assert_eq!(users().await, accounts + 1, "only the browser made an account");
}

#[tokio::test]
async fn an_approved_change_runs_as_the_token_and_the_activity_log_names_who_approved() {
    let env = testutil::env().await;
    let app = router(env.st.clone());
    let admin = env.admin().await;
    let (session, _) = env.sign_in(&admin, "Browser").await;
    let bearer = format!("Bearer {}", make(&env, &admin, "Admin agent", ADMINISTER).await);
    let (_, cookie) = env.sign_in(&admin, "Browser").await;
    let approve = |id: String| {
        let (app, cookie) = (app.clone(), cookie.clone());
        async move {
            let (status, answer) = send_cookie(&app, "POST", &format!("/api/approvals/{id}/approve"), &cookie, &json!({ "password": testutil::password() })).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            answer
        }
    };

    // Creating an account: kept, and the owner sees what it sends
    let (status, asked) = send(&app, "POST", "/api/admin/users", &bearer, Some(&json!({ "username": "bob", "display_name": "Bob" }))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    let id = asked["approval"]["id"].as_str().unwrap().to_string();
    let Json(seen) = crate::approvals::details(State(env.st.clone()), session.clone(), Path(id.clone())).await.unwrap();
    let seen = serde_json::to_value(seen).unwrap();
    assert_eq!((seen["operation"].as_str(), seen["parameters"]["username"].as_str()), (Some("users.create"), Some("bob")));
    assert!(sqlx::query("SELECT 1 FROM users WHERE username = 'bob'").fetch_optional(&env.st.db).await.unwrap().is_none(), "not made yet");

    // Approved: it runs as the token, once
    let done = approve(id.clone()).await;
    assert_eq!((done["stage"].as_str(), done["status"].as_u64()), (Some("done"), Some(200)), "{done}");
    assert_eq!(done["result"]["username"], "bob");
    let (hash, role): (String, String) = sqlx::query_as("SELECT password_hash, role FROM users WHERE username = 'bob'").fetch_one(&env.st.db).await.unwrap();
    assert_eq!((hash.as_str(), role.as_str()), (crate::auth::NO_PASSWORD, "user"), "no password, no administrator");
    let (detail,): (String,) =
        sqlx::query_as("SELECT detail FROM activity WHERE action = 'user_create' ORDER BY id DESC LIMIT 1").fetch_one(&env.st.db).await.unwrap();
    assert!(detail.contains("bob") && detail.contains("Admin agent") && detail.contains(&format!("approved by {}", admin.username)), "{detail}");
    let (_, followed) = send(&app, "GET", &format!("/api/approvals/{id}"), &bearer, None).await;
    assert_eq!(followed["stage"], "done");

    // What it names in the Control panel is shown by name, and must be as it was when it was asked for
    let (bob,): (i64,) = sqlx::query_as("SELECT id FROM users WHERE username = 'bob'").fetch_one(&env.st.db).await.unwrap();
    let (status, asked) = send(&app, "PATCH", &format!("/api/admin/users/{bob}"), &bearer, Some(&json!({ "display_name": "Robert" }))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    let id = asked["approval"]["id"].as_str().unwrap().to_string();
    let Json(seen) = crate::approvals::details(State(env.st.clone()), session.clone(), Path(id.clone())).await.unwrap();
    let seen = serde_json::to_value(seen).unwrap();
    assert_eq!(seen["subjects"], json!([{ "kind": "account", "id": bob.to_string(), "name": "bob" }]));
    sqlx::query("UPDATE users SET username = 'bobby' WHERE id = ?").bind(bob).execute(&env.st.db).await.unwrap();
    let failed = approve(id).await;
    assert_eq!(failed["stage"], "failed", "{failed}");
    let (name,): (String,) = sqlx::query_as("SELECT display_name FROM users WHERE id = ?").bind(bob).fetch_one(&env.st.db).await.unwrap();
    assert_eq!(name, "Bob", "it didn't run");

    // A direct change runs at once, named in the activity log
    let (status, made) = send(&app, "POST", "/api/drives", &bearer, Some(&json!({ "name": "Agent space" }))).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let (detail,): (String,) = sqlx::query_as("SELECT detail FROM activity ORDER BY id DESC LIMIT 1").fetch_one(&env.st.db).await.unwrap();
    assert!(detail.contains("Admin agent"), "{detail}");
}
