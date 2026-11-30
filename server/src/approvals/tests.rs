use axum::Router;
use tower::ServiceExt;

use super::*;
use crate::testutil::{self, TestEnv};

const PURGE: &[&str] = &["files.read", "files.write", "files.trash", "files.purge"];

fn addr() -> ConnectInfo<SocketAddr> {
    ConnectInfo("203.0.113.9:5000".parse().unwrap())
}

async fn make_token(env: &TestEnv, user: &User, permissions: &[&str]) -> String {
    let body = json!({ "name": "Cleaner", "permissions": permissions, "password": testutil::password() });
    let Json(v) =
        crate::api_tokens::create(State(env.st.clone()), user.clone(), addr(), HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.unwrap();
    v["token"].as_str().unwrap().to_string()
}

async fn send(app: &Router, token: &str, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = axum::http::Request::builder().method(method).uri(uri).header(header::AUTHORIZATION, format!("Bearer {token}")).extension(addr());
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let req = req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn trashed(env: &TestEnv, user: &User, name: &str) -> String {
    let id = env.upload(user, user.root(), name, b"old").await;
    let _ = crate::nodes::trash(State(env.st.clone()), user.clone(), Json(serde_json::from_value(json!({ "ids": [id] })).unwrap())).await.unwrap();
    id
}

async fn answer(env: &TestEnv, session: &User, id: &str, password: String) -> AppResult<ApprovalInfo> {
    approve(State(env.st.clone()), session.clone(), Path(id.into()), addr(), Json(ApproveReq { password: Some(password), code: None })).await.map(|Json(i)| i)
}

#[tokio::test]
async fn deleting_for_good_waits_for_the_owner_and_runs_once_approved() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let (session, _) = env.sign_in(&amy, "Browser").await;
    let app = crate::app::routes::router(env.st.clone());
    let token = make_token(&env, &amy, PURGE).await;
    let old = trashed(&env, &amy, "old.txt").await;

    // Asked with the token: kept, not done
    let (status, asked) = send(&app, &token, "POST", "/api/trash/delete", Some(json!({ "ids": [old] }))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{asked}");
    let id = asked["approval"]["id"].as_str().unwrap().to_string();
    assert_eq!((asked["approval"]["stage"].as_str(), asked["approval"]["operation"].as_str()), (Some("waiting"), Some("trash.delete")));
    assert_eq!(asked["approval"]["url"], format!("/approvals/{id}"));
    let mut conn = env.st.db.acquire().await.unwrap();
    assert!(tree::get_node(&mut conn, &old).await.unwrap().is_some(), "nothing was deleted yet");
    let (kind,): (String,) =
        sqlx::query_as("SELECT kind FROM notifications WHERE user_id = ? ORDER BY id DESC LIMIT 1").bind(amy.id).fetch_one(&mut *conn).await.unwrap();
    assert_eq!(kind, "approval", "the owner is told");
    drop(conn);

    // The token follows it; the owner sees what it would do
    let (_, followed) = send(&app, &token, "GET", &format!("/api/approvals/{id}"), None).await;
    assert_eq!(followed["stage"], "waiting");
    let Json(seen) = details(State(env.st.clone()), session.clone(), Path(id.clone())).await.unwrap();
    assert_eq!((seen.items.len(), seen.items[0].name.as_str(), seen.items[0].in_trash), (1, "old.txt", true));
    assert_eq!(seen.token, "Cleaner");
    assert_eq!(seen.parameters, json!({ "ids": [old] }));

    // A token can't answer it; the wrong password doesn't; the right one runs it
    let (status, _) = send(&app, &token, "POST", &format!("/api/approvals/{id}/approve"), Some(json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(answer(&env, &session, &id, testutil::wrong_password()).await.is_err());
    let done = answer(&env, &session, &id, testutil::password().into()).await.unwrap();
    assert_eq!((done.stage, done.approved_by.as_deref(), done.status), (Stage::Done, Some("amy"), Some(200)), "{:?}", done.result);
    let mut conn = env.st.db.acquire().await.unwrap();
    assert!(tree::get_node(&mut conn, &old).await.unwrap().is_none(), "deleted for good");
    let (detail,): (String,) =
        sqlx::query_as("SELECT detail FROM activity WHERE node_name = 'old.txt' ORDER BY id DESC LIMIT 1").fetch_one(&mut *conn).await.unwrap();
    assert!(detail.contains("Cleaner") && detail.contains("approved by amy"), "{detail}");
    drop(conn);

    // The program gets the result; it runs once
    let (_, followed) = send(&app, &token, "GET", &format!("/api/approvals/{id}"), None).await;
    assert_eq!((followed["stage"].as_str(), followed["status"].as_u64()), (Some("done"), Some(200)));
    assert_eq!(answer(&env, &session, &id, testutil::password().into()).await.unwrap_err().status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_refused_changed_or_expired_approval_runs_nothing() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let (session, _) = env.sign_in(&amy, "Browser").await;
    let app = crate::app::routes::router(env.st.clone());
    let token = make_token(&env, &amy, PURGE).await;
    let ask = |ids: Vec<String>| {
        let (app, token) = (app.clone(), token.clone());
        async move {
            let (status, v) = send(&app, &token, "POST", "/api/trash/delete", Some(json!({ "ids": ids }))).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{v}");
            v["approval"]["id"].as_str().unwrap().to_string()
        }
    };

    // Refused
    let a = trashed(&env, &amy, "a.txt").await;
    let refused = ask(vec![a.clone()]).await;
    let Json(r) = refuse(State(env.st.clone()), session.clone(), Path(refused.clone()), HeaderMap::new()).await.unwrap();
    assert_eq!(r.stage, Stage::Refused);
    assert_eq!(answer(&env, &session, &refused, testutil::password().into()).await.unwrap_err().status, StatusCode::CONFLICT);

    // Changed after it was asked for: restored from the trash meanwhile
    let changed = ask(vec![a.clone()]).await;
    let _ = crate::nodes::restore(State(env.st.clone()), amy.clone(), Json(serde_json::from_value(json!({ "ids": [a] })).unwrap())).await.unwrap();
    let failed = answer(&env, &session, &changed, testutil::password().into()).await.unwrap();
    assert_eq!(failed.stage, Stage::Failed);
    assert!(failed.error.unwrap().contains("changed"));
    let mut conn = env.st.db.acquire().await.unwrap();
    assert!(tree::get_node(&mut conn, &a).await.unwrap().unwrap().trashed_at.is_none(), "still there, restored");
    drop(conn);

    // Expired
    let b = trashed(&env, &amy, "b.txt").await;
    let late = ask(vec![b.clone()]).await;
    env.st.part::<Memory>().approvals.lock().get_mut(&late).unwrap().created_at -= EXPIRES + 1;
    let (_, followed) = send(&app, &token, "GET", &format!("/api/approvals/{late}"), None).await;
    assert_eq!(followed["stage"], "expired");
    assert_eq!(answer(&env, &session, &late, testutil::password().into()).await.unwrap_err().status, StatusCode::CONFLICT);

    // Emptying the trash: what was in it is what it empties
    let empty = {
        let (status, v) = send(&app, &token, "POST", "/api/trash/empty", None).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{v}");
        v["approval"]["id"].as_str().unwrap().to_string()
    };
    let Json(seen) = details(State(env.st.clone()), session.clone(), Path(empty.clone())).await.unwrap();
    assert_eq!(seen.trash_items, Some(1));
    trashed(&env, &amy, "c.txt").await;
    assert_eq!(answer(&env, &session, &empty, testutil::password().into()).await.unwrap().stage, Stage::Failed);
}

#[tokio::test]
async fn only_so_many_wait_and_only_their_token_and_owner_see_them() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let ben = env.user("ben", true).await;
    let (ben_session, _) = env.sign_in(&ben, "Browser").await;
    let app = crate::app::routes::router(env.st.clone());
    let token = make_token(&env, &amy, PURGE).await;
    let other = make_token(&env, &amy, PURGE).await;
    let item = trashed(&env, &amy, "x.txt").await;
    let mut first = String::new();
    for i in 0..MAX_WAITING {
        let (status, v) = send(&app, &token, "POST", "/api/trash/delete", Some(json!({ "ids": [item] }))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        if i == 0 {
            first = v["approval"]["id"].as_str().unwrap().to_string();
        }
    }
    let (status, v) = send(&app, &token, "POST", "/api/trash/delete", Some(json!({ "ids": [item] }))).await;
    assert_eq!((status, v["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("too_many_approvals")));
    // Another token of the same person, and someone else, don't see it
    assert_eq!(send(&app, &other, "GET", &format!("/api/approvals/{first}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(details(State(env.st.clone()), ben_session, Path(first)).await.unwrap_err().status, StatusCode::NOT_FOUND);
    // Without the permission there is nothing to approve
    let trash_only = make_token(&env, &amy, &["files.read", "files.write", "files.trash"]).await;
    let (status, v) = send(&app, &trash_only, "POST", "/api/trash/delete", Some(json!({ "ids": [item] }))).await;
    assert_eq!((status, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("token_permission")));
}
