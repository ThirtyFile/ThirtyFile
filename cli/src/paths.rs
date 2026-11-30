//! How items are named: `id:<id>`, an absolute path (`/My files/Reports`), or a path relative to a space. With an API
//! token limited to a folder, relative paths start in that folder instead.

use serde_json::{Value, json};

use crate::{
    client::{Client, Request},
    error::{Error, Exit, Result},
};

/// The space relative paths start in when nothing else says
pub const DEFAULT_SPACE: &str = "My files";

#[derive(Debug, PartialEq, Eq)]
pub enum Item {
    Id(String),
    /// From the top, as the server reads it
    Path(String),
}

pub fn item(text: &str, space: &str) -> Result<Item> {
    if let Some(id) = text.strip_prefix("id:") {
        if id.is_empty() {
            return Err(Error::usage("Give an id after id:"));
        }
        return Ok(Item::Id(id.to_string()));
    }
    if text.starts_with(['/', '\\']) {
        return Ok(Item::Path(text.to_string()));
    }
    let relative = text.trim_start_matches("./");
    Ok(Item::Path(match relative {
        "" => return Err(Error::usage("An item can't be named by nothing: use . for the space itself")),
        "." => format!("/{space}"),
        relative => format!("/{space}/{relative}"),
    }))
}

/// The id of the item a person named
pub async fn id(client: &Client, text: &str, space: &str) -> Result<String> {
    let mut path = match item(text, space)? {
        Item::Id(id) => return Ok(id),
        Item::Path(path) => path,
    };
    let mut body = json!({ "path": path });
    if !text.starts_with(['/', '\\'])
        && let Some(folder) = client.token_folder().await?
    {
        let relative = text.trim_start_matches("./");
        if relative == "." {
            return Ok(folder);
        }
        path = relative.to_string();
        body = json!({ "from": folder, "path": relative });
    }
    let found = client.json(&Request::post("/api/nodes/find", body)).await.map_err(|mut e| {
        if e.exit == Exit::NotFound {
            e.message = format!("Nothing was found at \"{path}\"");
        }
        e
    })?;
    match &found["id"] {
        Value::String(id) => Ok(id.clone()),
        _ => Err(Error::usage(format!("\"{path}\" is a list of spaces, not a folder: name one below it"))),
    }
}

/// A new item's path as its folder and its name
pub fn split_new(text: &str) -> Result<(String, String)> {
    let trimmed = text.trim_end_matches(['/', '\\']);
    let (folder, name) = match trimmed.rfind(['/', '\\']) {
        Some(0) => return Err(Error::usage(format!("\"{text}\" would be a space: give a path inside one"))),
        Some(at) => (&trimmed[..at], &trimmed[at + 1..]),
        None => (".", trimmed),
    };
    if name.is_empty() || name == "." || name == ".." || name.starts_with("id:") {
        return Err(Error::usage(format!("\"{text}\" doesn't name a new item")));
    }
    Ok((folder.to_string(), name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_ids_or_paths_from_a_space() {
        assert_eq!(item("id:abc", "My files").unwrap(), Item::Id("abc".into()));
        assert_eq!(item("/Team/Reports", "My files").unwrap(), Item::Path("/Team/Reports".into()));
        assert_eq!(item("Reports/2026", "Team").unwrap(), Item::Path("/Team/Reports/2026".into()));
        assert_eq!(item("./Reports", "Team").unwrap(), Item::Path("/Team/Reports".into()));
        assert_eq!(item(".", "Team").unwrap(), Item::Path("/Team".into()));
        assert!(item("id:", "Team").is_err() && item("", "Team").is_err());
    }

    #[test]
    fn a_new_items_path_is_its_folder_and_name() {
        assert_eq!(split_new("/My files/Reports/2026").unwrap(), ("/My files/Reports".into(), "2026".into()));
        assert_eq!(split_new("Reports/2026/").unwrap(), ("Reports".into(), "2026".into()));
        assert_eq!(split_new("2026").unwrap(), (".".into(), "2026".into()));
        assert_eq!(split_new("id:abc/new").unwrap(), ("id:abc".into(), "new".into()));
        for refused in ["/My files", "/", "a/..", ".", "id:abc"] {
            assert!(split_new(refused).is_err(), "{refused}");
        }
    }
}
