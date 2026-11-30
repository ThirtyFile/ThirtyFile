//! The operations a server offers, read from its API description (`GET /api/spec`). The commands are made from it, so
//! a newer server's operations show up without a newer `tfile`. A copy from this release stands in before sign-in.

use std::path::Path;

use serde_json::Value;

/// The description this release was built with
const BUILT_IN: &str = include_str!("../../server/openapi.json");

/// Commands written by hand: a server's description can't replace them
pub const OWN: [&str; 6] = ["auth", "cli", "schema", "version", "help", "mcp"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Text,
    Integer,
    Boolean,
    List(Box<Kind>),
    /// Anything else: given as JSON
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Path,
    Query,
    Body,
}

/// A value an operation reads
#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    pub place: Place,
    pub required: bool,
    pub kind: Kind,
    pub help: String,
}

#[derive(Debug, Clone)]
pub struct Operation {
    /// Its id in the description: `files.move`
    pub id: String,
    /// The words of the command: `["files", "move"]`
    pub command: Vec<String>,
    pub method: String,
    pub path: String,
    pub summary: String,
    pub permission: String,
    pub level: String,
    pub fields: Vec<Field>,
    /// The content type of a body that isn't JSON
    pub raw_body: Option<String>,
    /// Takes the header `x-base-version`
    pub versioned: bool,
    /// Answers with the content of a file
    pub file: bool,
    /// Answers with a long task to follow
    pub job: bool,
    pub positional: Vec<String>,
    pub items: Vec<String>,
    pub new_item: Option<(String, String)>,
    pub destructive: bool,
    /// Fields only a person sends, in the web interface: (field, why). A token sending one is refused
    pub browser_only_fields: Vec<(String, String)>,
    /// `/nodes/conflicts` tells beforehand which names are taken: asked unless told what to do about them, because the
    /// server itself would keep both for some changes
    pub checks_conflicts: bool,
}

impl Operation {
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// The command as it is typed
    pub fn typed(&self) -> String {
        format!("tfile {}", self.command.join(" "))
    }
}

/// What only a person does in the web interface: described so that a search can say where to do it, never run
#[derive(Debug, Clone)]
pub struct BrowserOnly {
    pub id: String,
    /// The words a command would have
    pub command: Vec<String>,
    pub method: String,
    pub path: String,
    pub summary: String,
    pub reason: String,
}

impl BrowserOnly {
    /// What a search, a description and a refusal say of it
    pub fn told(&self) -> String {
        format!("browser only: {}, do it in the web interface", self.reason)
    }
}

pub struct Spec {
    pub operations: Vec<Operation>,
    /// What only a person does in the web interface (`x-thirtyfile-browser-only`)
    pub browser_only: Vec<BrowserOnly>,
    /// The whole document, for `schema`
    pub document: Value,
}

/// The schema a `$ref` leads to, or the schema itself
fn resolve<'a>(document: &'a Value, schema: &'a Value) -> &'a Value {
    match schema["$ref"].as_str().and_then(|r| document.pointer(r.trim_start_matches('#'))) {
        Some(found) => found,
        None => schema,
    }
}

fn kind(document: &Value, schema: &Value, depth: u8) -> Kind {
    let schema = resolve(document, schema);
    if depth > 4 {
        return Kind::Json;
    }
    // "this or nothing"
    if let Some(any) = schema["anyOf"].as_array() {
        let some: Vec<&Value> = any.iter().filter(|s| s["type"] != "null").collect();
        return match some.as_slice() {
            [one] => kind(document, one, depth + 1),
            _ => Kind::Json,
        };
    }
    // One of a few words
    if schema["oneOf"].as_array().is_some_and(|all| all.iter().all(|s| s["const"].is_string())) {
        return Kind::Text;
    }
    let name = match &schema["type"] {
        Value::String(name) => name.as_str(),
        Value::Array(names) => names.iter().filter_map(Value::as_str).find(|n| *n != "null").unwrap_or_default(),
        _ => "",
    };
    match name {
        "string" => Kind::Text,
        "integer" => Kind::Integer,
        "boolean" => Kind::Boolean,
        "array" => Kind::List(Box::new(kind(document, &schema["items"], depth + 1))),
        _ => Kind::Json,
    }
}

/// Words of commands and names of fields become command-line syntax: anything unusual is left out
fn plain(text: &str, more: char) -> bool {
    !text.is_empty() && text.starts_with(|c: char| c.is_ascii_lowercase()) && text.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == more)
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

fn operation(document: &Value, path: &str, method: &str, described: &Value) -> Option<Operation> {
    let command: Vec<String> = described["x-thirtyfile-command"].as_str()?.split(' ').map(str::to_string).collect();
    if !path.starts_with("/api/") || !command.iter().all(|w| plain(w, '-')) || OWN.contains(&command[0].as_str()) {
        return None;
    }
    let text = |key: &str| described[key].as_str().unwrap_or_default().to_string();
    let mut fields = Vec::new();
    let mut versioned = false;
    for p in described["parameters"].as_array().into_iter().flatten() {
        let name = p["name"].as_str()?.to_string();
        let place = match p["in"].as_str()? {
            "path" => Place::Path,
            "query" => Place::Query,
            _ => {
                versioned |= name == "x-base-version";
                continue;
            }
        };
        let help = p["schema"]["description"].as_str().or(p["description"].as_str()).unwrap_or_default().to_string();
        fields.push(Field { name, place, required: p["required"] == true, kind: kind(document, &p["schema"], 0), help });
    }
    let content = &described["requestBody"]["content"];
    let mut raw_body = None;
    if let Some(schema) = content.get("application/json").map(|c| &c["schema"]) {
        let schema = resolve(document, schema);
        let required = texts(&schema["required"]);
        for (name, s) in schema["properties"].as_object().into_iter().flatten() {
            let help = s["description"].as_str().unwrap_or_default().to_string();
            fields.push(Field { name: name.clone(), place: Place::Body, required: required.contains(name), kind: kind(document, s, 0), help });
        }
    } else if let Some(content) = content.as_object() {
        raw_body = content.keys().next().cloned();
    }
    fields.retain(|f| plain(&f.name, '_'));
    let answers = described["responses"]["200"]["content"].as_object();
    let file = answers.is_some_and(|c| c.contains_key("application/octet-stream"));
    let job = described["responses"]["200"]["content"]["application/json"]["schema"]["$ref"] == "#/components/schemas/Job" && !command.starts_with(&["jobs".into()]);
    let arguments = &described["x-thirtyfile-arguments"];
    let new_item = arguments["newItem"]["folder"].as_str().zip(arguments["newItem"]["name"].as_str()).map(|(f, n)| (f.to_string(), n.to_string()));
    Some(Operation {
        id: described["operationId"].as_str().map(str::to_string).unwrap_or_else(|| command.join(".")),
        command,
        method: method.to_uppercase(),
        path: path.to_string(),
        summary: text("summary"),
        permission: text("x-thirtyfile-permission"),
        level: text("x-thirtyfile-level"),
        fields,
        raw_body,
        versioned,
        file,
        job,
        positional: texts(&arguments["positional"]),
        items: texts(&arguments["items"]),
        new_item,
        destructive: arguments["destructive"] == true,
        browser_only_fields: described["x-thirtyfile-browser-only-fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| Some((f["field"].as_str()?.to_string(), f["reason"].as_str().unwrap_or_default().to_string())))
            .collect(),
        checks_conflicts: described["x-thirtyfile-preview"] == "files.conflicts",
    })
}

impl Spec {
    pub fn parse(text: &str) -> Option<Spec> {
        let document: Value = serde_json::from_str(text).ok()?;
        let mut operations = Vec::new();
        for (path, methods) in document["paths"].as_object()? {
            for (method, described) in methods.as_object()? {
                operations.extend(operation(&document, path, method, described));
            }
        }
        operations.sort_by(|a, b| a.command.cmp(&b.command));
        operations.dedup_by(|a, b| a.command == b.command);
        let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().to_string();
        let browser_only = document["x-thirtyfile-browser-only"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| {
                let command: Vec<String> = b["command"].as_str()?.split(' ').map(str::to_string).collect();
                // (named like a command, but never one: one that is a command is left out)
                let plain_words = command.iter().all(|w| plain(w, '-')) && !operations.iter().any(|o| o.command == command);
                plain_words.then(|| BrowserOnly {
                    id: text(b, "id"),
                    command,
                    method: text(b, "method"),
                    path: text(b, "path"),
                    summary: text(b, "summary"),
                    reason: text(b, "reason"),
                })
            })
            .collect();
        // A server without argument details (or with nothing to offer) isn't one whose description commands come from
        (!operations.is_empty()).then_some(Spec { operations, browser_only, document })
    }

    pub fn built_in() -> Spec {
        Spec::parse(BUILT_IN).expect("the built-in description is checked by the tests")
    }

    /// The server's description kept for a profile, else the built-in one
    pub fn for_profile(config_dir: &Path, profile: Option<&str>) -> Spec {
        profile.and_then(|p| std::fs::read_to_string(config_dir.join(cached(p))).ok()).and_then(|t| Spec::parse(&t)).unwrap_or_else(Spec::built_in)
    }

    pub fn find(&self, words: &[String]) -> Option<&Operation> {
        self.operations.iter().find(|o| o.command == words)
    }

    /// The operation with this id: `files.move`
    pub fn by_id(&self, id: &str) -> Option<&Operation> {
        self.operations.iter().find(|o| o.id == id)
    }

    /// What only a person does in the browser, by its words or its id
    pub fn browser_only(&self, words: &[String]) -> Option<&BrowserOnly> {
        self.browser_only.iter().find(|b| b.command == words || (words.len() == 1 && b.id == words[0]))
    }
}

/// Where a profile's description is kept, below the configuration folder
pub fn cached(profile: &str) -> String {
    // (profile names are checked when they are made: letters, digits, - and _)
    format!("spec/{profile}.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op<'a>(spec: &'a Spec, words: &str) -> &'a Operation {
        let words: Vec<String> = words.split(' ').map(str::to_string).collect();
        spec.find(&words).unwrap_or_else(|| panic!("no command {words:?}"))
    }

    #[test]
    fn the_built_in_description_makes_the_file_commands() {
        let spec = Spec::built_in();
        assert!(spec.operations.len() > 40);
        let moving = op(&spec, "files move");
        assert_eq!((moving.method.as_str(), moving.path.as_str(), moving.job), ("POST", "/api/nodes/move", true));
        assert_eq!(moving.positional, ["ids", "dest_id"]);
        assert_eq!(moving.field("ids").unwrap().kind, Kind::List(Box::new(Kind::Text)));
        assert_eq!(moving.field("dest_id").unwrap().kind, Kind::Text);
        assert_eq!(moving.field("resolutions").unwrap().kind, Kind::Json);
        let search = op(&spec, "files search");
        assert_eq!(search.field("q").map(|f| (f.required, f.place)), Some((true, Place::Query)));
        assert_eq!(search.field("min_size").unwrap().kind, Kind::Integer);
        assert!(op(&spec, "files trash").destructive);
        assert!(op(&spec, "files content update").versioned);
        assert_eq!(op(&spec, "files content update").raw_body.as_deref(), Some("application/octet-stream"));
        assert!(op(&spec, "files versions download").file);
        assert!(!op(&spec, "jobs get").job, "asking for a task shows it as it is");
        assert_eq!(op(&spec, "files folders create").new_item, Some(("parent_id".into(), "name".into())));
        assert_eq!(op(&spec, "trash empty").level, "approval");
        assert_eq!(spec.by_id("files.folders.create").map(|o| o.command.join(" ")).as_deref(), Some("files folders create"));
        for words in ["files move", "files copy", "trash restore"] {
            assert!(op(&spec, words).checks_conflicts, "{words}");
        }
        // What only a person does in the browser is described, never a command; so are the fields only it sends
        let email = spec.browser_only(&["settings".into(), "email".into(), "update".into()]).unwrap();
        assert_eq!((email.method.as_str(), email.path.as_str()), ("PUT", "/api/admin/email"));
        assert!(email.told().starts_with("browser only: ") && email.told().ends_with(", do it in the web interface"));
        assert!(spec.find(&email.command).is_none());
        assert!(op(&spec, "users create").browser_only_fields.iter().any(|(field, _)| field == "password"));
    }

    #[test]
    fn a_description_cant_replace_own_commands_or_reach_outside_the_api() {
        let text = r#"{"paths": {
            "/api/x": {"get": {"x-thirtyfile-command": "auth list"}},
            "/metrics": {"get": {"x-thirtyfile-command": "metrics get"}},
            "/api/y": {"get": {"x-thirtyfile-command": "files; rm"}},
            "/api/z": {"get": {"x-thirtyfile-command": "files peek", "parameters": [{"in": "query", "name": "--force", "schema": {"type": "string"}}]}}
        }}"#;
        let spec = Spec::parse(text).unwrap();
        assert_eq!(spec.operations.len(), 1);
        assert_eq!(spec.operations[0].command, ["files", "peek"]);
        assert!(spec.operations[0].fields.is_empty());
        assert!(Spec::parse("{}").is_none() && Spec::parse("not json").is_none());
    }
}
