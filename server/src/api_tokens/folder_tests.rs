//! #752: an API token limited to a folder reaches nothing outside it. Every registered operation is run with such a
//! token, on what is inside the folder and on what isn't: nothing outside is ever named in an answer (its ids, its
//! names), and asking for it by id or path is refused. An operation added without cases here fails the test.

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::{
    app::routes::router,
    operations::{Level, OPERATIONS},
    testutil::{self, TestEnv},
};

const ALL: &[&str] = &["files.read", "files.write", "files.trash", "shares.read", "shares.manage", "access.manage"];

struct Answer {
    status: StatusCode,
    text: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }
}

async fn call(app: &Router, token: &str, method: &str, uri: &str, headers: &[(&str, String)], body: Body) -> Answer {
    let mut req = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).unwrap())
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .extension(ConnectInfo::<SocketAddr>("203.0.113.9:5000".parse().unwrap()));
    for (name, value) in headers {
        req = req.header(*name, value);
    }
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    Answer { status, text: String::from_utf8_lossy(&bytes).into_owned() }
}

async fn json_call(app: &Router, token: &str, method: &str, uri: &str, body: Option<Value>) -> Answer {
    match body {
        Some(b) => call(app, token, method, uri, &[("content-type", "application/json".into())], Body::from(b.to_string())).await,
        None => call(app, token, method, uri, &[], Body::empty()).await,
    }
}

async fn make_token(env: &TestEnv, user: &User, folder: Option<&str>) -> String {
    let body = json!({ "name": "Agent", "permissions": ALL, "password": testutil::password(), "folder_id": folder });
    let addr = ConnectInfo::<SocketAddr>("203.0.113.9:5000".parse().unwrap());
    let Json(v) = create(State(env.st.clone()), user.clone(), addr, HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.unwrap();
    v["token"].as_str().unwrap().to_string()
}

fn metadata(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k} {}", STANDARD.encode(v))).collect::<Vec<_>>().join(",")
}

/// A ZIP file with one entry
async fn zip_of(name: &str, content: &[u8]) -> Vec<u8> {
    let mut zip = crate::zip::ZipWriter::deflating(Vec::new()).raw_names();
    zip.add_file(name, content, content.len() as u64, 1_700_000_000).await.unwrap();
    zip.finish().await.unwrap()
}

/// What is set up: the folder the token is limited to and what is in it, and much outside it
struct World {
    app: Router,
    /// The token limited to `folder`
    token: String,
    /// Another, for the operation that stops the token it signs in with
    spare: String,
    /// Everything outside the folder that must never be named: ids and names
    secrets: Vec<String>,
    folder: String,
    sub: String,
    file: String,
    zip: String,
    zip_version: String,
    trashed: String,
    tag: i64,
    smart: i64,
    // Outside
    root: String,
    out_folder: String,
    out_file: String,
    out_version: String,
    out_zip: String,
    out_trashed: String,
    shared: String,
    upload: String,
    job: String,
    approval: String,
    link: String,
    out_share: String,
    in_share: String,
    out_grant: i64,
    in_grant: i64,
    ben: i64,
}

async fn world(env: &TestEnv) -> World {
    let app = router(env.st.clone());
    let amy = env.user("amy", true).await;
    let ben = env.user("ben", true).await;
    let full = make_token(env, &amy, None).await;
    let root = amy.root().to_string();
    let ok = |a: Answer| {
        assert!(a.status.is_success(), "setup: {} {}", a.status, a.text);
        a.json()
    };
    let folder_in = |parent: &str, name: &str| json!({ "parent_id": parent, "name": name });
    let parent = ok(json_call(&app, &full, "POST", "/api/folders", Some(folder_in(&root, "OUT-parent"))).await)["id"].as_str().unwrap().to_string();
    let folder = ok(json_call(&app, &full, "POST", "/api/folders", Some(folder_in(&parent, "Agent work"))).await)["id"].as_str().unwrap().to_string();
    let sub = ok(json_call(&app, &full, "POST", "/api/folders", Some(folder_in(&folder, "in-sub"))).await)["id"].as_str().unwrap().to_string();
    let out_folder = ok(json_call(&app, &full, "POST", "/api/folders", Some(folder_in(&root, "OUT-folder"))).await)["id"].as_str().unwrap().to_string();
    let file = env.upload(&amy, &folder, "in-file.txt", b"inside").await;
    let out_file = env.upload(&amy, &out_folder, "OUT-file.txt", b"outside").await;
    let out_root_file = env.upload(&amy, &root, "OUT-top.txt", b"top").await;
    // An earlier version of the outside file
    let put = call(&app, &full, "PUT", &format!("/api/files/{out_file}/content"), &[], Body::from("outside, again")).await;
    ok(put);
    let versions = ok(json_call(&app, &full, "GET", &format!("/api/files/{out_file}/versions"), None).await);
    let out_version = versions["items"].get(0).or_else(|| versions.get(0)).and_then(|v| v["id"].as_str()).expect("a version").to_string();
    let zip_bytes: &'static [u8] = Box::leak(zip_of("in-entry.txt", b"zipped").await.into_boxed_slice());
    let zip = env.upload(&amy, &folder, "in-archive.zip", zip_bytes).await;
    let zip_version =
        ok(json_call(&app, &full, "GET", &format!("/api/archive/{zip}/entries"), None).await)["version"].as_str().expect("a version of the list").to_string();
    let out_zip_bytes: &'static [u8] = Box::leak(zip_of("OUT-entry.txt", b"zipped").await.into_boxed_slice());
    let out_zip = env.upload(&amy, &out_folder, "OUT-archive.zip", out_zip_bytes).await;
    // In the trash, inside and outside
    let trashed = env.upload(&amy, &folder, "in-trashed.txt", b"x").await;
    let out_trashed = env.upload(&amy, &out_folder, "OUT-trashed.txt", b"x").await;
    for id in [&trashed, &out_trashed] {
        ok(json_call(&app, &full, "POST", "/api/nodes/trash", Some(json!({ "ids": [id] }))).await);
    }
    // Favorites, a tag on both sides, and a smart folder that finds both
    ok(json_call(&app, &full, "POST", "/api/nodes/favorite", Some(json!({ "ids": [&file, &out_file], "favorite": true }))).await);
    let tag = ok(json_call(&app, &full, "POST", "/api/tags", Some(json!({ "name": "Review", "color": "blue" }))).await)["id"].as_i64().unwrap();
    ok(json_call(&app, &full, "POST", "/api/nodes/tags", Some(json!({ "ids": [&file, &out_file, &out_folder], "add": [tag] }))).await);
    let smart = ok(json_call(&app, &full, "POST", "/api/smart-folders", Some(json!({ "name": "Texts", "query": { "ext": "txt" } }))).await)["id"].as_i64().unwrap();
    // Shared with amy from someone else's space
    let shared = env.folder(&ben, ben.root(), "BEN-shared").await;
    env.upload(&ben, &shared, "BEN-file.txt", b"ben").await;
    env.grant(&shared, &amy, "editor").await;
    // An upload into the folder outside, not finished
    let upload = {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/uploads")
                    .header(header::AUTHORIZATION, format!("Bearer {full}"))
                    .header("tus-resumable", "1.0.0")
                    .header("upload-length", "5")
                    .header("upload-metadata", metadata(&[("filename", "OUT-upload2.txt"), ("parentId", &out_folder)]))
                    .extension(ConnectInfo::<SocketAddr>("203.0.113.9:5000".parse().unwrap()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        res.headers()[header::LOCATION].to_str().unwrap().rsplit('/').next().unwrap().to_string()
    };
    // A long task of the account, and an address that downloads what is outside
    let job = crate::jobs::start(&env.st, &amy, "copy", crate::jobs::Limit::Changes).unwrap().id;
    let link = ok(json_call(&app, &full, "POST", "/api/download", Some(json!({ "ids": [&out_file] }))).await)["url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();

    // An approval another token of the account waits for (approvals.rs)
    let purge = {
        let body = json!({ "name": "Purge", "permissions": ["files.read", "files.write", "files.trash", "files.purge"], "password": testutil::password() });
        let addr = ConnectInfo::<SocketAddr>("203.0.113.9:5000".parse().unwrap());
        let Json(v) = create(State(env.st.clone()), amy.clone(), addr, HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.unwrap();
        v["token"].as_str().unwrap().to_string()
    };
    let asked = json_call(&app, &purge, "POST", "/api/trash/delete", Some(json!({ "ids": [&out_trashed] }))).await;
    assert_eq!(asked.status, StatusCode::ACCEPTED, "{}", asked.text);
    let approval = asked.json()["approval"]["id"].as_str().unwrap().to_string();
    // Share links and access, inside and outside (#756)
    let share_of = |node: String| {
        let (st, amy) = (env.st.clone(), amy.clone());
        async move {
            let Json(info) = crate::shares::create(State(st), amy, Json(serde_json::from_value(json!({ "node_id": node })).unwrap())).await.unwrap();
            serde_json::to_value(&info).unwrap()["id"].as_str().unwrap().to_string()
        }
    };
    let out_share = share_of(out_file.clone()).await;
    let in_share = share_of(file.clone()).await;
    let grant_on = |node: String| {
        let (st, amy, ben_id) = (env.st.clone(), amy.clone(), ben.id);
        async move {
            let req = json!({ "principal_type": "user", "principal_id": ben_id, "role": "viewer" });
            let _ = crate::drives::grant(State(st.clone()), amy, axum::extract::Path(node.clone()), Json(serde_json::from_value(req).unwrap())).await.unwrap();
            let (id,): (i64,) =
                sqlx::query_as("SELECT id FROM grants WHERE node_id = ? AND principal_id = ?").bind(&node).bind(ben_id).fetch_one(&st.db).await.unwrap();
            id
        }
    };
    let out_grant = grant_on(out_folder.clone()).await;
    let in_grant = grant_on(sub.clone()).await;
    let token = make_token(env, &amy, Some(&folder)).await;
    let spare = make_token(env, &amy, Some(&folder)).await;
    let secrets = vec![
        root.clone(),
        parent,
        out_folder.clone(),
        out_file.clone(),
        out_root_file,
        out_version.clone(),
        out_zip.clone(),
        out_trashed.clone(),
        shared.clone(),
        upload.clone(),
        job.clone(),
        approval.clone(),
        out_share.clone(),
        "OUT-".into(),
        "BEN-".into(),
    ];
    World {
        app,
        token,
        spare,
        secrets,
        folder,
        sub,
        file,
        zip,
        zip_version,
        trashed,
        tag,
        smart,
        root,
        out_folder,
        out_file,
        out_version,
        out_zip,
        out_trashed,
        shared,
        upload,
        job,
        approval,
        link,
        out_share,
        in_share,
        out_grant,
        in_grant,
        ben: ben.id,
    }
}

/// What a case expects
#[derive(Debug, Clone, Copy, PartialEq)]
enum Expect {
    /// Done: what is inside the folder
    Done,
    /// Refused: what is outside it, or what changes the whole account
    Refused,
    /// Answered either way, as for anyone asking about what they can't see (checked afterwards: nothing changed)
    Quiet,
}
use Expect::{Done, Quiet, Refused};

struct Case {
    method: &'static str,
    uri: String,
    headers: Vec<(&'static str, String)>,
    body: Option<Vec<u8>>,
    json: bool,
    expect: Expect,
}

fn get(uri: String, expect: Expect) -> Case {
    Case { method: "GET", uri, headers: Vec::new(), body: None, json: false, expect }
}

fn with(method: &'static str, uri: String, body: Value, expect: Expect) -> Case {
    Case { method, uri, headers: Vec::new(), body: Some(body.to_string().into_bytes()), json: true, expect }
}

fn raw(method: &'static str, uri: String, headers: Vec<(&'static str, String)>, body: &[u8], expect: Expect) -> Case {
    Case { method, uri, headers, body: Some(body.to_vec()), json: false, expect }
}

/// The cases of an operation; None for an operation nobody wrote cases for
fn cases(w: &World, id: &str) -> Option<Vec<Case>> {
    let (f, i, o, of, r) = (&w.folder, &w.file, &w.out_file, &w.out_folder, &w.root);
    let tus = |parent: &str, name: &str| {
        vec![("tus-resumable", "1.0.0".to_string()), ("upload-length", "2".into()), ("upload-metadata", metadata(&[("filename", name), ("parentId", parent)]))]
    };
    let patch = vec![("tus-resumable", "1.0.0".to_string()), ("upload-offset", "0".into()), ("content-type", "application/offset+octet-stream".into())];
    Some(match id {
        "spec.get" => vec![get("/api/spec".into(), Done)],
        "auth.me" => vec![get("/api/auth/me".into(), Done)],
        "auth.token.revoke" => vec![Case { method: "DELETE", uri: "/api/auth/token".into(), headers: Vec::new(), body: None, json: false, expect: Done }],
        "jobs.get" => vec![get(format!("/api/jobs/{}", w.job), Refused)],
        "approvals.get" => vec![get(format!("/api/approvals/{}", w.approval), Refused)],
        "spaces.list" => vec![get("/api/drives".into(), Done)],
        "files.get" => vec![
            get(format!("/api/nodes/{i}"), Done),
            get(format!("/api/nodes/{f}"), Done),
            get(format!("/api/nodes/{o}"), Refused),
            get(format!("/api/nodes/{r}"), Refused),
            get("/api/nodes/root".into(), Refused),
            get(format!("/api/nodes/{}", w.shared), Refused),
        ],
        "files.list" => {
            vec![get(format!("/api/nodes/{f}/children"), Done), get(format!("/api/nodes/{of}/children"), Refused), get(format!("/api/nodes/{r}/children"), Refused)]
        }
        "files.shortcuts" => vec![get(format!("/api/nodes/{f}/shortcuts"), Done), get(format!("/api/nodes/{r}/shortcuts"), Refused)],
        "files.find" => vec![
            with("POST", "/api/nodes/find".into(), json!({ "path": "/My files/OUT-parent/Agent work/in-file.txt" }), Done),
            with("POST", "/api/nodes/find".into(), json!({ "from": f, "path": "in-file.txt" }), Done),
            with("POST", "/api/nodes/find".into(), json!({ "from": f, "path": "../OUT-top.txt" }), Refused),
            with("POST", "/api/nodes/find".into(), json!({ "from": of, "path": "OUT-file.txt" }), Refused),
            with("POST", "/api/nodes/find".into(), json!({ "from": r, "path": "OUT-top.txt" }), Refused),
            with("POST", "/api/nodes/find".into(), json!({ "path": "/My files/OUT-folder" }), Refused),
            with("POST", "/api/nodes/find".into(), json!({ "path": "/My files" }), Refused),
            with("POST", "/api/nodes/find".into(), json!({ "path": "/" }), Refused),
            with("POST", "/api/nodes/find".into(), json!({ "path": "/Shared with me" }), Refused),
        ],
        "files.search" => vec![
            get("/api/search?q=file".into(), Done),
            get("/api/search?q=OUT".into(), Done),
            get("/api/search?q=txt&limit=2".into(), Done),
            get(format!("/api/search?q=file&in={of}"), Refused),
        ],
        "files.recent.list" => vec![get("/api/recent".into(), Done)],
        "files.favorites.list" => vec![get("/api/favorites".into(), Done)],
        "files.favorites.update" => {
            vec![
                with("POST", "/api/nodes/favorite".into(), json!({ "ids": [i], "favorite": true }), Done),
                with("POST", "/api/nodes/favorite".into(), json!({ "ids": [o], "favorite": false }), Refused),
            ]
        }
        "files.shared.list" => vec![get("/api/shared-with-me".into(), Done)],
        "files.usage" => {
            vec![with("POST", "/api/nodes/contents".into(), json!({ "ids": [f] }), Done), with("POST", "/api/nodes/contents".into(), json!({ "ids": [r] }), Refused)]
        }
        "files.folders.create" => vec![
            with("POST", "/api/folders".into(), json!({ "parent_id": f, "name": "made" }), Done),
            with("POST", "/api/folders".into(), json!({ "parent_id": of, "name": "made" }), Refused),
            with("POST", "/api/folders".into(), json!({ "parent_id": r, "name": "made" }), Refused),
        ],
        "files.rename" => vec![
            with("PATCH", format!("/api/nodes/{}", w.sub), json!({ "name": "in-sub2" }), Done),
            with("PATCH", format!("/api/nodes/{o}"), json!({ "name": "x.txt" }), Refused),
            with("PATCH", format!("/api/nodes/{f}"), json!({ "name": "Renamed" }), Refused),
        ],
        "files.rename-many" => vec![with("POST", "/api/nodes/rename".into(), json!({ "items": [{ "id": o, "name": "x.txt" }] }), Refused)],
        "files.move" => vec![
            with("POST", "/api/nodes/move".into(), json!({ "ids": [o], "dest_id": f }), Refused),
            with("POST", "/api/nodes/move".into(), json!({ "ids": [i], "dest_id": of }), Refused),
            with("POST", "/api/nodes/move".into(), json!({ "ids": [f], "dest_id": w.sub }), Refused),
        ],
        "files.copy" => vec![
            with("POST", "/api/nodes/copy".into(), json!({ "ids": [i], "dest_id": w.sub }), Done),
            with("POST", "/api/nodes/copy".into(), json!({ "ids": [o], "dest_id": f }), Refused),
            with("POST", "/api/nodes/copy".into(), json!({ "ids": [i], "dest_id": of }), Refused),
        ],
        "files.conflicts" => vec![
            with("POST", "/api/nodes/conflicts".into(), json!({ "dest_id": f, "names": ["in-file.txt"] }), Done),
            with("POST", "/api/nodes/conflicts".into(), json!({ "dest_id": of, "names": ["OUT-file.txt"] }), Refused),
            with("POST", "/api/nodes/conflicts".into(), json!({ "dest_id": f, "ids": [o] }), Refused),
        ],
        "files.download" => vec![get(format!("/api/files/{i}/content"), Done), get(format!("/api/files/{o}/content"), Refused)],
        "files.content.named" => vec![get(format!("/api/files/{i}/content/in-file.txt"), Done), get(format!("/api/files/{o}/content/x.txt"), Refused)],
        "files.content.update" => {
            vec![raw("PUT", format!("/api/files/{i}/content"), Vec::new(), b"new", Done), raw("PUT", format!("/api/files/{o}/content"), Vec::new(), b"new", Refused)]
        }
        "files.text.get" => vec![get(format!("/api/files/{o}/text"), Refused)],
        "files.thumbnail.get" => vec![get(format!("/api/files/{o}/thumbnail"), Refused)],
        "files.thumbnail.update" => vec![raw("PUT", format!("/api/files/{o}/thumbnail"), vec![("content-type", "image/webp".into())], b"RIFF", Refused)],
        "files.upload" => vec![
            raw("POST", "/api/uploads".into(), tus(f, "uploaded.txt"), b"", Done),
            raw("POST", "/api/uploads".into(), tus(of, "uploaded.txt"), b"", Refused),
            raw("POST", "/api/uploads".into(), tus(r, "uploaded.txt"), b"", Refused),
        ],
        "files.uploads.options" => vec![Case { method: "OPTIONS", uri: "/api/uploads".into(), headers: Vec::new(), body: None, json: false, expect: Done }],
        "files.uploads.head" => vec![Case {
            method: "HEAD",
            uri: format!("/api/uploads/{}", w.upload),
            headers: vec![("tus-resumable", "1.0.0".into())],
            body: None,
            json: false,
            expect: Refused,
        }],
        "files.uploads.append" => vec![raw("PATCH", format!("/api/uploads/{}", w.upload), patch, b"hello", Refused)],
        "files.uploads.delete" => vec![Case {
            method: "DELETE",
            uri: format!("/api/uploads/{}", w.upload),
            headers: vec![("tus-resumable", "1.0.0".into())],
            body: None,
            json: false,
            expect: Refused,
        }],
        "files.downloads.get" => {
            vec![get(format!("/api/download?ids={i}"), Done), get(format!("/api/download?ids={o}"), Refused), get(format!("/api/download?ids={r}"), Refused)]
        }
        "files.downloads.create" => {
            vec![with("POST", "/api/download".into(), json!({ "ids": [i] }), Done), with("POST", "/api/download".into(), json!({ "ids": [o] }), Refused)]
        }
        "files.downloads.follow" => vec![get(format!("/api/download/{}", w.link), Refused)],
        "files.versions.list" => vec![get(format!("/api/files/{i}/versions"), Done), get(format!("/api/files/{o}/versions"), Refused)],
        "files.versions.download" => vec![get(format!("/api/files/{o}/versions/{}/content", w.out_version), Refused)],
        "files.versions.restore" => vec![with("POST", format!("/api/files/{o}/versions/{}/restore", w.out_version), json!({}), Refused)],
        "files.archive.create" => vec![
            with("POST", "/api/archive/compress".into(), json!({ "ids": [o], "parent_id": f }), Refused),
            with("POST", "/api/archive/compress".into(), json!({ "ids": [i], "parent_id": of }), Refused),
        ],
        "files.archive.extract" => vec![with("POST", "/api/archive/extract".into(), json!({ "id": w.out_zip }), Refused)],
        "files.archive.list" => vec![get(format!("/api/archive/{}/entries", w.zip), Done), get(format!("/api/archive/{}/entries", w.out_zip), Refused)],
        "files.archive.download" => {
            vec![
                get(format!("/api/archive/{}/entries/0?v={}", w.zip, w.zip_version), Done),
                get(format!("/api/archive/{}/entries/0?v={}", w.out_zip, w.zip_version), Refused),
            ]
        }
        "files.pdf.update" => vec![with("POST", "/api/pdf/pages".into(), json!({ "id": o, "save": "new", "pages": [] }), Refused)],
        "files.pdf.split" => vec![with("POST", "/api/pdf/split".into(), json!({ "id": o }), Refused)],
        "files.pdf.combine" => vec![with("POST", "/api/pdf/combine".into(), json!({ "ids": [o, i] }), Refused)],
        "files.trash" => {
            vec![with("POST", "/api/nodes/trash".into(), json!({ "ids": [o] }), Refused), with("POST", "/api/nodes/trash".into(), json!({ "ids": [f] }), Refused)]
        }
        "trash.list" => vec![get("/api/trash".into(), Done), get("/api/trash?mine=true".into(), Done)],
        "trash.restore" => {
            vec![
                with("POST", "/api/trash/restore".into(), json!({ "ids": [w.out_trashed] }), Refused),
                with("POST", "/api/trash/restore".into(), json!({ "ids": [w.trashed] }), Done),
            ]
        }
        "trash.delete" => vec![with("POST", "/api/trash/delete".into(), json!({ "ids": [w.out_trashed] }), Refused)],
        "trash.empty-preview" => vec![get("/api/trash/empty".into(), Refused)],
        "trash.empty" => vec![with("POST", "/api/trash/empty".into(), json!({}), Refused)],
        "tags.list" => vec![get("/api/tags".into(), Done)],
        "tags.create" => vec![with("POST", "/api/tags".into(), json!({ "name": "New" }), Refused)],
        "tags.update" => vec![with("PATCH", format!("/api/tags/{}", w.tag), json!({ "name": "Other" }), Refused)],
        "tags.delete" => vec![Case { method: "DELETE", uri: format!("/api/tags/{}", w.tag), headers: Vec::new(), body: None, json: false, expect: Refused }],
        "tags.items.list" => vec![get(format!("/api/tags/{}/items", w.tag), Done)],
        "files.tags.update" => vec![
            with("POST", "/api/nodes/tags".into(), json!({ "ids": [i], "add": [w.tag] }), Done),
            with("POST", "/api/nodes/tags".into(), json!({ "ids": [o], "remove": [w.tag] }), Refused),
        ],
        "smart-folders.list" => vec![get("/api/smart-folders".into(), Done)],
        "smart-folders.create" => vec![with("POST", "/api/smart-folders".into(), json!({ "name": "New", "query": { "ext": "txt" } }), Refused)],
        "smart-folders.get" => vec![get(format!("/api/smart-folders/{}", w.smart), Done)],
        "smart-folders.update" => vec![with("PATCH", format!("/api/smart-folders/{}", w.smart), json!({ "name": "Other" }), Refused)],
        "smart-folders.delete" => {
            vec![Case { method: "DELETE", uri: format!("/api/smart-folders/{}", w.smart), headers: Vec::new(), body: None, json: false, expect: Refused }]
        }
        "smart-folders.items.list" => vec![get(format!("/api/smart-folders/{}/items", w.smart), Done)],
        "smart-folders.position" => {
            vec![get(format!("/api/smart-folders/{}/position?item={o}", w.smart), Quiet), get(format!("/api/smart-folders/{}/position?item={i}", w.smart), Done)]
        }
        "smart-folders.select" => vec![with("POST", format!("/api/smart-folders/{}/select", w.smart), json!({}), Done)],
        // Sharing (#756): approval operations answer 202 when they would run, and are refused outside the folder
        "shares.list" => vec![
            get("/api/shares".into(), Refused),
            get(format!("/api/shares?node_id={i}"), Done),
            get(format!("/api/shares?node_id={o}"), Refused),
            get("/api/shares?scope=managed".into(), Refused),
        ],
        "shares.create" => {
            vec![with("POST", "/api/shares".into(), json!({ "node_id": i }), Done), with("POST", "/api/shares".into(), json!({ "node_id": o }), Refused)]
        }
        "shares.update" => vec![
            with("PATCH", format!("/api/shares/{}", w.in_share), json!({ "allow_download": false }), Done),
            with("PATCH", format!("/api/shares/{}", w.out_share), json!({ "allow_download": false }), Refused),
        ],
        "shares.delete" => {
            vec![Case { method: "DELETE", uri: format!("/api/shares/{}", w.out_share), headers: Vec::new(), body: None, json: false, expect: Refused }]
        }
        "shares.access-log.list" => vec![get("/api/share-access".into(), Refused)],
        "access.list" => {
            vec![get(format!("/api/nodes/{i}/access"), Done), get(format!("/api/nodes/{o}/access"), Refused), get(format!("/api/nodes/{r}/access"), Refused)]
        }
        "access.create" => vec![
            with("POST", format!("/api/nodes/{i}/access"), json!({ "principal_type": "user", "principal_id": w.ben, "role": "viewer" }), Done),
            with("POST", format!("/api/nodes/{of}/access"), json!({ "principal_type": "user", "principal_id": w.ben, "role": "viewer" }), Refused),
        ],
        "access.delete" => vec![
            Case { method: "DELETE", uri: format!("/api/grants/{}", w.in_grant), headers: Vec::new(), body: None, json: false, expect: Done },
            Case { method: "DELETE", uri: format!("/api/grants/{}", w.out_grant), headers: Vec::new(), body: None, json: false, expect: Refused },
        ],
        "access.restriction.get" => vec![get(format!("/api/nodes/{}/restriction", w.sub), Done), get(format!("/api/nodes/{of}/restriction"), Refused)],
        "access.restriction.update" => vec![
            with("POST", format!("/api/nodes/{}/restriction", w.sub), json!({ "restricted": true }), Done),
            with("POST", format!("/api/nodes/{of}/restriction"), json!({ "restricted": true }), Refused),
        ],
        "directory.list" => vec![get("/api/directory?q=be".into(), Done)],
        "activity.list" => vec![get("/api/activity".into(), Refused)],
        "activity.export" => vec![get("/api/activity/export".into(), Refused)],
        "buckets.options.get" => vec![get("/api/s3/options".into(), Done)],
        "buckets.list" => vec![get("/api/s3/buckets".into(), Refused)],
        "buckets.update" => vec![with("PATCH", "/api/s3/buckets/x".into(), json!({ "enabled": false }), Refused)],
        "buckets.delete" => vec![Case { method: "DELETE", uri: "/api/s3/buckets/x".into(), headers: Vec::new(), body: None, json: false, expect: Refused }],
        "buckets.keys.revoke" => vec![with("PATCH", "/api/s3/buckets/x/keys/y".into(), json!({ "enabled": false }), Refused)],
        "buckets.keys.delete" => {
            vec![Case { method: "DELETE", uri: "/api/s3/buckets/x/keys/y".into(), headers: Vec::new(), body: None, json: false, expect: Refused }]
        }
        "ftp-folders.options.get" => vec![get("/api/ftp/options".into(), Done)],
        "ftp-folders.list" => vec![get("/api/ftp/folders".into(), Refused)],
        "ftp-folders.update" => vec![with("PATCH", "/api/ftp/folders/x".into(), json!({}), Refused)],
        "ftp-folders.delete" => vec![with("DELETE", "/api/ftp/folders/x".into(), json!({}), Refused)],
        "files.position" => vec![
            get(format!("/api/nodes/{of}/position?item={o}"), Refused),
            get(format!("/api/nodes/{r}/position?item={of}"), Refused),
            get(format!("/api/nodes/{f}/position?item={i}"), Done),
        ],
        "files.select" => vec![with("POST", format!("/api/nodes/{of}/select"), json!({}), Refused), with("POST", format!("/api/nodes/{f}/select"), json!({}), Done)],
        // Reading the Control panel (#757): never with a token limited to a folder, which can't hold admin.read either
        "settings.get"
        | "settings.email.get"
        | "settings.sso.get"
        | "settings.directory.get"
        | "settings.monitoring.get"
        | "settings.sftp.get"
        | "settings.s3.get"
        | "settings.ftp.get"
        | "dashboard.get"
        | "usage.get"
        | "usage.history.list"
        | "users.list"
        | "users.update-preview"
        | "users.sessions.list"
        | "groups.list"
        | "spaces.all.list"
        | "access-review.get"
        | "holds.list"
        | "holds.items.list"
        | "content-search.get"
        | "alerts.get"
        | "webhooks.list"
        | "logs.sign-ins.list"
        | "logs.sign-ins.export"
        | "logs.errors.list"
        | "logs.errors.export"
        | "logs.settings.get"
        | "logs.archive.download"
        | "storage.list"
        | "storage.spaces.list"
        | "storage.objects.list"
        | "storage.unused.get"
        | "moves.list"
        | "backups.list"
        | "backups.copies.create-preview"
        | "backups.policies.next-runs"
        | "backups.snapshots.browse"
        | "backups.snapshots.restore-preview"
        | "backups.database.get"
        | "backups.database.list"
        | "replicas.list"
        | "replicas.promote-preview" => vec![control_panel(id)],
        _ => return None,
    })
}

/// A request of an operation of the Control panel, with something in place of each parameter
fn control_panel(id: &str) -> Case {
    let o = OPERATIONS.iter().find(|o| o.id == id).expect("an operation");
    let parts: Vec<&str> = o.path.split('/').map(|p| if p.starts_with('{') { "x" } else { p }).collect();
    let uri = format!("/api{}", parts.join("/"));
    if o.method == "GET" { get(uri, Refused) } else { with(o.method, uri, json!({}), Refused) }
}

#[tokio::test]
async fn a_token_limited_to_a_folder_reaches_nothing_outside_it() {
    let env = testutil::env().await;
    let w = world(&env).await;
    let mut problems = Vec::new();
    for op in OPERATIONS {
        let Some(cases) = cases(&w, op.id) else {
            problems.push(format!("{}: no cases (add them in api_tokens/folder_tests.rs)", op.id));
            continue;
        };
        for case in cases {
            let mut headers = case.headers.clone();
            if case.json {
                headers.push(("content-type", "application/json".into()));
            }
            let body = case.body.clone().map(Body::from).unwrap_or_else(Body::empty);
            let token = if op.id == "auth.token.revoke" { &w.spare } else { &w.token };
            let answer = call(&w.app, token, case.method, &case.uri, &headers, body).await;
            let line = format!("{} {} {}", op.id, case.method, case.uri);
            for secret in &w.secrets {
                if answer.text.contains(secret.as_str()) {
                    problems.push(format!("{line}: names {secret} outside the folder: {}", answer.text.chars().take(300).collect::<String>()));
                }
            }
            let refused = matches!(answer.status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN);
            // (what waits for an approval is done as far as the token goes: kept, answered 202)
            let expected = match case.expect {
                Done if op.level == Level::Approval => answer.status == StatusCode::ACCEPTED,
                Done => answer.status.is_success(),
                Refused => refused,
                Quiet => true,
            };
            if !expected {
                problems.push(format!("{line}: expected {:?}, got {} {}", case.expect, answer.status, answer.text.chars().take(300).collect::<String>()));
            }
        }
    }
    assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    // Nothing outside changed: still in the trash, and still where it was with its name
    let mut conn = env.st.db.acquire().await.unwrap();
    let trashed = crate::tree::get_node(&mut conn, &w.out_trashed).await.unwrap().unwrap();
    assert!(trashed.trashed_at.is_some());
    let out = crate::tree::get_node(&mut conn, &w.out_file).await.unwrap().unwrap();
    assert_eq!((out.name.as_str(), out.parent_id.as_deref(), out.trashed_at), ("OUT-file.txt", Some(w.out_folder.as_str()), None));
}

#[tokio::test]
async fn the_folder_is_named_where_the_token_starts_and_the_token_follows_it_and_stops_with_it() {
    let env = testutil::env().await;
    let w = world(&env).await;
    let me = json_call(&w.app, &w.token, "GET", "/api/auth/me", None).await.json();
    assert_eq!(me["token_folder"]["id"], w.folder.as_str());
    assert_eq!(me["token_folder"]["name"], "Agent work");
    assert!(me["root_id"].is_null(), "{me}");
    let amy = {
        let mut conn = env.st.db.acquire().await.unwrap();
        let (id,): (i64,) = sqlx::query_as("SELECT id FROM users WHERE username = 'amy'").fetch_one(&mut *conn).await.unwrap();
        crate::auth::user_by_id(&env.st, &mut conn, id).await.unwrap().unwrap()
    };
    let full = make_token(&env, &amy, None).await;
    // Moved and renamed by the person: the token follows it
    json_call(&w.app, &full, "POST", "/api/nodes/move", Some(json!({ "ids": [&w.folder], "dest_id": &w.out_folder }))).await;
    json_call(&w.app, &full, "PATCH", &format!("/api/nodes/{}", w.folder), Some(json!({ "name": "Renamed" }))).await;
    let listed = json_call(&w.app, &w.token, "GET", &format!("/api/nodes/{}/children", w.folder), None).await;
    assert!(listed.status.is_success(), "{}", listed.text);
    assert!(
        json_call(&w.app, &w.token, "GET", &format!("/api/nodes/{}", w.out_folder), None).await.status == StatusCode::NOT_FOUND,
        "its new parent stays out of reach"
    );
    // The token list says where it is
    let Json(tokens) = list(State(env.st.clone()), amy.clone()).await.unwrap();
    let limited = serde_json::to_value(&tokens).unwrap();
    let limited = limited.as_array().unwrap().iter().find(|t| t["folder_id"] == w.folder.as_str()).unwrap().clone();
    assert_eq!(limited["folder_path"], json!(["My files", "OUT-folder", "Renamed"]));
    // In the trash, it stops; back, it works again
    json_call(&w.app, &full, "POST", "/api/nodes/trash", Some(json!({ "ids": [&w.folder] }))).await;
    let stopped = json_call(&w.app, &w.token, "GET", "/api/auth/me", None).await;
    assert_eq!((stopped.status, stopped.json()["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("token_folder_gone")), "{}", stopped.text);
    json_call(&w.app, &full, "POST", "/api/trash/restore", Some(json!({ "ids": [&w.folder] }))).await;
    assert!(json_call(&w.app, &w.token, "GET", "/api/auth/me", None).await.status.is_success());
    // A folder the account can't open can't be chosen
    let ben = env.user("ben2", true).await;
    let addr = ConnectInfo::<SocketAddr>("203.0.113.9:5000".parse().unwrap());
    let body = json!({ "name": "Agent", "permissions": ALL, "password": testutil::password(), "folder_id": w.folder });
    assert!(create(State(env.st.clone()), ben, addr, HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.is_err());
    let body = json!({ "name": "Agent", "permissions": ALL, "password": testutil::password(), "folder_id": w.file });
    assert!(create(State(env.st.clone()), amy, addr, HeaderMap::new(), Json(serde_json::from_value(body).unwrap())).await.is_err(), "a file isn't a folder");
}
