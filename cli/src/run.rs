//! Running a command made from the server's description: the arguments become a request, which is shown, confirmed
//! and sent.

use std::{
    collections::BTreeMap,
    io::{IsTerminal, Read, Write},
    time::Duration,
};

use clap::ArgMatches;
use serde_json::{Map, Value, json};

use crate::{
    client::{Body, Client, Request, path_part},
    command,
    error::{Error, Exit, Result},
    paths,
    spec::{Kind, Operation, Place},
    transfer,
};

/// Items on a page of a list when --limit doesn't say
const PAGE: u32 = 50;
/// The page asked for when every page is wanted
const ALL_PAGE: u32 = 200;
const WAIT_SECONDS: u64 = 600;

/// What every command works with. `client` is None only for `--dry-run` before sign-in
pub struct Context {
    pub client: Option<Client>,
    pub space: String,
}

impl Context {
    pub fn client(&self) -> Result<&Client> {
        self.client.as_ref().ok_or_else(|| Error::new(Exit::Auth, "not_signed_in", "Sign in first: tfile auth login --server https://your.server"))
    }
}

/// Writes a result to stdout (a reader that has gone away is no failure)
pub fn print(value: &Value) {
    let text = serde_json::to_string_pretty(value).unwrap_or_default();
    let _ = writeln!(std::io::stdout().lock(), "{text}");
}

pub fn flag(matches: &ArgMatches, name: &str) -> bool {
    matches.try_get_one::<bool>(name).ok().flatten().copied().unwrap_or(false)
}

pub fn text<'a>(matches: &'a ArgMatches, name: &str) -> Option<&'a str> {
    matches.try_get_one::<String>(name).ok().flatten().map(String::as_str)
}

pub fn texts(matches: &ArgMatches, name: &str) -> Vec<String> {
    matches.try_get_many::<String>(name).ok().flatten().map(|v| v.cloned().collect()).unwrap_or_default()
}

/// The flags every command shares, as a command line gives them or as `tfile mcp` is asked (mcp.rs)
#[derive(Debug, Default)]
pub struct Options {
    /// Show the request without sending it
    pub dry_run: bool,
    /// Agreed beforehand to a change that takes something away: `--force`, or a call over MCP
    pub agreed: bool,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub all: bool,
    pub no_wait: bool,
    /// What waits for the owner's approval is answered at once with the approval, not waited for (over MCP: a call
    /// can't wait ten minutes; the agent follows it with `approvals.get`)
    pub approvals_answered: bool,
    pub timeout: Option<u64>,
    pub if_version: Option<String>,
    pub on_conflict: Option<String>,
}

impl Options {
    pub fn of(matches: &ArgMatches) -> Options {
        Options {
            dry_run: flag(matches, "dry-run"),
            agreed: flag(matches, "force"),
            limit: matches.try_get_one::<u32>("limit").ok().flatten().copied(),
            cursor: text(matches, "cursor").map(str::to_string),
            all: flag(matches, "all"),
            no_wait: flag(matches, "no-wait"),
            approvals_answered: false,
            timeout: matches.try_get_one::<u64>("timeout").ok().flatten().copied(),
            if_version: text(matches, "if-version").map(str::to_string),
            on_conflict: text(matches, "on-conflict").map(str::to_string),
        }
    }
}

/// Asks before a change that takes something away; without anyone to ask, only `--force` goes on
pub fn confirm(matches: &ArgMatches, what: &str) -> Result<()> {
    agree(flag(matches, "force"), what)
}

/// `confirm`, when it is already known whether the change was agreed to
pub fn agree(agreed: bool, what: &str) -> Result<()> {
    if agreed {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Err(Error::new(Exit::Confirm, "confirmation_required", format!("{what}: add --force to go ahead")));
    }
    eprint!("{what}. Continue? [y/N] ");
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") { Ok(()) } else { Err(Error::new(Exit::Failed, "cancelled", "Nothing was changed")) }
}

/// A file, or stdin for `-`
fn read_input(name: &str) -> Result<Vec<u8>> {
    if name == "-" {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        return Ok(bytes);
    }
    std::fs::read(name).map_err(|e| Error::new(Exit::Usage, "io", format!("{name}: {e}")))
}

fn whole_body(matches: &ArgMatches) -> Result<Option<Map<String, Value>>> {
    let Some(given) = text(matches, "body") else { return Ok(None) };
    let bytes = match given.strip_prefix('@') {
        Some(file) => read_input(file)?,
        None if given == "-" => read_input("-")?,
        None => given.as_bytes().to_vec(),
    };
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        _ => Err(Error::usage("--body takes a JSON object")),
    }
}

/// A value written on the command line, as the type its field has
pub fn typed(kind: &Kind, name: &str, given: &str) -> Result<Value> {
    let wrong = |what: &str| Error::usage(format!("{name} takes {what}, not \"{given}\""));
    Ok(match kind {
        Kind::Text => given.into(),
        Kind::Integer => given.parse::<i64>().map_err(|_| wrong("a whole number"))?.into(),
        Kind::Boolean => given.parse::<bool>().map_err(|_| wrong("true or false"))?.into(),
        Kind::List(inner) => typed(inner, name, given)?,
        Kind::Json => serde_json::from_str(given).map_err(|_| wrong("JSON"))?,
    })
}

/// Hands the positional arguments to the names of the operation, in order; the one that takes any number takes what
/// the ones after it leave
pub fn assign(names: &[(String, bool)], mut given: Vec<String>) -> Result<Vec<(String, Vec<String>)>> {
    let many = names.iter().position(|(_, many)| *many);
    let fixed = names.len() - usize::from(many.is_some());
    let missing = |name: &str| Error::usage(format!("Missing {}", name.to_uppercase()));
    if let Some(at) = many {
        if given.len() < fixed + 1 {
            return Err(missing(&names[at.min(given.len())].0));
        }
    } else if given.len() < fixed {
        return Err(missing(&names[given.len()].0));
    } else if given.len() > fixed {
        return Err(Error::usage(format!("Too many arguments: \"{}\" isn't expected", given[fixed])));
    }
    let extra = given.len().saturating_sub(fixed);
    let mut out = Vec::new();
    for (i, (name, _)) in names.iter().enumerate() {
        let take = if Some(i) == many { extra } else { 1 };
        out.push((name.clone(), given.drain(..take).collect()));
    }
    Ok(out)
}

/// What a command line (or a call over MCP) asks for, before items named by path are looked up
#[derive(Debug, Default)]
pub struct Asked {
    /// Fields given on the command line
    pub values: BTreeMap<String, Value>,
    /// The whole body, as given with --body
    pub body: Option<Map<String, Value>>,
    /// The content of a body that isn't JSON
    pub raw: Option<Vec<u8>>,
}

fn asked(op: &Operation, matches: &ArgMatches) -> Result<Asked> {
    let mut values = BTreeMap::new();
    let mut raw = None;
    let body = whole_body(matches)?;
    let names = command::arguments(op);
    let mut given = texts(matches, "arguments");
    if given.is_empty() && op.command == ["files", "list"] {
        given.push(".".into());
    }
    // What --body already holds needn't be said again
    let in_body = |name: &str| body.as_ref().is_some_and(|b| b.contains_key(name));
    let names: Vec<(String, bool)> = if given.is_empty() { names.into_iter().filter(|(n, _)| !in_body(n)).collect() } else { names };
    for (name, mut parts) in assign(&names, given)? {
        if name == "file" {
            raw = Some(read_input(&parts[0])?);
        } else if name == "path" {
            let (folder_field, name_field) = op.new_item.clone().unwrap_or_default();
            let (folder, new_name) = paths::split_new(&parts[0])?;
            values.insert(folder_field, folder.into());
            values.insert(name_field, new_name.into());
        } else {
            let field = op.field(&name).ok_or_else(|| Error::failed(format!("The server's description has no field {name}")))?;
            let value = match &field.kind {
                Kind::List(_) => Value::Array(parts.iter().map(|p| typed(&field.kind, &name, p)).collect::<Result<_>>()?),
                kind => typed(kind, &name, &parts.remove(0))?,
            };
            values.insert(name, value);
        }
    }
    for field in &op.fields {
        let given = texts(matches, &command::key(&field.name));
        if given.is_empty() {
            continue;
        }
        let name = format!("--{}", command::flag(&field.name));
        let value = match &field.kind {
            Kind::List(_) => Value::Array(given.iter().map(|g| typed(&field.kind, &name, g)).collect::<Result<_>>()?),
            kind => typed(kind, &name, &given[0])?,
        };
        values.insert(field.name.clone(), value);
    }
    Ok(Asked { values, body, raw })
}

/// Turns the items named in `values` into ids. Without a client (--dry-run) the paths are shown in their place
async fn find_items(op: &Operation, context: &Context, values: &mut BTreeMap<String, Value>, dry: bool) -> Result<()> {
    for (name, value) in values.iter_mut() {
        let item = op.items.contains(name);
        // Ids that no path reaches (items in the trash) may still be written as id:<id>
        let plain_id = !item && matches!(name.as_str(), "id" | "ids");
        if !item && !plain_id {
            continue;
        }
        let each: Vec<&mut Value> = match value {
            Value::Array(all) => all.iter_mut().collect(),
            one => vec![one],
        };
        for one in each {
            let Value::String(given) = one else { continue };
            if plain_id {
                if let Some(id) = given.strip_prefix("id:") {
                    *given = id.to_string();
                }
            } else if dry {
                *given = match paths::item(given, &context.space)? {
                    paths::Item::Id(id) => id,
                    paths::Item::Path(path) => format!("<id of {path}>"),
                };
            } else {
                *given = paths::id(context.client()?, given, &context.space).await?;
            }
        }
    }
    Ok(())
}

/// A value as it is written in a path or a query
fn written(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(all) => all.iter().map(written).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}

fn request(op: &Operation, options: &Options, asked: Asked, dry: bool) -> Result<Request> {
    let Asked { mut values, body, raw } = asked;
    let on_conflict = options.on_conflict.as_deref();
    if let Some(choice) = on_conflict {
        if op.field("resolutions").is_none() {
            return Err(Error::usage(format!("{} takes no --on-conflict", op.typed())));
        }
        if choice != "fail" {
            let ids: Vec<Value> = values.get("ids").and_then(Value::as_array).cloned().unwrap_or_default();
            let choices: Map<String, Value> = ids.iter().filter_map(Value::as_str).map(|id| (id.to_string(), choice.into())).collect();
            values.insert("resolutions".into(), choices.into());
        }
    }
    let paged = op.field("limit").is_some();
    if !paged && (options.limit.is_some() || options.cursor.is_some() || options.all) {
        return Err(Error::usage(format!("{} doesn't come in pages: it takes no --limit, --cursor or --all", op.typed())));
    }
    if paged {
        let limit = options.limit.unwrap_or(if options.all { ALL_PAGE } else { PAGE });
        values.insert("limit".into(), limit.into());
        if let Some(cursor) = options.cursor.as_deref() {
            values.insert("after".into(), cursor.into());
        }
    }

    let mut path = op.path.clone();
    let mut query = Vec::new();
    let mut json_body: Map<String, Value> = body.clone().unwrap_or_default();
    for field in &op.fields {
        let value = values.remove(&field.name);
        let missing = || Error::usage(format!("Missing --{}", command::flag(&field.name)));
        match field.place {
            Place::Path => {
                let value = written(&value.ok_or_else(|| Error::usage(format!("Missing {}", field.name.to_uppercase())))?);
                // (in a dry run an item is shown by its path)
                let part = if dry { value } else { path_part(&value)? };
                path = path.replace(&format!("{{{}}}", field.name), &part);
            }
            Place::Query => match value {
                Some(value) => query.push((field.name.clone(), written(&value))),
                None if field.required => return Err(missing()),
                None => {}
            },
            Place::Body => match value {
                Some(value) => {
                    json_body.insert(field.name.clone(), value);
                }
                None if field.required && !json_body.contains_key(&field.name) => return Err(missing()),
                None => {}
            },
        }
    }
    let takes_body = op.fields.iter().any(|f| f.place == Place::Body);
    if body.is_some() && !takes_body {
        return Err(Error::usage(format!("{} takes no --body", op.typed())));
    }
    let mut headers = Vec::new();
    if let Some(version) = options.if_version.as_deref() {
        if !op.versioned {
            return Err(Error::usage(format!("{} takes no --if-version", op.typed())));
        }
        headers.push(("x-base-version".to_string(), version.to_string()));
    }
    let body = match (raw, &op.raw_body) {
        (Some(bytes), Some(kind)) => Body::Bytes(bytes, kind.clone()),
        _ if takes_body => Body::Json(json_body.into()),
        _ => Body::None,
    };
    Ok(Request { method: op.method.clone(), path, query, headers, body })
}

/// A request as `--dry-run` shows it
pub fn shown(context: &Context, request: &Request) -> Value {
    let mut out = json!({ "dry_run": true, "method": request.method, "path": request.path });
    if let Some(client) = &context.client {
        out["server"] = client.server.clone().into();
    }
    if !request.query.is_empty() {
        out["query"] = request.query.iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect::<Map<_, _>>().into();
    }
    if !request.headers.is_empty() {
        out["headers"] = request.headers.iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect::<Map<_, _>>().into();
    }
    match &request.body {
        Body::None => {}
        Body::Json(value) => out["body"] = value.clone(),
        Body::Bytes(bytes, kind) => out["body"] = json!({ "bytes": bytes.len(), "content_type": kind }),
    }
    out
}

/// Follows a long task until it ends, unless asked not to wait
pub async fn follow(context: &Context, options: &Options, mut job: Value) -> Result<Value> {
    if options.no_wait {
        return Ok(job);
    }
    let seconds = options.timeout.unwrap_or(WAIT_SECONDS);
    let until = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut pause = Duration::from_millis(300);
    while job["state"] == "running" {
        let id = job["id"].as_str().unwrap_or_default().to_string();
        if tokio::time::Instant::now() >= until {
            return Err(Error::new(Exit::Later, "timeout", format!("Still running after {seconds} s: tfile jobs wait {id}")));
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(Duration::from_secs(2));
        job = context.client()?.json(&Request::get(format!("/api/jobs/{}", path_part(&id)?))).await?;
    }
    if job["state"] == "failed" {
        return Err(Error::new(Exit::Failed, "job_failed", job["error"].as_str().unwrap_or("The task failed").to_string()));
    }
    Ok(job)
}

/// Waits while an approval waits for the token's owner, then gives what the operation answered once it ran
pub async fn approved(context: &Context, mut approval: Value) -> Result<Value> {
    let client = context.client()?;
    let id = approval["id"].as_str().unwrap_or_default().to_string();
    if matches!(approval["stage"].as_str(), Some("waiting" | "running")) {
        eprintln!("This waits for your approval: open {}{}", client.server, approval["url"].as_str().unwrap_or_default());
        eprintln!("Waiting (it expires in ten minutes; tfile approvals wait {id} follows it later)…");
    }
    while matches!(approval["stage"].as_str(), Some("waiting" | "running")) {
        tokio::time::sleep(Duration::from_secs(2)).await;
        approval = client.json(&Request::get(format!("/api/approvals/{}", path_part(&id)?))).await?;
    }
    let error = |exit, code: &str, fallback: &str| Error::new(exit, code, approval["error"].as_str().unwrap_or(fallback).to_string());
    match approval["stage"].as_str() {
        Some("done") => Ok(approval["result"].clone()),
        Some("refused") => Err(error(Exit::Forbidden, "approval_refused", "It was refused in the browser: nothing changed")),
        Some("expired") => Err(error(Exit::Later, "approval_expired", "Nobody approved it within ten minutes: nothing changed. Run it again")),
        _ => Err(error(Exit::Failed, "approval_failed", "It didn't run")),
    }
}

/// What an operation answered
pub enum Outcome {
    /// JSON, or nothing (null)
    Answer(Value),
    /// The content of a file, to be fetched with this request (after every check and confirmation)
    File(Request),
}

/// Runs an operation of the server's description, as its command line asks
pub async fn operation(context: &Context, op: &Operation, matches: &ArgMatches) -> Result<()> {
    match perform(context, op, asked(op, matches)?, &Options::of(matches)).await? {
        Outcome::Answer(answer) => {
            if !answer.is_null() {
                print(&answer);
            }
        }
        Outcome::File(request) => transfer::save(context.client()?, &request, matches, None).await?,
    }
    Ok(())
}

/// Runs an operation: the items are looked up, the request is made, then shown (a dry run) or confirmed and sent; a
/// long task is followed and pages are gathered. The command line and `tfile mcp` both come here
/// A page of a list answered as a plain list (the accounts of the Control panel), as the other lists are: its items,
/// and where it goes on, after the last item's id when the page is full (`limit`: the page size asked for, when the
/// list takes `after`)
fn as_page(answer: Value, limit: Option<usize>) -> Value {
    let Value::Array(items) = answer else { return answer };
    let full = limit.is_some_and(|l| items.len() == l);
    let next = items.last().filter(|_| full).and_then(|last| match &last["id"] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    });
    json!({ "items": items, "next": next })
}

pub async fn perform(context: &Context, op: &Operation, mut asked: Asked, options: &Options) -> Result<Outcome> {
    let dry = options.dry_run;
    find_items(op, context, &mut asked.values, dry).await?;
    let replaces = options.on_conflict.as_deref() == Some("replace");
    let mut request = request(op, options, asked, dry)?;
    if dry {
        return Ok(Outcome::Answer(shown(context, &request)));
    }
    let client = context.client()?;
    // Names already taken are refused unless a choice is made: for each item (--on-conflict), or in --body
    if op.checks_conflicts
        && let Body::Json(body) = &request.body
        && body.get("resolutions").is_none()
    {
        let mut asked = json!({ "ids": body["ids"] });
        if let Some(folder) = body.get("dest_id") {
            asked["dest_id"] = folder.clone();
        }
        let taken = client.json(&Request::post("/api/nodes/conflicts", asked)).await?;
        if let Some(first) = taken.as_array().and_then(|t| t.first()) {
            let name = first["name"].as_str().unwrap_or_default();
            return Err(Error::new(Exit::Conflict, "conflict", format!("The destination already contains \"{name}\": choose --on-conflict keep or replace")));
        }
    }
    if op.destructive || replaces {
        agree(options.agreed, &format!("{}: {}", op.typed(), if replaces { "items with the same name go to the trash" } else { &op.summary }))?;
    }
    if op.file {
        return Ok(Outcome::File(request));
    }
    let mut answer = client.json(&request).await?;
    // What can't be undone waits for the token's owner (the server's approvals)
    if let Some(approval) = answer.get("approval").filter(|a| a["stage"] == "waiting").cloned() {
        answer = if options.no_wait || options.approvals_answered { json!({ "approval": approval }) } else { approved(context, approval).await? };
    }
    if op.job && answer.get("approval").is_none() {
        answer = follow(context, options, answer).await?;
    }
    // (a list that comes in pages as a plain list goes on after its last item)
    let limit = request.query.iter().find(|(k, _)| k == "limit").and_then(|(_, v)| v.parse::<usize>().ok()).filter(|_| op.field("after").is_some());
    if limit.is_some() && op.command.last().is_some_and(|w| w == "list") {
        answer = as_page(answer, limit);
    }
    if options.all {
        // Every further page, added to the first
        while let Some(next) = answer["next"].as_str().map(str::to_string) {
            request.query.retain(|(k, _)| k != "after");
            request.query.push(("after".into(), next.clone()));
            let mut page = as_page(client.json(&request).await?, limit);
            // (a list that doesn't take pages after all answers the same one again: the first was all of it)
            if page["next"].as_str() == Some(next.as_str()) {
                answer["next"] = Value::Null;
                break;
            }
            let more = page["items"].take();
            if let (Some(items), Value::Array(more)) = (answer["items"].as_array_mut(), more) {
                items.extend(more);
            }
            // What a page says about its own items (a search's snippets, by item) goes with them
            if let (Some(all), Value::Object(more)) = (answer["snippets"].as_object_mut(), page["snippets"].take()) {
                all.extend(more);
            }
            answer["next"] = page["next"].take();
        }
    }
    // A list is always an object, with where it goes on
    if op.command.last().is_some_and(|w| w == "list") && answer.is_array() {
        answer = json!({ "items": answer, "next": null });
    }
    Ok(Outcome::Answer(answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::Spec;

    fn names(spec: &[(&str, bool)]) -> Vec<(String, bool)> {
        spec.iter().map(|(n, m)| (n.to_string(), *m)).collect()
    }

    fn strings(all: &[&str]) -> Vec<String> {
        all.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_list_argument_takes_what_the_others_leave() {
        let moving = names(&[("ids", true), ("dest_id", false)]);
        assert_eq!(assign(&moving, strings(&["a", "b", "to"])).unwrap(), [("ids".to_string(), strings(&["a", "b"])), ("dest_id".to_string(), strings(&["to"]))]);
        assert!(assign(&moving, strings(&["a"])).is_err());
        assert!(assign(&moving, strings(&[])).is_err());
        let renaming = names(&[("id", false), ("name", false)]);
        assert!(assign(&renaming, strings(&["a"])).is_err());
        assert!(assign(&renaming, strings(&["a", "b", "c"])).is_err());
        assert_eq!(assign(&renaming, strings(&["a", "b"])).unwrap().len(), 2);
    }

    /// The request a command line makes, with its items shown as in a dry run
    async fn made(line: &[&str]) -> Result<Value> {
        let spec = Spec::built_in();
        let matches = command::build(&spec).try_get_matches_from(std::iter::once("tfile").chain(line.iter().copied())).map_err(|e| Error::usage(e.to_string()))?;
        let (mut words, mut leaf) = (Vec::new(), &matches);
        while let Some((word, next)) = leaf.subcommand() {
            words.push(word.to_string());
            leaf = next;
        }
        let op = spec.find(&words).expect("a generated command");
        let context = Context { client: None, space: "Team".into() };
        let mut asked = asked(op, leaf)?;
        find_items(op, &context, &mut asked.values, true).await?;
        let request = request(op, &Options::of(leaf), asked, true)?;
        Ok(shown(&context, &request))
    }

    #[tokio::test]
    async fn command_lines_become_requests() {
        let moving = made(&["files", "move", "id:a", "docs/b.txt", "/My files/to", "--on-conflict", "keep"]).await.unwrap();
        assert_eq!(moving["method"], "POST");
        assert_eq!(moving["path"], "/api/nodes/move");
        assert_eq!(moving["body"]["ids"], json!(["a", "<id of /Team/docs/b.txt>"]));
        assert_eq!(moving["body"]["dest_id"], "<id of /My files/to>");
        assert_eq!(moving["body"]["resolutions"]["a"], "keep");

        let search = made(&["files", "search", "q3 report", "--ext", "pdf", "--min-size", "5", "--in", "id:f"]).await.unwrap();
        // A search comes a page at a time, as a list does
        assert_eq!(search["query"], json!({ "q": "q3 report", "ext": "pdf", "min_size": "5", "in": "f", "limit": "50" }));

        let listing = made(&["files", "list"]).await.unwrap();
        assert_eq!(listing["path"], "/api/nodes/<id of /Team>/children");
        assert_eq!(listing["query"], json!({ "limit": "50" }));

        let folder = made(&["files", "folders", "create", "Reports/2026"]).await.unwrap();
        assert_eq!(folder["body"], json!({ "parent_id": "<id of /Team/Reports>", "name": "2026" }));

        let tags = made(&["files", "tags", "update", "id:a", "--add", "1,2"]).await.unwrap();
        assert_eq!(tags["body"], json!({ "ids": ["a"], "add": [1, 2] }));

        let whole = made(&["files", "rename-many", "--body", r#"{"items":[{"id":"a","name":"b"}]}"#]).await.unwrap();
        assert_eq!(whole["body"]["items"][0]["name"], "b");
        let restore = made(&["trash", "restore", "id:a", "b"]).await.unwrap();
        assert_eq!(restore["body"]["ids"], json!(["a", "b"]));
    }

    #[tokio::test]
    async fn mistakes_are_told_before_anything_is_sent() {
        for line in [
            &["files", "move", "id:a"][..],
            &["files", "get"],
            &["files", "rename", "id:a"],
            &["files", "search"],
            &["tags", "delete", "not-a-number"],
            &["files", "get", "id:a", "--limit", "5"],
            &["files", "get", "id:a", "--on-conflict", "keep"],
            &["files", "get", "id:a", "--body", "{}"],
            &["files", "move", "id:a", "id:b", "--if-version", "1"],
            &["files", "rename-many"],
            &["files", "move", "id:a", "id:b", "--body", "[1]"],
        ] {
            assert_eq!(made(line).await.unwrap_err().exit, Exit::Usage, "{line:?}");
        }
    }
}
