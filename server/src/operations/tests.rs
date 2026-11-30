use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Map, Value, json};
use tower::ServiceExt;

use super::{describe::*, *};
use crate::{app::routes::router, testutil};

const METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
const SPEC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/openapi.json");

/// The routes of the API as app/routes.rs declares them: "METHOD /path" below `/api`, with the handler's name
fn declared() -> BTreeMap<String, String> {
    // Outside the API (see `router`): monitoring, WebDAV, and MCP with its OAuth sign-in (mcp/)
    const OUTSIDE: [&str; 10] = [
        "/metrics",
        "/",
        "/dav/",
        "/dav/{*path}",
        "/mcp",
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
        "/oauth/register",
        "/oauth/token",
    ];
    let source = include_str!("../app/routes.rs").split("#[cfg(test)]").next().unwrap();
    let mut routes = BTreeMap::new();
    for (start, _) in source.match_indices(".route(") {
        let rest = &source[start + ".route(".len()..];
        let mut depth = 1;
        let end = rest
            .char_indices()
            .find(|(_, c)| {
                depth += i32::from(*c == '(') - i32::from(*c == ')');
                depth == 0
            })
            .expect("a route's parentheses close")
            .0;
        let (path, methods) = rest[..end].split_once(',').expect("a route has a path and its methods");
        let path = path.trim();
        if path == "dav::PREFIX" {
            continue;
        }
        let path = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')).unwrap_or_else(|| panic!("write the path of the route as text: {path}"));
        if OUTSIDE.contains(&path) {
            continue;
        }
        let mut any = false;
        for method in METHODS {
            let call = format!("{}(", method.to_lowercase());
            for (at, _) in methods.match_indices(&call) {
                // `get(`, not the end of another name
                if methods[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let handler: String = methods[at + call.len()..].trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':').collect();
                let handler = handler.trim_start_matches("crate::").to_string();
                assert!(!handler.is_empty(), "name the handler of {method} {path}");
                assert!(routes.insert(format!("{method} {path}"), handler).is_none(), "{method} {path} is declared twice");
                any = true;
            }
        }
        assert!(any, "no method found for the route {path}");
    }
    routes
}

fn key(o: &Operation) -> String {
    format!("{} {}", o.method, o.path)
}

/// A path with something in place of each parameter
fn sample(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').map(|p| if p.starts_with('{') { "1" } else { p }).collect();
    format!("/api{}", parts.join("/"))
}

async fn send(app: &Router, method: &str, uri: &str, token: Option<&str>) -> StatusCode {
    let mut req = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).unwrap())
        .uri(uri)
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from(([10, 0, 0, 1], 5000))));
    if let Some(token) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap().status()
}

async fn token(env: &testutil::TestEnv, app: &Router) -> String {
    let admin = env.admin().await;
    let (_, cookie) = env.sign_in(&admin, "Test").await;
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/app-passwords")
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from(([10, 0, 0, 1], 5000))))
        .body(Body::from(json!({ "name": "Test", "scope": "write", "password": testutil::password() }).to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice::<Value>(&body).unwrap()["token"].as_str().unwrap().to_string()
}

#[test]
fn every_route_is_registered_or_listed_as_not_offered() {
    let declared = declared();
    let registered: BTreeSet<String> = OPERATIONS.iter().map(key).collect();
    let browser: BTreeSet<String> = BROWSER_ONLY.iter().map(|b| format!("{} {}", b.method, b.path)).collect();
    let mut refused: BTreeSet<String> = not_offered::all().map(str::to_string).collect();
    assert_eq!(registered.len(), OPERATIONS.len(), "an operation is registered twice");
    assert_eq!(refused.len(), not_offered::all().count(), "a route is listed twice as not offered");
    assert_eq!(browser.len(), BROWSER_ONLY.len(), "a route is listed twice as browser only");
    let both: Vec<_> = registered.intersection(&refused).chain(registered.intersection(&browser)).chain(refused.intersection(&browser)).collect();
    assert!(both.is_empty(), "registered, listed as not offered or as browser only twice over: {both:?}");
    refused.extend(browser);
    let undecided: Vec<_> = declared.keys().filter(|r| !registered.contains(*r) && !refused.contains(*r)).collect();
    assert!(undecided.is_empty(), "register these routes (operations/list.rs) or list them as not offered (operations/not_offered.rs): {undecided:?}");
    let gone: Vec<_> = registered.union(&refused).filter(|r| !declared.contains_key(*r)).collect();
    assert!(gone.is_empty(), "no such route in app/routes.rs: {gone:?}");
}

#[test]
fn operations_name_the_handlers_of_their_routes() {
    let declared = declared();
    for o in OPERATIONS {
        let name: String = o.handler.name.split_whitespace().collect();
        // `spec` is the registry's own, named from inside this module
        let route = declared[&key(o)].trim_start_matches("operations::");
        assert_eq!(route, name.trim_start_matches("super::"), "{}", o.id);
    }
}

#[test]
fn ids_name_one_operation_each_and_commands_do_not_run_into_each_other() {
    let ids: HashSet<&str> = OPERATIONS.iter().map(|o| o.id).collect();
    assert_eq!(ids.len(), OPERATIONS.len(), "two operations have the same id");
    for o in OPERATIONS {
        // (words as a command line takes them: lower case, digits after the first letter as in s3, and -)
        let word = |w: &str| w.starts_with(|c: char| c.is_ascii_lowercase()) && w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        assert!(o.id.split('.').all(word), "{}", o.id);
        assert!(!o.summary.is_empty() && !o.summary.ends_with('.'), "{}", o.id);
        if o.kind == Kind::Command {
            let group = format!("{}.", o.id);
            let under: Vec<_> = OPERATIONS.iter().filter(|p| p.kind == Kind::Command && p.id.starts_with(&group)).map(|p| p.id).collect();
            assert!(under.is_empty(), "the command {} is also a group of commands: {under:?}", o.id);
        }
        if let Some(preview) = o.preview {
            let preview = OPERATIONS.iter().find(|p| p.id == preview).unwrap_or_else(|| panic!("{}: no operation {preview}", o.id));
            // (a change of the Control panel is told by reading it)
            let reading = if o.permission.admin() { Permission::AdminRead } else { Permission::FilesRead };
            assert_eq!(preview.permission, reading, "a preview changes nothing");
        }
        // Changing the Control panel needs a permission for it, which builds on reading it
        if o.permission.admin() && o.permission != Permission::AdminRead {
            assert_eq!(o.permission.needs(), Some(Permission::AdminRead), "{}", o.id);
            assert_ne!(o.method, "GET", "{}", o.id);
        }
        // What only the browser sends is checked before an approval is kept, and needs a body that has the field
        for field in o.browser_only_fields {
            assert!(!field.reason.is_empty() && !field.reason.ends_with('.'), "{}: {}", o.id, field.field);
            assert!(o.permission.admin(), "{}: fields only the browser sends are for the Control panel", o.id);
        }
        // Reading with GET never needs more than permission to read
        if o.method == "GET" {
            assert!(matches!(o.permission, Permission::Any | Permission::FilesRead | Permission::SharesRead | Permission::AdminRead), "{}", o.id);
        }
        // Reading the Control panel changes nothing: what it covers besides GET only tells what a change would do
        if o.permission == Permission::AdminRead && o.method != "GET" {
            assert!(o.id.ends_with("-preview") || o.id.ends_with(".next-runs"), "{}", o.id);
        }
        // Deleting for good is for a person to agree to; so is sharing, but turning a link off
        if o.permission == Permission::FilesPurge {
            assert_eq!(o.level, Level::Approval, "{}", o.id);
        }
        if o.level == Level::Approval {
            assert!(matches!(o.permission, Permission::FilesPurge | Permission::SharesManage | Permission::AccessManage) || o.permission.admin(), "{}", o.id);
        }
    }
    // What only the browser does is named like a command, but is never one, nor a group of them
    for b in BROWSER_ONLY {
        let word = |w: &str| w.starts_with(|c: char| c.is_ascii_lowercase()) && w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        assert!(b.id.split('.').all(word), "{}", b.id);
        assert!(!b.summary.is_empty() && !b.summary.ends_with('.') && !b.reason.is_empty() && !b.reason.ends_with('.'), "{}", b.id);
        let group = format!("{}.", b.id);
        let clash: Vec<_> =
            OPERATIONS.iter().filter(|o| o.id == b.id || o.id.starts_with(&group) || b.id.starts_with(&format!("{}.", o.id))).map(|o| o.id).collect();
        assert!(clash.is_empty(), "browser only {} runs into {clash:?}", b.id);
        assert!(find(&Method::from_bytes(b.method.as_bytes()).unwrap(), b.path).is_none(), "{}", b.id);
    }
    let names: HashSet<&str> = BROWSER_ONLY.iter().map(|b| b.id).collect();
    assert_eq!(names.len(), BROWSER_ONLY.len(), "two browser-only entries have the same name");
}

/// A field only the browser sends is one of the operation's body, so the rule can't quietly miss it
#[test]
fn fields_only_the_browser_sends_are_fields_of_the_body() {
    let spec = document();
    for o in OPERATIONS.iter().filter(|o| !o.browser_only_fields.is_empty()) {
        let described = &spec["paths"][format!("/api{}", o.path)][o.method.to_lowercase()];
        let schema = described["requestBody"]["content"]["application/json"]["schema"]["$ref"].as_str().unwrap_or_else(|| panic!("{}: no JSON body", o.id));
        let body = spec.pointer(schema.trim_start_matches('#')).unwrap();
        for field in o.browser_only_fields {
            let mut at = body;
            for part in field.field.split('.') {
                // (an open field, such as a storage location's config, isn't described further)
                let Some(fields) = at.get("properties") else { break };
                at = fields.get(part).unwrap_or_else(|| panic!("{}: no field {} in the body", o.id, field.field));
            }
            if let Some(allowed) = field.allowed {
                assert!(serde_json::from_str::<Value>(allowed).is_ok(), "{}: {allowed} isn't JSON", o.id);
            }
        }
    }
}

/// What `declared` reads out of app/routes.rs is what the router really answers: no method is missed
#[tokio::test]
async fn the_routes_read_from_the_source_are_the_routers() {
    let env = testutil::env().await;
    let app = router(env.st.clone());
    let declared = declared();
    let paths: BTreeSet<&str> = declared.keys().map(|k| k.split_once(' ').unwrap().1).collect();
    for path in paths {
        for method in METHODS {
            let has = |m: &str| declared.contains_key(&format!("{m} {path}"));
            let expected = has(method) || (method == "HEAD" && has("GET"));
            let answered = send(&app, method, &sample(path), None).await != StatusCode::METHOD_NOT_ALLOWED;
            assert_eq!(answered, expected, "{method} {path}");
        }
    }
}

#[tokio::test]
async fn tokens_sign_in_on_registered_routes_only() {
    let env = testutil::env().await;
    let app = router(env.st.clone());
    let token = token(&env, &app).await;
    // Without a token and with one answer the same on a route that takes none
    for route in not_offered::all() {
        let (method, path) = route.split_once(' ').unwrap();
        assert!(find(&Method::from_bytes(method.as_bytes()).unwrap(), path).is_none(), "{route}");
        let uri = sample(path);
        let without = send(&app, method, &uri, None).await;
        assert_eq!(send(&app, method, &uri, Some(&token)).await, without, "{route} answers a token differently");
    }
    // What only a person does in the browser: a token is told so
    for b in BROWSER_ONLY {
        let req = Request::builder()
            .method(Method::from_bytes(b.method.as_bytes()).unwrap())
            .uri(sample(b.path))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from(([10, 0, 0, 1], 5000))))
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{}", b.id);
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(body["code"], "browser_only", "{}", b.id);
        assert_eq!(send(&app, b.method, &sample(b.path), None).await, StatusCode::UNAUTHORIZED, "{}", b.id);
    }
    for o in OPERATIONS {
        let uri = sample(o.path);
        // (OPTIONS on uploads asks for no sign-in at all)
        assert_ne!(send(&app, o.method, &uri, Some(&token)).await, StatusCode::UNAUTHORIZED, "{} {}", o.method, o.path);
    }
}

#[tokio::test]
async fn head_is_the_get_operation_and_the_spec_needs_a_sign_in() {
    let env = testutil::env().await;
    let app = router(env.st.clone());
    let token = token(&env, &app).await;
    assert_eq!(find(&Method::HEAD, "/files/{id}/content").unwrap().id, "files.download");
    assert_eq!(find(&Method::HEAD, "/uploads/{id}").unwrap().id, "files.uploads.head");
    assert!(find(&Method::HEAD, "/admin/storage/{id}/download").is_none());
    assert_eq!(send(&app, "HEAD", "/api/drives", Some(&token)).await, StatusCode::OK);

    assert_eq!(send(&app, "GET", "/api/spec", None).await, StatusCode::UNAUTHORIZED);
    let req = Request::builder()
        .uri("/api/spec")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from(([10, 0, 0, 1], 5000))))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "application/json");
    let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let spec: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(spec["info"]["version"], crate::VERSION);
    assert_eq!(spec["paths"]["/api/spec"]["get"]["operationId"], "spec.get");
}

// ───────────── server/openapi.json ─────────────

fn parameter(place: &str, name: &str, required: bool, schema: Value) -> Value {
    json!({ "name": name, "in": place, "required": required, "schema": schema })
}

fn operation(o: &Operation, d: Description) -> Value {
    let names: Vec<&str> = o.path.split('/').filter_map(|p| p.strip_prefix('{')?.strip_suffix('}')).collect();
    assert_eq!(names.len(), d.path.len(), "{}: the handler reads other path parameters than the route has", o.id);
    let mut parameters: Vec<Value> = names.into_iter().zip(d.path).map(|(name, schema)| parameter("path", name, true, schema)).collect();
    parameters.extend(d.query.into_iter().map(|(name, required, schema)| parameter("query", &name, required, schema)));
    parameters.extend(
        o.headers
            .iter()
            .map(|(name, required, what)| json!({ "name": name, "in": "header", "required": required, "description": what, "schema": { "type": "string" } })),
    );

    let mut out = Map::new();
    out.insert("operationId".into(), o.id.into());
    out.insert("summary".into(), o.summary.into());
    if o.kind == Kind::Command {
        out.insert("x-thirtyfile-command".into(), o.id.replace('.', " ").into());
    }
    out.insert("x-thirtyfile-permission".into(), o.permission.name().into());
    out.insert(
        "x-thirtyfile-level".into(),
        match o.level {
            Level::Direct => "direct".into(),
            Level::Approval => "approval".into(),
        },
    );
    out.insert("x-thirtyfile-stability".into(), "beta".into());
    if let Some(preview) = o.preview {
        out.insert("x-thirtyfile-preview".into(), preview.into());
    }
    if !o.browser_only_fields.is_empty() {
        let fields: Vec<Value> = o
            .browser_only_fields
            .iter()
            .map(|f| {
                let mut field = json!({ "field": f.field, "reason": f.reason });
                if let Some(allowed) = f.allowed {
                    field["allowed"] = serde_json::from_str(allowed).expect("checked by fields_only_the_browser_sends_are_fields_of_the_body");
                }
                field
            })
            .collect();
        out.insert("x-thirtyfile-browser-only-fields".into(), fields.into());
    }
    if !parameters.is_empty() {
        out.insert("parameters".into(), parameters.into());
    }
    if o.kind == Kind::Command {
        let cli = o.cli;
        out.insert(
            "x-thirtyfile-arguments".into(),
            json!({
                "positional": cli.positional,
                "items": cli.items,
                "newItem": cli.new_item.map(|(folder, name)| json!({ "folder": folder, "name": name })),
                "destructive": cli.destructive,
            }),
        );
    }
    if let Some(schema) = d.json {
        out.insert("requestBody".into(), json!({ "required": true, "content": { "application/json": { "schema": schema } } }));
    } else if d.raw {
        let kind = o.body_type.unwrap_or("application/octet-stream");
        out.insert("requestBody".into(), json!({ "required": true, "content": { kind: {} } }));
    }
    let done = match d.answer {
        Answer::Json(schema) => ("200", json!({ "description": "Done", "content": { "application/json": { "schema": schema } } })),
        Answer::Nothing => ("204", json!({ "description": "Done" })),
        Answer::Other if o.file => ("200", json!({ "description": "The content of the file", "content": { "application/octet-stream": {} } })),
        Answer::Other => ("2XX", json!({ "description": "Done" })),
    };
    let error = json!({ "$ref": "#/components/responses/Error" });
    out.insert("responses".into(), json!({ done.0: done.1, "default": error }));
    Value::Object(out)
}

/// Points every reference to one of `names` at its schema for requests
fn for_requests(value: &mut Value, names: &BTreeSet<String>) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields.iter_mut() {
                match value.as_str().and_then(|r| r.strip_prefix(SCHEMAS)).filter(|name| key == "$ref" && names.contains(*name)) {
                    Some(name) => *value = format!("{SCHEMAS}{name}Input").into(),
                    None => for_requests(value, names),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| for_requests(v, names)),
        _ => {}
    }
}

fn refers_to(value: &Value, names: &BTreeSet<String>) -> bool {
    match value {
        Value::Object(fields) => fields
            .iter()
            .any(|(key, v)| (key == "$ref" && v.as_str().and_then(|r| r.strip_prefix(SCHEMAS)).is_some_and(|n| names.contains(n))) || refers_to(v, names)),
        Value::Array(items) => items.iter().any(|v| refers_to(v, names)),
        _ => false,
    }
}

fn document() -> Value {
    let mut schemas = Schemas::new();
    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for o in OPERATIONS.iter().filter(|o| o.kind != Kind::Interface) {
        let described = (o.handler.describe)(&mut schemas);
        paths.entry(format!("/api{}", o.path)).or_default().insert(o.method.to_lowercase(), operation(o, described));
    }
    let mut paths = serde_json::to_value(paths).unwrap();

    let mut read: HashMap<String, Value> = schemas.read.take_definitions(true).into_iter().collect();
    let mut components: Map<String, Value> = schemas.answered.take_definitions(true);
    // A type that reads differently than it answers gets a second schema, as does every type that holds one
    let mut differ: BTreeSet<String> = read.iter().filter(|(name, s)| components.get(*name).is_some_and(|a| a != *s)).map(|(n, _)| n.clone()).collect();
    loop {
        let more: Vec<String> =
            read.iter().filter(|(name, s)| components.contains_key(*name) && !differ.contains(*name) && refers_to(s, &differ)).map(|(n, _)| n.clone()).collect();
        if more.is_empty() {
            break;
        }
        differ.extend(more);
    }
    // Only requests point at them
    for path in paths.as_object_mut().unwrap().values_mut() {
        for o in path.as_object_mut().unwrap().values_mut() {
            if let Some(body) = o.get_mut("requestBody") {
                for_requests(body, &differ);
            }
        }
    }
    for (name, mut schema) in read.drain() {
        for_requests(&mut schema, &differ);
        let name = if differ.contains(&name) { format!("{name}Input") } else { name };
        components.entry(name).or_insert(schema);
    }
    components.insert("Error".into(), error_schema());

    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "ThirtyFile API",
            "version": "0.0.0",
            "description": "The operations a token may call: an app password or an API token. An API token needs the operation's x-thirtyfile-permission; one whose x-thirtyfile-level is approval waits for its owner's approval in the browser (202, then GET /api/approvals/{id}). x-thirtyfile-browser-only lists what only a person does in the web interface, which no token can call, and x-thirtyfile-browser-only-fields the fields of an operation a token can't send. Everything marked beta may still change."
        },
        "security": [{ "token": [] }],
        "paths": paths,
        "x-thirtyfile-browser-only": BROWSER_ONLY
            .iter()
            .map(|b| json!({
                "id": b.id,
                "command": b.id.replace('.', " "),
                "method": b.method,
                "path": format!("/api{}", b.path),
                "summary": b.summary,
                "reason": b.reason,
            }))
            .collect::<Vec<_>>(),
        "components": {
            "securitySchemes": { "token": { "type": "http", "scheme": "bearer" } },
            "responses": {
                "Error": { "description": "It failed", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Error" } } } }
            },
            "schemas": components
        }
    })
}

#[test]
fn api_spec_matches_the_committed_one() {
    let now = document();
    if std::env::var_os("THIRTYFILE_UPDATE_SPEC").is_some() {
        std::fs::write(SPEC, format!("{}\n", serde_json::to_string_pretty(&now).unwrap())).unwrap();
        return;
    }
    let committed: Value = serde_json::from_str(include_str!("../../openapi.json")).unwrap();
    assert!(committed == now, "server/openapi.json is out of date: run `THIRTYFILE_UPDATE_SPEC=1 cargo test api_spec` and commit the file");
}

/// What a command line is told to take as arguments is something the operation reads
#[test]
fn command_line_arguments_name_fields_of_their_operation() {
    let spec = document();
    for o in OPERATIONS.iter().filter(|o| o.kind == Kind::Command) {
        let described = &spec["paths"][format!("/api{}", o.path)][o.method.to_lowercase()];
        let mut fields: BTreeSet<&str> =
            described["parameters"].as_array().into_iter().flatten().filter(|p| p["in"] != "header").filter_map(|p| p["name"].as_str()).collect();
        if let Some(schema) = described["requestBody"]["content"]["application/json"]["schema"]["$ref"].as_str() {
            let body = spec.pointer(schema.trim_start_matches('#')).unwrap();
            fields.extend(body["properties"].as_object().into_iter().flatten().map(|(name, _)| name.as_str()));
        }
        let new_item = o.cli.new_item.into_iter().flat_map(|(folder, name)| [folder, name]);
        for name in o.cli.positional.iter().chain(o.cli.items).copied().chain(new_item) {
            assert!(fields.contains(name), "{}: no field {name} among {fields:?}", o.id);
        }
        // A path of a new item names the folder it goes in
        if let Some((folder, _)) = o.cli.new_item {
            assert!(o.cli.items.contains(&folder), "{}: {folder} names an item", o.id);
        }
        // Every part of the path is given as an argument, or the command can't be called
        for part in o.path.split('/').filter_map(|p| p.strip_prefix('{')?.strip_suffix('}')) {
            assert!(o.cli.positional.contains(&part), "{}: {part} of the path isn't an argument", o.id);
        }
    }
}

#[test]
fn every_reference_in_the_spec_leads_somewhere() {
    fn check(value: &Value, spec: &Value) {
        match value {
            Value::Object(fields) => {
                if let Some(r) = fields.get("$ref").and_then(Value::as_str) {
                    assert!(spec.pointer(r.trim_start_matches('#')).is_some(), "nothing at {r}");
                }
                fields.values().for_each(|v| check(v, spec));
            }
            Value::Array(items) => items.iter().for_each(|v| check(v, spec)),
            _ => {}
        }
    }
    let spec = document();
    check(&spec, &spec);
}
