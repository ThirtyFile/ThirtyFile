use axum::{body::Body, http::Request as HttpRequest};
use tower::ServiceExt;

use super::*;
use crate::testutil::{self, TestEnv};

fn addr(ip: &str) -> ConnectInfo<SocketAddr> {
    ConnectInfo(format!("{ip}:5000").parse().unwrap())
}

async fn start_from(env: &TestEnv, ip: &str) -> AppResult<Started> {
    start(State(env.st.clone()), addr(ip), HeaderMap::new(), Json(StartReq { name: Some("tfile on laptop".into()) })).await.map(|Json(s)| s)
}

async fn ask(env: &TestEnv, secret: &str) -> Result<Value, (StatusCode, Option<&'static str>)> {
    poll(State(env.st.clone()), addr("203.0.113.5"), HeaderMap::new(), Json(PollReq { device_code: secret.into() }))
        .await
        .map(|Json(v)| v)
        .map_err(|e| (e.status, e.code))
}

/// As if the program had waited its interval
fn waited(env: &TestEnv) {
    for r in env.st.part::<Memory>().requests.lock().values_mut() {
        r.last_asked -= INTERVAL;
    }
}

fn choice(folder: Option<&str>) -> CreateReq {
    serde_json::from_value(
        json!({ "name": "tfile on laptop", "permissions": ["files.read", "files.write"], "expires_days": 7, "folder_id": folder, "password": testutil::password() }),
    )
    .unwrap()
}

async fn approve_as(env: &TestEnv, user: &User, code: &str, folder: Option<&str>) -> AppResult<Value> {
    approve(State(env.st.clone()), user.clone(), Path(code.into()), addr("198.51.100.7"), HeaderMap::new(), Json(choice(folder))).await.map(|Json(v)| v)
}

#[tokio::test]
async fn a_program_is_signed_in_once_the_person_approves_in_the_browser() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let (session, _) = env.sign_in(&amy, "Browser").await;
    let folder = env.folder(&amy, amy.root(), "Agent").await;
    let s = start_from(&env, "203.0.113.5").await.unwrap();
    assert_eq!((s.verification_uri, s.expires_in, s.interval), ("/device", EXPIRES, INTERVAL));
    assert!(s.user_code.len() == 9 && s.user_code.as_bytes()[4] == b'-', "{}", s.user_code);

    // Asked at once: too early; then waiting for the person
    assert_eq!(ask(&env, &s.device_code).await.unwrap_err(), (StatusCode::BAD_REQUEST, Some("slow_down")));
    waited(&env);
    assert_eq!(ask(&env, &s.device_code).await.unwrap_err(), (StatusCode::BAD_REQUEST, Some("authorization_pending")));

    // The person sees what asks, typed in any case, with or without the dash
    let typed = s.user_code.replace('-', "").to_lowercase();
    let Json(seen) = get(State(env.st.clone()), session.clone(), Path(typed.clone())).await.unwrap();
    assert_eq!((seen.name.as_str(), seen.ip.as_str(), seen.user_code.as_str()), ("tfile on laptop", "203.0.113.5", s.user_code.as_str()));

    // Approving asks for the password, as making a token does, and makes the token chosen
    let mut wrong = choice(Some(&folder));
    wrong.password = Some(testutil::wrong_password());
    assert!(approve(State(env.st.clone()), session.clone(), Path(typed.clone()), addr("198.51.100.7"), HeaderMap::new(), Json(wrong)).await.is_err());
    let approved = approve_as(&env, &session, &typed, Some(&folder)).await.unwrap();
    assert!(approved.get("token").is_none(), "the browser never sees the token");
    assert_eq!(approved["api_token"]["folder_id"], folder.as_str());

    // The program gets it, once
    waited(&env);
    let got = ask(&env, &s.device_code).await.unwrap();
    let token = got["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("tft_"));
    assert_eq!(got["api_token"]["permissions"], json!(["files.read", "files.write"]));
    assert_eq!(ask(&env, &s.device_code).await.unwrap_err(), (StatusCode::BAD_REQUEST, Some("expired_token")));
    // ...and the code is used up
    assert_eq!(get(State(env.st.clone()), session.clone(), Path(typed)).await.unwrap_err().status, StatusCode::NOT_FOUND);

    // The token works, and stops itself (`tfile auth logout`)
    let app = crate::app::routes::router(env.st.clone());
    let call = |method: &str| {
        HttpRequest::builder()
            .method(method)
            .uri(if method == "GET" { "/api/auth/me" } else { "/api/auth/token" })
            .header("authorization", format!("Bearer {token}"))
            .extension(addr("203.0.113.5"))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(app.clone().oneshot(call("GET")).await.unwrap().status(), StatusCode::OK);
    assert_eq!(app.clone().oneshot(call("DELETE")).await.unwrap().status(), StatusCode::OK);
    assert_eq!(app.clone().oneshot(call("GET")).await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_denied_or_expired_sign_in_gives_nothing() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let (session, _) = env.sign_in(&amy, "Browser").await;

    let s = start_from(&env, "203.0.113.5").await.unwrap();
    let _ = deny(State(env.st.clone()), session.clone(), Path(s.user_code.clone())).await.unwrap();
    waited(&env);
    assert_eq!(ask(&env, &s.device_code).await.unwrap_err(), (StatusCode::FORBIDDEN, Some("access_denied")));
    assert!(approve_as(&env, &session, &s.user_code, None).await.is_err(), "denied is final");

    // Ten minutes later it is gone
    let s = start_from(&env, "203.0.113.5").await.unwrap();
    for r in env.st.part::<Memory>().requests.lock().values_mut() {
        r.created_at -= EXPIRES;
    }
    assert_eq!(get(State(env.st.clone()), session.clone(), Path(s.user_code.clone())).await.unwrap_err().status, StatusCode::NOT_FOUND);
    assert_eq!(ask(&env, &s.device_code).await.unwrap_err(), (StatusCode::BAD_REQUEST, Some("expired_token")));
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM api_tokens").fetch_one(&env.st.db).await.unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn a_code_is_approved_once() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let (session, _) = env.sign_in(&amy, "Browser").await;
    let s = start_from(&env, "203.0.113.5").await.unwrap();
    approve_as(&env, &session, &s.user_code, None).await.unwrap();
    assert_eq!(approve_as(&env, &session, &s.user_code, None).await.unwrap_err().status, StatusCode::NOT_FOUND);
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM api_tokens").fetch_one(&env.st.db).await.unwrap();
    assert_eq!(count, 1, "the second approval made no token");
}

#[tokio::test]
async fn guessing_codes_and_starting_many_sign_ins_are_limited() {
    let env = testutil::env().await;
    let amy = env.user("amy", true).await;
    let (session, _) = env.sign_in(&amy, "Browser").await;
    let s = start_from(&env, "203.0.113.5").await.unwrap();
    for _ in 0..WRONG_CODES {
        assert_eq!(get(State(env.st.clone()), session.clone(), Path("BBBB-BBBB".into())).await.unwrap_err().status, StatusCode::NOT_FOUND);
    }
    // Even the right code is refused now, for this account
    assert_eq!(get(State(env.st.clone()), session.clone(), Path(s.user_code.clone())).await.unwrap_err().status, StatusCode::TOO_MANY_REQUESTS);
    let ben = env.user("ben", true).await;
    let (ben, _) = env.sign_in(&ben, "Browser").await;
    assert!(get(State(env.st.clone()), ben, Path(s.user_code)).await.is_ok());

    // One address starts only so many
    for _ in 1..STARTS_PER_ADDRESS {
        start_from(&env, "198.51.100.9").await.unwrap();
    }
    start_from(&env, "198.51.100.9").await.unwrap();
    assert_eq!(start_from(&env, "198.51.100.9").await.unwrap_err().status, StatusCode::TOO_MANY_REQUESTS);
    assert!(start_from(&env, "198.51.100.10").await.is_ok());
    // A made-up secret is a failed attempt
    assert_eq!(ask(&env, "not a secret").await.unwrap_err(), (StatusCode::BAD_REQUEST, Some("expired_token")));
}
