//! `tfile` against a real server: built beside it (`cargo build` in server/), or the program `THIRTYFILE_BIN` names.

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

struct Server {
    process: Child,
    folder: PathBuf,
    address: String,
    password: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn program() -> PathBuf {
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../server/target/debug").join(format!("thirtyfile{}", std::env::consts::EXE_SUFFIX));
    let program = std::env::var_os("THIRTYFILE_BIN").map(PathBuf::from).unwrap_or(built);
    assert!(program.is_file(), "no server at {}: run `cargo build` in server/, or set THIRTYFILE_BIN", program.display());
    program
}

async fn start() -> Server {
    start_with(false).await
}

/// In single-user mode, "My files" shows the folder `files` and nobody signs in
async fn start_with(single_user: bool) -> Server {
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let folder = std::env::temp_dir().join(format!("tfile-test-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    // A port that was free a moment ago
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let password = format!("test-{nonce}");
    let log = std::fs::File::create(folder.join("server.log")).unwrap();
    let mut command = Command::new(program());
    if single_user {
        std::fs::create_dir_all(folder.join("files")).unwrap();
        command.env("THIRTYFILE_SINGLE_USER", "true").env("THIRTYFILE_FILES", folder.join("files"));
    }
    let process = command
        .env("THIRTYFILE_DATA", folder.join("data"))
        .env("THIRTYFILE_ADDR", format!("127.0.0.1:{port}"))
        .env("THIRTYFILE_ADMIN_PASSWORD", &password)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let server = Server { process, folder, address: format!("http://127.0.0.1:{port}"), password };
    let until = Instant::now() + Duration::from_secs(60);
    while !reqwest::get(format!("{}/api/health", server.address)).await.is_ok_and(|r| r.status().is_success()) {
        assert!(Instant::now() < until, "the server didn't start:\n{}", std::fs::read_to_string(server.folder.join("server.log")).unwrap_or_default());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    server
}

/// The administrator signed in as in the browser: their session cookie
async fn sign_in(server: &Server) -> String {
    let body = json!({ "username": "admin", "password": server.password }).to_string();
    let signed =
        reqwest::Client::new().post(format!("{}/api/auth/login", server.address)).header("content-type", "application/json").body(body).send().await.unwrap();
    assert!(signed.status().is_success(), "{}", signed.status());
    signed.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string()
}

/// An API token of the administrator, made as the web interface makes one
async fn token(server: &Server, permissions: &[&str]) -> String {
    token_in(server, permissions, None).await
}

/// `token`, limited to a folder when one is named
async fn token_in(server: &Server, permissions: &[&str], folder: Option<&str>) -> String {
    let http = reqwest::Client::new();
    let post = |path: &str, body: Value| http.post(format!("{}{path}", server.address)).header("content-type", "application/json").body(body.to_string());
    let cookie = sign_in(server).await;
    let body = json!({ "name": "tfile test", "permissions": permissions, "password": server.password, "folder_id": folder });
    let made = post("/api/auth/api-tokens", body).header("cookie", cookie).send().await.unwrap();
    assert!(made.status().is_success(), "{}", made.status());
    let made: Value = serde_json::from_slice(&made.bytes().await.unwrap()).unwrap();
    made["token"].as_str().unwrap().to_string()
}

struct Run {
    /// The command line, for messages
    line: String,
    code: i32,
    out: String,
    err: String,
}

impl Run {
    #[track_caller]
    fn ok(self) -> Value {
        assert_eq!(self.code, 0, "{}: {}", self.line, self.err);
        serde_json::from_str(&self.out).unwrap_or_else(|_| panic!("{}: not JSON: {:?} {}", self.line, self.out, self.err))
    }

    /// The command failed with this exit code and this error code
    #[track_caller]
    fn fails(self, code: i32, name: &str) {
        let error: Value = serde_json::from_str(self.err.trim().lines().last().unwrap_or_default())
            .unwrap_or_else(|_| panic!("{}: exit {}, {:?} {:?}", self.line, self.code, self.out, self.err));
        assert_eq!((self.code, error["error"]["code"].as_str()), (code, Some(name)), "{}: {}", self.line, self.err);
    }
}

struct Tfile {
    config: PathBuf,
    here: PathBuf,
    env: Vec<(&'static str, String)>,
}

impl Tfile {
    fn run_with(&self, input: &str, arguments: &[&str]) -> Run {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tfile"));
        for name in ["THIRTYFILE_URL", "THIRTYFILE_TOKEN", "THIRTYFILE_PROFILE", "THIRTYFILE_SPACE"] {
            command.env_remove(name);
        }
        command.env("THIRTYFILE_CONFIG_DIR", &self.config).current_dir(&self.here).args(arguments);
        for (name, value) in &self.env {
            command.env(name, value);
        }
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let done = child.wait_with_output().unwrap();
        Run {
            line: arguments.join(" "),
            code: done.status.code().unwrap(),
            out: String::from_utf8(done.stdout).unwrap(),
            err: String::from_utf8(done.stderr).unwrap(),
        }
    }

    fn run(&self, arguments: &[&str]) -> Run {
        self.run_with("", arguments)
    }

    /// `tfile mcp` sent these messages, a line each, until stdin closes: its answers, every line of stdout one message
    fn mcp(&self, messages: &[Value]) -> Vec<Value> {
        let input: String = messages.iter().map(|m| format!("{m}\n")).collect();
        let done = self.run_with(&input, &["mcp"]);
        assert_eq!(done.code, 0, "tfile mcp: {}", done.err);
        done.out.lines().map(|l| serde_json::from_str(l).unwrap_or_else(|_| panic!("not a JSON-RPC message on stdout: {l:?}"))).collect()
    }
}

/// A `tools/call` request
fn call(id: u64, tool: &str, arguments: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": tool, "arguments": arguments } })
}

/// The answer to request `id`, as (whether the tool failed, the JSON of its text)
#[track_caller]
fn tool_result(answers: &[Value], id: u64) -> (bool, Value) {
    let answer = answers.iter().find(|a| a["id"] == id).unwrap_or_else(|| panic!("no answer to {id}: {answers:?}"));
    let text = answer["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("no result: {answer}"));
    (answer["result"]["isError"] == true, serde_json::from_str(text).unwrap_or_else(|_| panic!("not JSON: {text}")))
}

fn names(list: &Value) -> Vec<&str> {
    list["items"].as_array().unwrap_or_else(|| panic!("no items: {list}")).iter().map(|i| i["name"].as_str().unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn files_are_worked_with_from_the_command_line() {
    let server = start().await;
    let full = token(&server, &["files.read", "files.write", "files.trash"]).await;
    let read = token(&server, &["files.read"]).await;
    let here = server.folder.join("work");
    std::fs::create_dir_all(&here).unwrap();
    let t = Tfile { config: server.folder.join("config"), here: here.clone(), env: Vec::new() };

    // Before sign-in: help, search and schema work; commands don't
    t.run(&["files", "list"]).fails(3, "not_signed_in");
    assert_eq!(t.run(&["cli", "search", "upload", "a", "file"]).ok()[0]["command"], "tfile files upload");
    assert_eq!(t.run(&["schema", "files", "trash"]).ok()["permission"], "files.trash");

    // Sign in: the token comes in on stdin, and a wrong one is refused
    t.run_with("tft_wrong_token\n", &["auth", "login", "--server", &server.address]).fails(3, "unauthorized");
    let signed = t.run_with(&format!("{full}\n"), &["auth", "login", "--server", &server.address]).ok();
    assert_eq!((signed["profile"].as_str(), signed["username"].as_str()), (Some("default"), Some("admin")));
    let who = t.run(&["auth", "whoami"]);
    assert!(!who.out.contains(&full), "the token is never shown");
    assert_eq!(who.ok()["credential"], "api_token");
    let listed = t.run(&["auth", "list"]);
    assert!(!listed.out.contains(&full));
    assert_eq!(listed.ok()["items"][0]["default"], true);
    assert!(t.config.join("spec/default.json").is_file(), "the server's description is kept");

    // A folder, files in it (one larger than a part of an upload), and listing
    let made = t.run(&["files", "folders", "create", "Reports"]).ok();
    assert_eq!(made["name"], "Reports");
    let large: Vec<u8> = (0..18 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(here.join("large.bin"), &large).unwrap();
    std::fs::write(here.join("note.txt"), "first\n").unwrap();
    std::fs::write(here.join("empty.txt"), "").unwrap();
    let uploaded = t.run(&["files", "upload", "large.bin", "note.txt", "empty.txt", "Reports"]).ok();
    assert_eq!(uploaded["items"].as_array().unwrap().len(), 3);
    let list = t.run(&["files", "list", "Reports"]).ok();
    assert_eq!(names(&list), ["empty.txt", "large.bin", "note.txt"]);
    assert_eq!(list["next"], Value::Null);
    // A page at a time, and all of them
    let page = t.run(&["files", "list", "Reports", "--limit", "2"]).ok();
    assert_eq!(names(&page).len(), 2);
    let rest = t.run(&["files", "list", "Reports", "--limit", "2", "--cursor", page["next"].as_str().unwrap()]).ok();
    assert_eq!(names(&rest), ["note.txt"]);
    assert_eq!(names(&t.run(&["files", "list", "Reports", "--limit", "1", "--all"]).ok()).len(), 3);
    assert_eq!(names(&t.run(&["files", "search", "note", "--in", "/My files/Reports"]).ok()), ["note.txt"]);
    // Search a page at a time, and all of it
    let first = t.run(&["files", "search", "txt", "--limit", "1"]).ok();
    assert_eq!(names(&first).len(), 1);
    assert!(first["next"].is_string(), "{first}");
    let all = t.run(&["files", "search", "txt", "--limit", "1", "--all"]).ok();
    let mut found = names(&all);
    found.sort();
    assert_eq!(found, ["empty.txt", "note.txt"]);
    // The text read for search inside files: refused with a code while that is off
    t.run(&["files", "text", "get", "Reports/note.txt"]).fails(6, "content_search_off");

    // The same name again: refused unless a choice is made
    t.run(&["files", "upload", "note.txt", "Reports"]).fails(6, "conflict");
    t.run(&["files", "upload", "note.txt", "Reports", "--on-conflict", "keep"]).ok();
    t.run(&["files", "upload", "note.txt", "Reports", "--on-conflict", "replace"]).fails(10, "confirmation_required");

    // Downloading: to a file, into a folder, to the screen, and a folder as a ZIP file
    t.run(&["files", "download", "Reports/large.bin", "--output", "copy.bin"]).ok();
    assert!(std::fs::read(here.join("copy.bin")).unwrap() == large, "the file came back as it went");
    t.run(&["files", "download", "Reports/note.txt", "--output", "copy.bin"]).fails(6, "exists");
    std::fs::create_dir_all(here.join("into")).unwrap();
    t.run(&["files", "download", "Reports/note.txt", "-o", "into"]).ok();
    assert_eq!(std::fs::read_to_string(here.join("into/note.txt")).unwrap(), "first\n");
    assert_eq!(t.run(&["files", "download", "Reports/note.txt", "-o", "-"]).out, "first\n");
    t.run(&["files", "download", "Reports", "-o", "into"]).ok();
    assert_eq!(&std::fs::read(here.join("into/Reports.zip")).unwrap()[..2], b"PK");
    assert!(std::fs::read_dir(&here).unwrap().all(|f| !f.unwrap().file_name().to_string_lossy().ends_with(".part")));

    // New content, only for the version that was read
    let info = t.run(&["files", "get", "Reports/note.txt"]).ok();
    let (id, version) = (info["node"]["id"].as_str().unwrap().to_string(), info["node"]["updated_at"].to_string());
    let by_id = format!("id:{id}");
    t.run_with("second\n", &["files", "content", "update", &by_id, "-", "--if-version", "1"]).fails(6, "version_conflict");
    t.run_with("second\n", &["files", "content", "update", &by_id, "-", "--if-version", &version]).ok();
    assert_eq!(t.run(&["files", "download", &by_id, "-o", "-"]).out, "second\n");
    let versions = t.run(&["files", "versions", "list", &by_id]).ok();
    let earlier = versions["items"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(t.run(&["files", "versions", "download", &by_id, &earlier, "-o", "-"]).out, "first\n");

    // Renaming, copying and moving
    assert_eq!(t.run(&["files", "rename", &by_id, "notes.txt"]).ok()["name"], "notes.txt");
    t.run(&["files", "folders", "create", "Archive"]).ok();
    assert_eq!(t.run(&["files", "copy", &by_id, "Archive"]).ok()["state"], "done");
    t.run(&["files", "copy", &by_id, "Archive"]).fails(6, "conflict");
    t.run(&["files", "copy", &by_id, "Archive", "--on-conflict", "skip"]).fails(2, "usage");
    t.run(&["files", "copy", &by_id, "Archive", "--on-conflict", "keep"]).ok();
    assert_eq!(names(&t.run(&["files", "list", "Archive"]).ok()).len(), 2);
    let zipped = t.run(&["files", "archive", "create", "Archive", "Reports"]).ok();
    assert_eq!(zipped["state"], "done");

    // Taking away asks for --force; a dry run changes nothing
    let dry = t.run(&["files", "trash", &by_id, "--dry-run"]).ok();
    assert_eq!((dry["dry_run"].as_bool(), dry["body"]["ids"][0].as_str()), (Some(true), Some(id.as_str())));
    t.run(&["files", "trash", &by_id]).fails(10, "confirmation_required");
    t.run(&["files", "trash", &by_id, "--force"]).ok();
    assert_eq!(names(&t.run(&["trash", "list"]).ok()), ["notes.txt"]);
    t.run(&["trash", "restore", &by_id]).ok();
    assert!(names(&t.run(&["files", "list", "Reports"]).ok()).contains(&"notes.txt"));

    // Tags
    let tag = t.run(&["tags", "create", "Review", "--color", "blue"]).ok();
    let tag_id = tag["id"].to_string();
    t.run(&["files", "tags", "update", &by_id, "--add", &tag_id]).ok();
    assert_eq!(names(&t.run(&["tags", "items", "list", &tag_id]).ok()), ["notes.txt"]);

    // What is refused
    t.run(&["files", "get", "Nowhere"]).fails(4, "not_found");
    t.run(&["files", "get", "id:nothing"]).fails(4, "not_found");
    // (deleting for good takes files.purge, and then waits for an approval)
    t.run(&["trash", "empty", "--force"]).fails(5, "token_permission");
    t.run(&["files", "frobnicate"]).fails(2, "usage");

    // The environment instead of a profile, with a token that only reads
    let reader =
        Tfile { config: server.folder.join("empty"), here: here.clone(), env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", read)] };
    assert!(names(&reader.run(&["files", "list"]).ok()).contains(&"Reports"));
    reader.run(&["files", "folders", "create", "No"]).fails(5, "token_permission");
    reader.run(&["files", "upload", "note.txt", "Reports", "--on-conflict", "keep"]).fails(5, "token_permission");
    reader.run(&["auth", "delete", "default", "--force"]).fails(2, "usage");

    // Signing out forgets the token
    t.run(&["auth", "logout", "--quiet"]).ok();
    t.run(&["files", "list"]).fails(3, "not_signed_in");
    assert!(!std::fs::read_to_string(t.config.join("config.json")).unwrap().contains(&full));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_limited_to_a_folder_starts_its_paths_there() {
    let server = start().await;
    let here = server.folder.join("work");
    std::fs::create_dir_all(&here).unwrap();
    std::fs::write(here.join("note.txt"), "agent").unwrap();
    let all = ["files.read", "files.write"];
    let full = Tfile {
        config: server.folder.join("full"),
        here: here.clone(),
        env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", token(&server, &all).await)],
    };
    let agent = full.run(&["files", "folders", "create", "Agent"]).ok()["id"].as_str().unwrap().to_string();
    full.run(&["files", "folders", "create", "Secret"]).ok();
    full.run(&["files", "upload", "note.txt", "Secret"]).ok();
    let limited = token_in(&server, &all, Some(&agent)).await;
    let t =
        Tfile { config: server.folder.join("limited"), here: here.clone(), env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", limited)] };

    // Relative paths start in the folder
    t.run(&["files", "upload", "note.txt", "."]).ok();
    t.run(&["files", "folders", "create", "Drafts"]).ok();
    assert_eq!(names(&t.run(&["files", "list", "."]).ok()), ["Drafts", "note.txt"]);
    assert_eq!(t.run(&["files", "download", "note.txt", "-o", "-"]).out, "agent");
    assert_eq!(names(&full.run(&["files", "list", "Agent"]).ok()), ["Drafts", "note.txt"]);
    // Nothing outside it is found, by path or in a search
    t.run(&["files", "list", "/My files/Secret"]).fails(4, "not_found");
    t.run(&["files", "list", "../Secret"]).fails(4, "not_found");
    assert_eq!(names(&t.run(&["files", "search", "note"]).ok()), ["note.txt"]);
    assert_eq!(t.run(&["spaces", "list"]).ok()["items"], json!([]));
    // The folder itself stays where it is, with its name
    t.run(&["files", "rename", ".", "Other"]).fails(5, "token_folder");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_token_can_be_kept_in_the_system_keychain() {
    let server = start().await;
    let t = Tfile { config: server.folder.join("config"), here: server.folder.clone(), env: Vec::new() };
    let full = token(&server, &["files.read", "files.write"]).await;
    let signed = t.run_with(&full, &["auth", "login", "--server", &server.address, "--use-keyring"]);
    if signed.code != 0 && signed.err.contains("The system keychain can't be used") {
        eprintln!("no system keychain here: {}", signed.err.trim());
        return;
    }
    assert_eq!(signed.ok()["keyring"], true);
    let file = || std::fs::read_to_string(t.config.join("config.json")).unwrap();
    assert!(!file().contains(&full), "the token isn't in the file");
    let who = t.run(&["auth", "whoami"]).ok();
    assert_eq!((who["credential"].as_str(), who["keyring"].as_bool()), (Some("api_token"), Some(true)));
    t.run(&["files", "folders", "create", "Kept"]).ok();
    assert_eq!(t.run(&["auth", "list"]).ok()["items"][0]["keyring"], true);
    // Signing in again keeps it there; --no-use-keyring brings it back to the file
    t.run_with(&full, &["auth", "login"]).ok();
    assert!(!file().contains(&full));
    assert_eq!(t.run_with(&full, &["auth", "login", "--no-use-keyring"]).ok()["keyring"], false);
    assert!(file().contains(&full));
    // And back; signing out removes it from the keychain
    t.run_with(&full, &["auth", "login", "--use-keyring"]).ok();
    t.run(&["auth", "logout", "--quiet"]).ok();
    t.run(&["files", "list"]).fails(3, "not_signed_in");
    // (signing out stopped that token on the server)
    let again = token(&server, &["files.read"]).await;
    t.run_with(&full, &["auth", "login", "--use-keyring"]).fails(3, "unauthorized");
    t.run_with(&again, &["auth", "login", "--use-keyring"]).ok();
    t.run(&["auth", "delete", "default", "--force"]).ok();
    t.run(&["auth", "login", "--server", &server.address, "--no-token", "--use-keyring"]).fails(2, "usage");
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_in_is_approved_in_the_browser() {
    let server = start().await;
    let config = server.folder.join("config");
    let mut child = Command::new(env!("CARGO_BIN_EXE_tfile"))
        .env_remove("THIRTYFILE_URL")
        .env_remove("THIRTYFILE_TOKEN")
        .env("THIRTYFILE_CONFIG_DIR", &config)
        .args(["auth", "login", "--server", &server.address, "--no-browser"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The address it prints names the code
    let mut err = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut err, &mut line).unwrap();
    let code = line.trim().rsplit("code=").next().unwrap().to_string();
    assert!(line.starts_with(&format!("Open {}/device?code=", server.address)), "{line}");

    // The person signs in and approves, choosing what the token may do
    let http = reqwest::Client::new();
    let cookie = sign_in(&server).await;
    let seen = http.get(format!("{}/api/auth/device/{code}", server.address)).header("cookie", &cookie).send().await.unwrap();
    assert!(seen.status().is_success(), "{}", seen.status());
    let body = json!({ "name": "tfile on test", "permissions": ["files.read"], "expires_days": 7, "password": server.password });
    let approved = http
        .post(format!("{}/api/auth/device/{code}/approve", server.address))
        .header("cookie", &cookie)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert!(approved.status().is_success(), "{}", approved.status());

    let done = child.wait_with_output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stdout));
    let signed: Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(signed["username"], "admin");
    let t = Tfile { config: config.clone(), here: server.folder.clone(), env: Vec::new() };
    assert_eq!(t.run(&["auth", "whoami"]).ok()["credential"], "api_token");
    t.run(&["files", "folders", "create", "Nope"]).fails(5, "token_permission");
    // Signing out stops it on the server
    let token = std::fs::read_to_string(config.join("config.json")).unwrap();
    let token: Value = serde_json::from_str(&token).unwrap();
    let token = token["profiles"]["default"]["token"].as_str().unwrap().to_string();
    assert_eq!(t.run(&["auth", "logout", "--quiet"]).ok()["revoked"], true);
    let me = http.get(format!("{}/api/auth/me", server.address)).bearer_auth(&token).send().await.unwrap();
    assert_eq!(me.status(), reqwest::StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn ai_tools_work_with_files_over_mcp() {
    let server = start().await;
    let here = server.folder.join("work");
    std::fs::create_dir_all(&here).unwrap();
    // Found as a command; before sign-in, search works and the rest says why not
    let nobody = Tfile { config: server.folder.join("empty"), here: here.clone(), env: Vec::new() };
    assert_eq!(nobody.run(&["cli", "search", "mcp"]).ok()[0]["command"], "tfile mcp");
    assert!(nobody.run(&["mcp", "--help"]).out.contains("search, read and execute"));
    let answers = nobody.mcp(&[call(1, "search", json!({ "query": "list a folder" })), call(2, "read", json!({ "operation": "files.list" }))]);
    assert!(!tool_result(&answers, 1).0);
    let (failed, error) = tool_result(&answers, 2);
    assert_eq!((failed, error["error"]["code"].as_str()), (true, Some("not_signed_in")));

    let t = Tfile {
        config: server.folder.join("config"),
        here: here.clone(),
        env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", token(&server, &["files.read", "files.write", "files.trash"]).await)],
    };
    // A file larger than a call returns
    std::fs::write(here.join("large.txt"), vec![b'a'; 1024 * 1024 + 1]).unwrap();
    t.run(&["files", "upload", "large.txt", "."]).ok();

    let answers = t.mcp(&[
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        call(3, "search", json!({ "query": "create a folder" })),
        call(4, "execute", json!({ "operation": "files.folders.create", "arguments": { "path": "Docs" } })),
        call(5, "execute", json!({ "operation": "files.upload", "arguments": { "path": "Docs/note.txt", "text": "hello from MCP\n" } })),
        call(6, "read", json!({ "operation": "files.list", "arguments": { "id": "Docs" } })),
        call(7, "read", json!({ "operation": "files.download", "arguments": { "id": "Docs/note.txt" } })),
        call(8, "read", json!({ "operation": "files.download", "arguments": { "id": "large.txt" } })),
        call(9, "execute", json!({ "operation": "files.upload", "arguments": { "path": "Docs/bytes.bin", "base64": "AAEC/w==" } })),
        call(10, "read", json!({ "operation": "files.download", "arguments": { "id": "Docs/bytes.bin" } })),
        call(11, "execute", json!({ "operation": "files.upload", "arguments": { "path": "Docs/note.txt", "text": "again" } })),
        call(12, "read", json!({ "operation": "files.trash", "arguments": { "ids": ["Docs/note.txt"] } })),
        call(13, "execute", json!({ "operation": "files.trash", "arguments": { "ids": ["Docs/note.txt"] } })),
        call(14, "read", json!({ "operation": "trash.list" })),
        call(15, "execute", json!({ "operation": "trash.empty" })),
        call(16, "read", json!({ "operation": "files.get", "arguments": { "id": "Nowhere" } })),
        call(17, "read", json!({ "operation": "files.list", "arguments": { "limit": 1, "all": true } })),
        json!({ "jsonrpc": "2.0", "id": 18, "method": "resources/list" }),
    ]);
    // Every request is answered, the notification isn't
    assert_eq!(answers.len(), 18, "{answers:?}");
    assert_eq!(answers[0]["result"]["protocolVersion"], "2025-06-18");
    let tools: Vec<&str> = answers[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(tools, ["search", "read", "execute"]);
    assert_eq!(tool_result(&answers, 3).1["operations"][0]["operation"], "files.folders.create");
    let (failed, folder) = tool_result(&answers, 4);
    assert!(!failed, "{folder}");
    assert_eq!(folder["name"], "Docs");
    let (failed, uploaded) = tool_result(&answers, 5);
    assert_eq!((failed, uploaded["bytes"].as_u64()), (false, Some(15)), "{uploaded}");
    assert_eq!(names(&tool_result(&answers, 6).1), ["note.txt"]);
    let (_, read) = tool_result(&answers, 7);
    assert_eq!((read["encoding"].as_str(), read["content"].as_str()), (Some("utf-8"), Some("hello from MCP\n")));
    let (failed, large) = tool_result(&answers, 8);
    assert!(failed);
    assert_eq!(large["error"]["code"], "too_large");
    assert!(large["error"]["message"].as_str().unwrap().contains("tfile files download"), "{large}");
    assert!(!tool_result(&answers, 9).0);
    let (_, bytes) = tool_result(&answers, 10);
    assert_eq!((bytes["encoding"].as_str(), bytes["content"].as_str(), bytes["bytes"].as_u64()), (Some("base64"), Some("AAEC/w=="), Some(4)));
    // A taken name, a change asked of read, and taking away without being asked again
    assert_eq!(tool_result(&answers, 11).1["error"]["code"], "conflict");
    assert_eq!(tool_result(&answers, 12).1["error"]["code"], "not_read_only");
    let (failed, trashed) = tool_result(&answers, 13);
    assert!(!failed, "{trashed}");
    assert_eq!(names(&tool_result(&answers, 14).1), ["note.txt"]);
    // Deleting for good needs files.purge, as on the command line
    assert_eq!(tool_result(&answers, 15).1["error"]["code"], "token_permission");
    assert_eq!(tool_result(&answers, 16).1["error"]["code"], "not_found");
    let listed = tool_result(&answers, 17).1;
    let mut all = names(&listed);
    all.sort();
    assert_eq!(all, ["Docs", "large.txt"]);
    let unknown = answers.iter().find(|a| a["id"] == 18).unwrap();
    assert_eq!(unknown["error"]["code"], -32601);
    // The changes are there for the command line too
    assert_eq!(names(&t.run(&["files", "list", "Docs"]).ok()), ["bytes.bin"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_for_good_waits_for_an_approval_in_the_browser() {
    let server = start().await;
    let here = server.folder.join("work");
    std::fs::create_dir_all(&here).unwrap();
    std::fs::write(here.join("old.txt"), "old").unwrap();
    let purge = token(&server, &["files.read", "files.write", "files.trash", "files.purge"]).await;
    let t = Tfile {
        config: server.folder.join("config"),
        here: here.clone(),
        env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", purge.clone())],
    };
    let id = t.run(&["files", "upload", "old.txt", "."]).ok()["items"][0]["id"].as_str().unwrap().to_string();
    let by_id = format!("id:{id}");
    t.run(&["files", "trash", &by_id, "--force"]).ok();

    // Without waiting: the approval, at once
    let asked = t.run(&["trash", "delete", &id, "--force", "--no-wait"]).ok();
    assert_eq!(asked["approval"]["stage"], "waiting", "{asked}");
    let first = asked["approval"]["id"].as_str().unwrap().to_string();

    // Waiting: it tells where to approve, and gives the result once approved
    let mut child = Command::new(env!("CARGO_BIN_EXE_tfile"))
        .env("THIRTYFILE_CONFIG_DIR", server.folder.join("config"))
        .env("THIRTYFILE_URL", &server.address)
        .env("THIRTYFILE_TOKEN", &purge)
        .args(["trash", "delete", &id, "--force"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut err, &mut line).unwrap();
    let url = line.trim().rsplit(' ').next().unwrap().to_string();
    assert!(url.starts_with(&format!("{}/approvals/", server.address)), "{line}");
    let second = url.rsplit('/').next().unwrap().to_string();

    let http = reqwest::Client::new();
    let cookie = sign_in(&server).await;
    let answer = |id: String, verb: &'static str| {
        let (http, cookie, address, password) = (http.clone(), cookie.clone(), server.address.clone(), server.password.clone());
        async move {
            let res = http
                .post(format!("{address}/api/approvals/{id}/{verb}"))
                .header("cookie", cookie)
                .header("content-type", "application/json")
                .body(json!({ "password": password }).to_string())
                .send()
                .await
                .unwrap();
            assert!(res.status().is_success(), "{}", res.status());
        }
    };
    answer(second, "approve").await;
    let done = child.wait_with_output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stdout));
    assert!(!names(&t.run(&["trash", "list"]).ok()).contains(&"old.txt"), "deleted for good");

    // The first one names an item that is gone now: approved, it fails; followed later, it says so
    answer(first.clone(), "approve").await;
    t.run(&["approvals", "wait", &first]).fails(1, "approval_failed");
    assert_eq!(t.run(&["approvals", "get", &first]).ok()["stage"], "failed");
}

#[tokio::test(flavor = "multi_thread")]
async fn sharing_is_seen_directly_and_made_with_an_approval() {
    let server = start().await;
    let here = server.folder.join("work");
    std::fs::create_dir_all(&here).unwrap();
    std::fs::write(here.join("report.txt"), "q3").unwrap();
    let share = token(&server, &["files.read", "files.write", "shares.read", "shares.manage", "access.manage"]).await;
    let t = Tfile { config: server.folder.join("config"), here: here.clone(), env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", share)] };
    t.run(&["files", "upload", "report.txt", "."]).ok();
    assert_eq!(t.run(&["shares", "list"]).ok()["items"], json!([]));
    assert!(t.run(&["access", "list", "report.txt"]).ok()["direct"].is_array());

    // Making a link waits for the owner
    let asked = t.run(&["shares", "create", "report.txt", "--no-wait"]).ok();
    assert_eq!(asked["approval"]["operation"], "shares.create", "{asked}");
    let id = asked["approval"]["id"].as_str().unwrap().to_string();
    let http = reqwest::Client::new();
    let cookie = sign_in(&server).await;
    let approved = http
        .post(format!("{}/api/approvals/{id}/approve", server.address))
        .header("cookie", &cookie)
        .header("content-type", "application/json")
        .body(json!({ "password": server.password }).to_string())
        .send()
        .await
        .unwrap();
    assert!(approved.status().is_success(), "{}", approved.status());
    let made = t.run(&["approvals", "wait", &id]).ok();
    let link = made["id"].as_str().unwrap().to_string();
    let links = t.run(&["shares", "list"]).ok();
    assert_eq!(links["items"][0]["node_name"], "report.txt", "{links}");

    // Turning a link off takes access away: no approval
    t.run(&["shares", "delete", &link, "--force"]).ok();
    assert_eq!(t.run(&["shares", "list"]).ok()["items"], json!([]));
    // Without the permission to share: refused
    let reader = token(&server, &["files.read"]).await;
    let r = Tfile { config: server.folder.join("reader"), here, env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", reader)] };
    r.run(&["shares", "list"]).fails(5, "token_permission");
}

/// A new account made by the administrator, who signed in and chose their own password: (its session cookie, that password)
async fn account(server: &Server, name: &str, role: &str) -> (String, String) {
    let http = reqwest::Client::new();
    let admin = sign_in(server).await;
    let first = format!("first-{}", server.password);
    let body = json!({ "username": name, "password": first, "role": role, "my_password": server.password });
    let made = http.post(format!("{}/api/admin/users", server.address)).header("cookie", &admin).header("content-type", "application/json").body(body.to_string());
    let made = made.send().await.unwrap();
    assert!(made.status().is_success(), "{}", made.status());
    let login = |password: String| {
        let http = http.clone();
        let body = json!({ "username": name, "password": password }).to_string();
        let url = format!("{}/api/auth/login", server.address);
        async move {
            let signed = http.post(url).header("content-type", "application/json").body(body).send().await.unwrap();
            assert!(signed.status().is_success(), "{}", signed.status());
            signed.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string()
        }
    };
    let cookie = login(first.clone()).await;
    let own = format!("own-{}", server.password);
    let changed = http
        .put(format!("{}/api/auth/password", server.address))
        .header("cookie", &cookie)
        .header("content-type", "application/json")
        .body(json!({ "current": first, "new": own }).to_string())
        .send()
        .await
        .unwrap();
    assert!(changed.status().is_success(), "{}", changed.status());
    let cookie = login(own.clone()).await;
    (cookie, own)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_administrator_reads_the_control_panel_with_a_token_for_it() {
    let server = start().await;
    let here = server.folder.join("work");
    std::fs::create_dir_all(&here).unwrap();
    let view = token(&server, &["files.read", "admin.read"]).await;
    let t = Tfile { config: server.folder.join("config"), here: here.clone(), env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", view)] };
    let users = t.run(&["users", "list"]).ok();
    assert!(users["items"].as_array().unwrap().iter().any(|u| u["username"] == "admin"), "{users}");
    assert!(t.run(&["settings", "get"]).ok().is_object());
    let email = t.run(&["settings", "email", "get"]).ok();
    assert!(email.get("password").is_none() && email["has_password"] == false, "{email}");
    assert!(t.run(&["storage", "list"]).ok()["items"].as_array().is_some_and(|l| !l.is_empty()));
    // Over MCP too, with the read tool
    let answers = t.mcp(&[call(2, "read", json!({ "operation": "users.list" }))]);
    let (failed, listed) = tool_result(&answers, 2);
    assert!(!failed && listed.to_string().contains("\"admin\""), "{listed}");
    // A token without the permission is refused
    let files = token(&server, &["files.read"]).await;
    let f = Tfile { config: server.folder.join("files"), here: here.clone(), env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", files)] };
    f.run(&["users", "list"]).fails(5, "token_permission");

    // Someone who isn't an administrator can't make such a token
    let http = reqwest::Client::new();
    let ask = |cookie: String, password: String| {
        let http = http.clone();
        let url = format!("{}/api/auth/api-tokens", server.address);
        async move {
            let body = json!({ "name": "Agent", "permissions": ["files.read", "admin.read"], "password": password });
            http.post(url).header("cookie", cookie).header("content-type", "application/json").body(body.to_string()).send().await.unwrap()
        }
    };
    let (cookie, password) = account(&server, "amy", "user").await;
    let refused = ask(cookie, password).await;
    assert_eq!(refused.status(), 403);
    let refused: Value = serde_json::from_slice(&refused.bytes().await.unwrap()).unwrap();
    assert_eq!(refused["code"], "token_admin_only", "{refused}");

    // An administrator's token stops working once they are no longer one
    let (cookie, password) = account(&server, "ops", "admin").await;
    let made = ask(cookie, password).await;
    assert!(made.status().is_success(), "{}", made.status());
    let made: Value = serde_json::from_slice(&made.bytes().await.unwrap()).unwrap();
    let ops = Tfile {
        config: server.folder.join("ops"),
        here,
        env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", made["token"].as_str().unwrap().to_string())],
    };
    assert!(ops.run(&["users", "list"]).ok()["items"].as_array().unwrap().iter().any(|u| u["username"] == "ops"));
    // (one at a time: the list goes on after the last account)
    let first = t.run(&["users", "list", "--limit", "1"]).ok();
    assert_eq!(first["items"].as_array().unwrap().len(), 1, "{first}");
    assert!(first["next"].is_string(), "{first}");
    let users = t.run(&["users", "list", "--limit", "1", "--all"]).ok();
    assert_eq!(users["items"].as_array().unwrap().len(), 3, "{users}");
    let ops_id = users["items"].as_array().unwrap().iter().find(|u| u["username"] == "ops").unwrap()["id"].as_i64().unwrap();
    let admin = sign_in(&server).await;
    let demoted = http
        .patch(format!("{}/api/admin/users/{ops_id}", server.address))
        .header("cookie", &admin)
        .header("content-type", "application/json")
        .body(json!({ "role": "user", "my_password": server.password }).to_string())
        .send()
        .await
        .unwrap();
    assert!(demoted.status().is_success(), "{}", demoted.status());
    ops.run(&["users", "list"]).fails(3, "token_not_admin");
    ops.run(&["spaces", "list"]).fails(3, "token_not_admin");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_administrator_changes_the_control_panel_with_approvals_and_the_browser_keeps_the_rest() {
    let server = start().await;
    let here = server.folder.join("work");
    std::fs::create_dir_all(&here).unwrap();
    let administer = token(&server, &["files.read", "admin.read", "admin.users", "admin.spaces", "admin.storage", "admin.settings"]).await;
    let t = Tfile { config: server.folder.join("config"), here, env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", administer)] };

    // A change that can be undone runs at once
    let space = t.run(&["spaces", "create", "Agent space"]).ok();
    assert_eq!(space["name"], "Agent space", "{space}");
    // Making an account waits for the administrator's approval in the browser
    let asked = t.run(&["users", "create", "bob", "--display-name", "Bob", "--no-wait"]).ok();
    assert_eq!(asked["approval"]["operation"], "users.create", "{asked}");
    let id = asked["approval"]["id"].as_str().unwrap().to_string();
    assert!(!t.run(&["users", "list"]).ok().to_string().contains("\"bob\""), "not made yet");
    let cookie = sign_in(&server).await;
    let approved = reqwest::Client::new()
        .post(format!("{}/api/approvals/{id}/approve", server.address))
        .header("cookie", &cookie)
        .header("content-type", "application/json")
        .body(json!({ "password": server.password }).to_string())
        .send()
        .await
        .unwrap();
    assert!(approved.status().is_success(), "{}", approved.status());
    let made = t.run(&["approvals", "wait", &id]).ok();
    assert_eq!(made["username"], "bob", "{made}");
    // A password, or an administrator: refused at once, nothing waits
    t.run(&["users", "create", "eve", "--password", "eve-password-123"]).fails(5, "browser_only_field");
    t.run(&["users", "create", "eve", "--role", "admin"]).fails(5, "browser_only_field");

    // What only a person does in the web interface: found and described as such, and never run
    let found = t.run(&["cli", "search", "change the email server"]).ok();
    let email = found.as_array().unwrap().iter().find(|f| f["command"] == "tfile settings email update").cloned().unwrap_or_default();
    assert!(email["browser_only"].as_str().unwrap_or_default().starts_with("browser only: "), "{found}");
    let described = t.run(&["schema", "settings", "email", "update"]).ok();
    assert!(described["browser_only"].as_str().unwrap().ends_with("do it in the web interface"), "{described}");
    t.run(&["settings", "email", "update"]).fails(5, "browser_only");
    let users = t.run(&["schema", "users", "create"]).ok();
    assert!(users["browser_only_fields"]["password"].is_string(), "{users}");
    // Over MCP too
    let answers = t.mcp(&[call(2, "search", json!({ "query": "change the email server" })), call(3, "execute", json!({ "operation": "settings.email.update" }))]);
    let (_, found) = tool_result(&answers, 2);
    assert!(found["operations"].as_array().unwrap().iter().any(|o| o["operation"] == "settings.email.update" && o["tool"] == "none"), "{found}");
    let (failed, refused) = tool_result(&answers, 3);
    assert!(failed && refused["error"]["code"] == "browser_only", "{refused}");
    // The server refuses it whatever asks
    let refused = reqwest::Client::new()
        .put(format!("{}/api/admin/email", server.address))
        .header("authorization", format!("Bearer {}", t.env[1].1))
        .header("content-type", "application/json")
        .body(json!({ "enabled": false }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    let refused: Value = serde_json::from_slice(&refused.bytes().await.unwrap()).unwrap();
    assert_eq!(refused["code"], "browser_only", "{refused}");
}

/// Sets how much the administrator's own space may hold (0: no limit)
async fn set_quota(server: &Server, bytes: i64) {
    let http = reqwest::Client::new();
    let cookie = sign_in(server).await;
    let me = http.get(format!("{}/api/auth/me", server.address)).header("cookie", &cookie).send().await.unwrap().bytes().await.unwrap();
    let me: Value = serde_json::from_slice(&me).unwrap();
    let id = me["id"].as_i64().unwrap_or_else(|| panic!("no id: {me}"));
    let changed = http
        .patch(format!("{}/api/admin/users/{id}", server.address))
        .header("cookie", &cookie)
        .header("content-type", "application/json")
        .body(json!({ "quota_bytes": bytes }).to_string())
        .send()
        .await
        .unwrap();
    assert!(changed.status().is_success(), "{}", changed.status());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_is_uploaded_and_a_stopped_upload_goes_on() {
    let server = start().await;
    let here = server.folder.join("work");
    std::fs::create_dir_all(here.join("Project/sub")).unwrap();
    std::fs::create_dir_all(here.join("Project/empty")).unwrap();
    std::fs::write(here.join("Project/a.txt"), "first file").unwrap();
    std::fs::write(here.join("Project/sub/b.bin"), vec![7u8; 4000]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("a.txt", here.join("Project/link.txt")).unwrap();
    let t = Tfile {
        config: server.folder.join("config"),
        here: here.clone(),
        env: vec![("THIRTYFILE_URL", server.address.clone()), ("THIRTYFILE_TOKEN", token(&server, &["files.read", "files.write"]).await)],
    };

    // A dry run lists what would go, and what is left out
    let dry = t.run(&["files", "upload", "Project", ".", "--dry-run"]).ok();
    let planned: Vec<&str> = dry["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert_eq!(planned, ["Project/a.txt", "Project/sub/b.bin"]);
    #[cfg(unix)]
    assert_eq!(dry["skipped"], json!(["Project/link.txt"]));

    // The second file doesn't fit: the first is there, and the command says how to go on
    set_quota(&server, 1000).await;
    let stopped = t.run(&["files", "upload", "Project", "."]);
    assert_eq!(stopped.code, 9, "{}", stopped.err);
    assert!(stopped.err.contains("Run the same command again"), "{}", stopped.err);
    let first: Value = serde_json::from_str(&stopped.out).unwrap();
    let first_id = first["items"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(first["items"][0]["path"], "Project/a.txt");

    // Running it again sends only what is missing, into the same folders, without finding its own files in the way
    set_quota(&server, 0).await;
    let done = t.run(&["files", "upload", "Project", "."]).ok();
    let items = done["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], first_id.as_str(), "the first file wasn't sent twice");
    assert_eq!(names(&t.run(&["files", "list", "Project"]).ok()), ["sub", "a.txt"]);
    assert_eq!(names(&t.run(&["files", "list", "Project/sub"]).ok()), ["b.bin"]);
    assert_eq!(t.run(&["files", "download", "Project/a.txt", "-o", "-"]).out, "first file");
    assert!(std::fs::read_dir(t.config.join("uploads")).map_or(true, |mut d| d.next().is_none()), "nothing is left to go on with");

    // Done: the same command again finds the folder taken
    t.run(&["files", "upload", "Project", "."]).fails(6, "conflict");
    let kept = t.run(&["files", "upload", "Project", ".", "--on-conflict", "keep"]).ok();
    assert_eq!(kept["items"].as_array().unwrap().len(), 2);
    assert_eq!(names(&t.run(&["files", "list", "Project/sub"]).ok()).len(), 2, "kept both: {}", kept);
}

#[tokio::test(flavor = "multi_thread")]
async fn single_user_mode_needs_no_token() {
    let server = start_with(true).await;
    let here = server.folder.join("work");
    std::fs::create_dir_all(&here).unwrap();
    std::fs::write(
        here.join("hello.txt"),
        "hello
",
    )
    .unwrap();
    let t = Tfile { config: server.folder.join("config"), here: here.clone(), env: Vec::new() };
    assert_eq!(t.run(&["auth", "login", "--server", &server.address, "--no-token"]).ok()["profile"], "default");
    assert_eq!(t.run(&["auth", "whoami"]).ok()["credential"], "none");
    t.run(&["files", "upload", "hello.txt", "."]).ok();
    assert_eq!(
        std::fs::read_to_string(server.folder.join("files/hello.txt")).unwrap(),
        "hello
"
    );
    assert_eq!(names(&t.run(&["files", "list"]).ok()), ["hello.txt"]);
    // Or from the environment, without signing in
    let env = Tfile { config: server.folder.join("empty"), here, env: vec![("THIRTYFILE_URL", server.address.clone())] };
    assert_eq!(
        env.run(&["files", "download", "hello.txt", "-o", "-"]).out,
        "hello
"
    );
}
