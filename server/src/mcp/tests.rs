use axum::{Router, body::Body, extract::Query};

use crate::auth::User;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tower::ServiceExt;

use super::*;
use crate::testutil::{self, TestEnv};

fn addr() -> ConnectInfo<SocketAddr> {
    ConnectInfo("203.0.113.9:5000".parse().unwrap())
}

const REDIRECT: &str = "http://127.0.0.1:33418/callback";
const VERIFIER: &str = "a-verifier-of-the-client-that-is-long-enough-for-pkce-0123456789";

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(<sha2::Sha256 as sha2::Digest>::digest(verifier.as_bytes()))
}

async fn send(app: &Router, method: &str, uri: &str, headers: &[(&str, String)], body: Body) -> (StatusCode, HeaderMap, Value) {
    let mut req = axum::http::Request::builder().method(method).uri(uri).extension(addr());
    for (name, value) in headers {
        req = req.header(*name, value);
    }
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn json_post(app: &Router, uri: &str, body: Value) -> (StatusCode, HeaderMap, Value) {
    send(app, "POST", uri, &[("content-type", "application/json".into())], Body::from(body.to_string())).await
}

async fn register(app: &Router) -> String {
    let (status, _, v) = json_post(app, "/oauth/register", json!({ "redirect_uris": [REDIRECT], "client_name": "Test agent" })).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    v["client_id"].as_str().unwrap().to_string()
}

fn ask(client: &str) -> Value {
    json!({ "client_id": client, "redirect_uri": REDIRECT, "response_type": "code", "code_challenge": challenge(VERIFIER), "code_challenge_method": "S256" })
}

/// The person approves on the page: the code the browser is sent back with
async fn approved_code(env: &TestEnv, session: &User, client: &str, permissions: &[&str]) -> String {
    let mut body = ask(client);
    body["token"] = json!({ "name": "Test agent", "permissions": permissions, "expires_days": 7, "password": testutil::password() });
    let Json(v) = oauth::approve(State(env.st.clone()), session.clone(), addr(), HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.unwrap();
    let redirect = reqwest::Url::parse(v["redirect"].as_str().unwrap()).unwrap();
    assert!(redirect.as_str().starts_with(REDIRECT));
    redirect.query_pairs().find(|(k, _)| k == "code").unwrap().1.into_owned()
}

async fn exchange(app: &Router, client: &str, code: &str, verifier: &str) -> (StatusCode, Value) {
    let form = format!("grant_type=authorization_code&code={code}&redirect_uri={}&client_id={client}&code_verifier={verifier}", urlencode(REDIRECT));
    let (status, _, v) = send(app, "POST", "/oauth/token", &[("content-type", "application/x-www-form-urlencoded".into())], Body::from(form)).await;
    (status, v)
}

fn urlencode(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

async fn rpc(app: &Router, token: &str, message: Value) -> (StatusCode, HeaderMap, Value) {
    send(app, "POST", "/mcp", &[("content-type", "application/json".into()), ("authorization", format!("Bearer {token}"))], Body::from(message.to_string())).await
}

async fn call(app: &Router, token: &str, tool: &str, arguments: Value) -> (bool, Value) {
    let (status, _, v) = rpc(app, token, json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": arguments } })).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let result = &v["result"];
    let text = result["content"][0]["text"].as_str().unwrap();
    (result["isError"].as_bool().unwrap(), serde_json::from_str(text).unwrap())
}

#[tokio::test]
async fn nothing_answers_until_an_administrator_turns_it_on() {
    let env = testutil::env().await;
    let app = crate::app::routes::router(env.st.clone());
    for uri in ["/.well-known/oauth-authorization-server", "/.well-known/oauth-protected-resource"] {
        assert_eq!(send(&app, "GET", uri, &[], Body::empty()).await.0, StatusCode::NOT_FOUND, "{uri}");
    }
    assert_eq!(json_post(&app, "/oauth/register", json!({ "redirect_uris": [REDIRECT] })).await.0, StatusCode::NOT_FOUND);
    assert_eq!(json_post(&app, "/mcp", json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_mcp_client_signs_in_with_oauth_and_works_with_the_token_it_gets() {
    let env = testutil::env().await;
    env.st.system.write().mcp_enabled = true;
    let app = crate::app::routes::router(env.st.clone());
    let amy = env.user("amy", true).await;
    let (session, _) = env.sign_in(&amy, "Browser").await;

    // The server describes itself, and /mcp says where to sign in
    let (_, _, server) = send(&app, "GET", "/.well-known/oauth-authorization-server", &[("host", "files.example.com".into())], Body::empty()).await;
    assert_eq!(server["token_endpoint"], "http://files.example.com/oauth/token");
    assert_eq!(server["code_challenge_methods_supported"], json!(["S256"]));
    let (status, headers, _) = send(&app, "POST", "/mcp", &[("host", "files.example.com".into())], Body::from("{}")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(headers[header::WWW_AUTHENTICATE].to_str().unwrap().contains("http://files.example.com/.well-known/oauth-protected-resource"));

    // Register, approve on the page, exchange the code with the verifier
    let client = register(&app).await;
    let Json(page) = oauth::describe(State(env.st.clone()), session.clone(), Query(serde_json::from_value(ask(&client)).unwrap())).await.unwrap();
    assert_eq!((page.client_name.as_str(), page.redirect_host.as_str()), ("Test agent", "127.0.0.1"));
    let code = approved_code(&env, &session, &client, &["files.read", "files.write"]).await;
    let (status, got) = exchange(&app, &client, &code, VERIFIER).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    let token = got["access_token"].as_str().unwrap().to_string();
    assert!(token.starts_with("tft_") && got["token_type"] == "Bearer");

    // MCP with it
    let (_, _, init) = rpc(&app, &token, json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } })).await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let (_, _, tools) = rpc(&app, &token, json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).await;
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["search", "read", "execute"]);
    let (failed, found) = call(&app, &token, "search", json!({ "query": "create a folder" })).await;
    assert!(!failed && found["operations"][0]["operation"] == "files.folders.create", "{found}");
    let (failed, made) =
        call(&app, &token, "execute", json!({ "operation": "files.folders.create", "arguments": { "parent_id": amy.root(), "name": "From MCP" } })).await;
    assert!(!failed, "{made}");
    let (failed, up) =
        call(&app, &token, "execute", json!({ "operation": "files.upload", "arguments": { "parent_id": made["id"], "name": "note.txt", "text": "hello" } })).await;
    assert!(!failed, "{up}");
    let (_, listed) = call(&app, &token, "read", json!({ "operation": "files.list", "arguments": { "id": made["id"] } })).await;
    let items = listed.get("items").unwrap_or(&listed);
    assert_eq!(items[0]["name"], "note.txt", "{listed}");
    let (_, content) = call(&app, &token, "read", json!({ "operation": "files.download", "arguments": { "id": up["id"] } })).await;
    assert_eq!((content["encoding"].as_str(), content["content"].as_str()), (Some("utf-8"), Some("hello")));
    // read doesn't change anything; the token's permissions hold
    let (failed, refused) = call(&app, &token, "read", json!({ "operation": "files.trash", "arguments": { "ids": [up["id"]] } })).await;
    assert!(failed && refused["error"]["code"] == "not_read_only");
    let (failed, refused) = call(&app, &token, "execute", json!({ "operation": "files.trash", "arguments": { "ids": [up["id"]] } })).await;
    assert!(failed && refused["error"]["code"] == "token_permission", "{refused}");
    // What only a person does in the browser is found, said so, and never runs
    let (_, found) = call(&app, &token, "search", json!({ "query": "change the email server" })).await;
    let email = found["operations"].as_array().unwrap().iter().find(|o| o["operation"] == "settings.email.update").cloned().unwrap_or_default();
    assert_eq!(email["tool"], "none", "{found}");
    assert!(email["browser_only"].as_str().unwrap().starts_with("browser only: it affects sign-in"), "{found}");
    let (failed, refused) = call(&app, &token, "execute", json!({ "operation": "settings.email.update", "arguments": {} })).await;
    assert!(failed && refused["error"]["code"] == "browser_only", "{refused}");

    // A batch is bounded, and so is a message
    let batch: Vec<Value> = (0..21).map(|i| json!({ "jsonrpc": "2.0", "id": i, "method": "ping" })).collect();
    let (_, _, refused) = rpc(&app, &token, Value::Array(batch)).await;
    assert_eq!(refused["error"]["code"], -32600, "{refused}");
    let huge = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping", "params": { "pad": "x".repeat(MAX_MESSAGE) } });
    assert_eq!(rpc(&app, &token, huge).await.0, StatusCode::PAYLOAD_TOO_LARGE);

    // Removed under API tokens: the client is signed out
    let (_, _, removed) = send(&app, "DELETE", "/api/auth/token", &[("authorization", format!("Bearer {token}"))], Body::empty()).await;
    assert_eq!(removed["ok"], true);
    assert_eq!(rpc(&app, &token, json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" })).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn codes_are_bound_to_their_client_redirect_and_verifier_and_work_once() {
    let env = testutil::env().await;
    env.st.system.write().mcp_enabled = true;
    let app = crate::app::routes::router(env.st.clone());
    let amy = env.user("amy", true).await;
    let (session, _) = env.sign_in(&amy, "Browser").await;
    let client = register(&app).await;
    let other = register(&app).await;

    // The page refuses what the client didn't register, or a sign-in without PKCE
    let mut wrong = ask(&client);
    wrong["redirect_uri"] = "http://127.0.0.1:9/elsewhere".into();
    assert!(oauth::describe(State(env.st.clone()), session.clone(), Query(serde_json::from_value(wrong).unwrap())).await.is_err());
    let mut plain = ask(&client);
    plain["code_challenge_method"] = "plain".into();
    assert!(oauth::describe(State(env.st.clone()), session.clone(), Query(serde_json::from_value(plain).unwrap())).await.is_err());

    // A wrong verifier, or another client: no token, and the code is gone
    let code = approved_code(&env, &session, &client, &["files.read"]).await;
    assert_eq!(exchange(&app, &client, &code, "another-verifier-of-sufficient-length-0123456789-abcdefghij").await.1["error"], "invalid_grant");
    assert_eq!(exchange(&app, &client, &code, VERIFIER).await.1["error"], "invalid_grant", "used up by the failed try");
    let code = approved_code(&env, &session, &client, &["files.read"]).await;
    assert_eq!(exchange(&app, &other, &code, VERIFIER).await.1["error"], "invalid_grant");
    // The right one works once
    let code = approved_code(&env, &session, &client, &["files.read"]).await;
    assert_eq!(exchange(&app, &client, &code, VERIFIER).await.0, StatusCode::OK);
    assert_eq!(exchange(&app, &client, &code, VERIFIER).await.1["error"], "invalid_grant");
    // Expired
    let code = approved_code(&env, &session, &client, &["files.read"]).await;
    for c in env.st.part::<oauth::Memory>().codes.lock().values_mut() {
        c.created_at -= 600;
    }
    assert_eq!(exchange(&app, &client, &code, VERIFIER).await.1["error"], "invalid_grant");
}

#[tokio::test]
async fn registering_is_limited_and_takes_only_safe_redirects() {
    let env = testutil::env().await;
    env.st.system.write().mcp_enabled = true;
    let app = crate::app::routes::router(env.st.clone());
    for bad in ["http://files.example.com/cb", "javascript:alert(1)", "https://example.com/cb#x"] {
        let (status, _, v) = json_post(&app, "/oauth/register", json!({ "redirect_uris": [bad] })).await;
        assert_eq!((status, v["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_redirect_uri")), "{bad}");
    }
    assert_eq!(json_post(&app, "/oauth/register", json!({ "redirect_uris": ["https://agent.example.com/cb"] })).await.0, StatusCode::CREATED);
    // (the bad tries counted too)
    let mut last = StatusCode::CREATED;
    for _ in 0..10 {
        last = json_post(&app, "/oauth/register", json!({ "redirect_uris": [REDIRECT] })).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}
