//! Finding out what there is: `cli search` looks for a command by a task, `schema` describes one. Both work without
//! signing in.

use serde_json::{Map, Value, json};

use crate::{
    command,
    error::{Error, Exit, Result},
    spec::Spec,
};

/// Words people use for what a command calls otherwise
const ALSO: [(&str, &str); 14] = [
    ("remove", "trash"),
    ("delete", "trash"),
    ("erase", "trash"),
    ("find", "search"),
    ("ls", "list"),
    ("show", "get"),
    ("info", "get"),
    ("mkdir", "folders"),
    ("directory", "folders"),
    ("fetch", "download"),
    ("send", "upload"),
    ("zip", "archive"),
    ("unzip", "extract"),
    ("undelete", "restore"),
];

/// Words that say nothing about a task
const COMMON: [&str; 12] = ["a", "an", "the", "to", "of", "in", "on", "my", "all", "and", "for", "from"];

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| !w.is_empty() && !COMMON.contains(&w.as_str()))
        // (files and file are the same word here)
        .map(|w| if w.len() > 3 { w.trim_end_matches('s').to_string() } else { w })
        .collect()
}

/// At most five commands for a task, the likeliest first. What only a person does in the web interface is found too, and
/// says so: it is no command
pub fn search(spec: &Spec, task: &str) -> Value {
    let mut all = command::own_summaries();
    all.extend(spec.operations.iter().map(|o| (o.command.join(" "), o.summary.clone())));
    all.extend(spec.browser_only.iter().map(|b| (b.command.join(" "), b.summary.clone())));
    all.sort();
    all.dedup_by(|a, b| a.0 == b.0);
    ranked(all, task)
        .into_iter()
        .take(5)
        .map(|(command, summary)| {
            let words: Vec<String> = command.split(' ').map(str::to_string).collect();
            match spec.browser_only(&words).filter(|_| spec.find(&words).is_none()) {
                Some(b) => json!({ "command": format!("tfile {command}"), "summary": summary, "browser_only": b.told() }),
                None => json!({ "command": format!("tfile {command}"), "summary": summary }),
            }
        })
        .collect()
}

/// The operations of the description for a task, the likeliest first (`tfile mcp`'s search)
pub fn operations<'a>(spec: &'a Spec, task: &str) -> Vec<&'a crate::spec::Operation> {
    let all = spec.operations.iter().map(|o| (o.command.join(" "), o.summary.clone())).collect();
    ranked(all, task).into_iter().filter_map(|(command, _)| spec.operations.iter().find(|o| o.command.join(" ") == command)).collect()
}

/// What only a person does in the web interface that has to do with a task, the likeliest first
pub fn browser_only<'a>(spec: &'a Spec, task: &str) -> Vec<&'a crate::spec::BrowserOnly> {
    let all = spec.browser_only.iter().map(|b| (b.command.join(" "), b.summary.clone())).collect();
    ranked(all, task).into_iter().filter_map(|(command, _)| spec.browser_only.iter().find(|b| b.command.join(" ") == command)).collect()
}

/// The commands, as `(words, summary)`, that have something to do with a task, the likeliest first
fn ranked(all: Vec<(String, String)>, task: &str) -> Vec<(String, String)> {
    let asked = words(task);
    let also: Vec<String> = asked.iter().filter_map(|w| ALSO.iter().find(|(from, _)| words(from).first() == Some(w))).flat_map(|(_, to)| words(to)).collect();
    let mut scored: Vec<(u32, String, String)> = all
        .into_iter()
        .filter_map(|(command, summary)| {
            let (name, about) = (words(&command), words(&summary));
            let score: u32 = asked
                .iter()
                .map(|w| 4 * u32::from(name.contains(w)) + 2 * u32::from(about.contains(w)))
                .chain(also.iter().map(|w| 3 * u32::from(name.contains(w)) + u32::from(about.contains(w))))
                .sum();
            (score > 0).then_some((score, command, summary))
        })
        .collect();
    // Among equals the shorter command is the plainer one
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.len().cmp(&b.1.len())).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, command, summary)| (command, summary)).collect()
}

/// A schema with what it refers to written out
fn expand(document: &Value, value: &Value, depth: u8) -> Value {
    match value {
        Value::Object(fields) => {
            if let Some(found) = fields.get("$ref").and_then(Value::as_str).and_then(|r| document.pointer(r.trim_start_matches('#')))
                && depth < 4
            {
                return expand(document, found, depth + 1);
            }
            Value::Object(fields.iter().map(|(k, v)| (k.clone(), expand(document, v, depth))).collect::<Map<_, _>>())
        }
        Value::Array(items) => Value::Array(items.iter().map(|v| expand(document, v, depth)).collect()),
        other => other.clone(),
    }
}

pub fn schema(spec: &Spec, command: &[String]) -> Result<Value> {
    // "files move" and files move are the same
    let words: Vec<String> = command.iter().flat_map(|w| w.split_whitespace()).filter(|w| *w != "tfile").map(str::to_string).collect();
    if let Some(b) = spec.browser_only(&words).filter(|_| spec.find(&words).is_none()) {
        return Ok(json!({
            "command": format!("tfile {}", b.command.join(" ")),
            "summary": b.summary,
            "method": b.method,
            "path": b.path,
            "browser_only": b.told(),
        }));
    }
    let op = spec.find(&words).ok_or_else(|| {
        Error::new(
            Exit::NotFound,
            "unknown_command",
            format!("The server describes no command \"{}\" (try: tfile cli search \"{}\")", words.join(" "), words.join(" ")),
        )
    })?;
    let described = &spec.document["paths"][&op.path][op.method.to_lowercase()];
    let arguments: Vec<String> = command::arguments(op).into_iter().map(|(name, many)| if many { format!("{name}...") } else { name }).collect();
    let flags: Map<String, Value> = op.fields.iter().map(|f| (f.name.clone(), command::flag(&f.name).into())).collect();
    let mut out = json!({
        "command": op.typed(),
        "summary": op.summary,
        "method": op.method,
        "path": op.path,
        "permission": op.permission,
        "level": op.level,
        "destructive": op.destructive,
        "arguments": arguments,
        "items": op.items,
        "flags": flags,
        "parameters": expand(&spec.document, &described["parameters"], 0),
        "request_body": expand(&spec.document, &described["requestBody"], 0),
        "response": expand(&spec.document, &described["responses"]["200"], 0),
    });
    if !op.browser_only_fields.is_empty() {
        let fields: Map<String, Value> =
            op.browser_only_fields.iter().map(|(field, reason)| (field.clone(), format!("browser only: {reason}, do it in the web interface").into())).collect();
        out["browser_only_fields"] = fields.into();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(task: &str) -> String {
        search(&Spec::built_in(), task)[0]["command"].as_str().unwrap_or_default().to_string()
    }

    #[test]
    fn tasks_find_their_commands() {
        assert_eq!(first("search for files by name"), "tfile files search");
        assert_eq!(first("move a file into a folder"), "tfile files move");
        assert_eq!(first("download a file"), "tfile files download");
        assert_eq!(first("upload files"), "tfile files upload");
        assert_eq!(first("create a folder"), "tfile files folders create");
        assert_eq!(first("mcp server"), "tfile mcp");
        let found = search(&Spec::built_in(), "delete a file");
        assert!(found.as_array().unwrap().iter().any(|f| f["command"] == "tfile files trash"), "{found}");
        assert!(found.as_array().unwrap().len() <= 5);
        assert_eq!(search(&Spec::built_in(), "qqqqq"), json!([]));
    }

    #[test]
    fn a_schema_says_what_a_command_needs() {
        let words = vec!["files".to_string(), "move".to_string()];
        let out = schema(&Spec::built_in(), &words).unwrap();
        assert_eq!((out["permission"].as_str(), out["level"].as_str()), (Some("files.write"), Some("direct")));
        assert_eq!(out["arguments"], json!(["ids...", "dest_id"]));
        assert!(out["request_body"]["content"]["application/json"]["schema"]["properties"]["ids"].is_object(), "{out}");
        assert_eq!(schema(&Spec::built_in(), &["files move".to_string()]).unwrap()["command"], "tfile files move");
        assert_eq!(schema(&Spec::built_in(), &["nothing".to_string()]).unwrap_err().exit, Exit::NotFound);
    }

    #[test]
    fn what_only_the_browser_does_is_found_and_described_as_such() {
        let found = search(&Spec::built_in(), "change the email server settings");
        let email = found.as_array().unwrap().iter().find(|f| f["command"] == "tfile settings email update").cloned().unwrap_or_default();
        assert!(email["browser_only"].as_str().unwrap_or_default().starts_with("browser only: it affects sign-in"), "{found}");
        let out = schema(&Spec::built_in(), &["settings email update".to_string()]).unwrap();
        assert_eq!((out["method"].as_str(), out["path"].as_str()), (Some("PUT"), Some("/api/admin/email")));
        assert!(out["browser_only"].as_str().unwrap().ends_with(", do it in the web interface"), "{out}");
        // A command with fields only the browser sends says which
        let out = schema(&Spec::built_in(), &["users".to_string(), "create".to_string()]).unwrap();
        assert!(out["browser_only_fields"]["password"].as_str().unwrap().starts_with("browser only: "), "{out}");
        assert_eq!(out["level"], "approval");
    }
}
