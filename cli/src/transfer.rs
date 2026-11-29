//! Downloading to a file or the screen, and uploading with the tus protocol the server speaks.

use std::{
    io::{IsTerminal, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use clap::ArgMatches;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::{
    client::{Body, Client, Request, path_part, unreachable},
    error::{Error, Exit, Result},
    paths,
    run::{self, Context},
};

/// The part of a file sent at once
const CHUNK: usize = 8 * 1024 * 1024;
/// Times in a row a part may fail before the upload is given up
const TRIES: u32 = 5;

/// Whether a name the server gave can be a file's name in the folder asked for, and only that
pub fn safe_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    // Windows reads these as devices, wherever they are
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit()));
    !name.is_empty() && name != "." && name != ".." && !name.chars().any(|c| matches!(c, '/' | '\\' | ':') || c.is_control()) && !(cfg!(windows) && device)
}

/// Writes the content a request answers to `--output` (or to stdout), a file only once all of it has arrived
pub async fn save(client: &Client, request: &Request, matches: &ArgMatches, name: Option<&str>) -> Result<()> {
    let output = run::text(matches, "output");
    let target: Option<PathBuf> = match output {
        Some("-") => None,
        None if std::io::stdout().is_terminal() => return Err(Error::usage("Say where the file goes: --output <file or folder> (or - for the screen)")),
        None => None,
        Some(given) if Path::new(given).is_dir() => match name.filter(|n| safe_name(n)) {
            Some(name) => Some(Path::new(given).join(name)),
            None => return Err(Error::usage("Name the file to write, not only a folder")),
        },
        Some(given) => Some(PathBuf::from(given)),
    };
    if let Some(target) = &target
        && target.exists()
        && !run::flag(matches, "force")
    {
        return Err(Error::new(Exit::Conflict, "exists", format!("{} is already there: add --force to replace it", target.display())));
    }
    let mut answer = client.send(request).await?;
    let Some(target) = target else {
        let mut out = std::io::stdout().lock();
        while let Some(chunk) = answer.chunk().await.map_err(unreachable)? {
            out.write_all(&chunk)?;
        }
        out.flush()?;
        return Ok(());
    };
    let mut staged = target.clone().into_os_string();
    staged.push(format!(".{}.part", std::process::id()));
    let staged = PathBuf::from(staged);
    let written: Result<u64> = async {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&staged)?;
        let mut bytes = 0;
        while let Some(chunk) = answer.chunk().await.map_err(unreachable)? {
            file.write_all(&chunk)?;
            bytes += chunk.len() as u64;
        }
        file.sync_all()?;
        Ok(bytes)
    }
    .await;
    match written.and_then(|bytes| std::fs::rename(&staged, &target).map(|()| bytes).map_err(Error::from)) {
        Ok(bytes) => {
            run::print(&json!({ "path": target.to_string_lossy(), "bytes": bytes }));
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&staged);
            Err(e)
        }
    }
}

/// `files download`: a file as it is, a folder as a ZIP file
pub async fn download(context: &Context, matches: &ArgMatches) -> Result<()> {
    let item = run::text(matches, "item").unwrap_or_default();
    if run::flag(matches, "dry-run") {
        let path = match paths::item(item, &context.space)? {
            paths::Item::Id(id) => id,
            paths::Item::Path(path) => format!("<id of {path}>"),
        };
        run::print(&run::shown(context, &Request::get(format!("/api/files/{path}/content"))));
        return Ok(());
    }
    let client = context.client()?;
    let id = paths::id(client, item, &context.space).await?;
    let info = client.json(&Request::get(format!("/api/nodes/{}", path_part(&id)?))).await?;
    let name = info["node"]["name"].as_str().unwrap_or_default().to_string();
    if info["node"]["kind"] == "folder" {
        let mut request = Request::get("/api/download");
        request.query.push(("ids".into(), id));
        return save(client, &request, matches, Some(&format!("{name}.zip"))).await;
    }
    save(client, &Request::get(format!("/api/files/{}/content", path_part(&id)?)), matches, Some(&name)).await
}

fn metadata(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(key, value)| format!("{key} {}", STANDARD.encode(value))).collect::<Vec<_>>().join(",")
}

fn tus(request: &mut Request) {
    request.headers.push(("tus-resumable".into(), "1.0.0".into()));
}

fn header(answer: &reqwest::Response, name: &str) -> Option<String> {
    answer.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
}

/// Sends one file; the answer is the id of the file it became
async fn send(client: &Client, file: &Path, size: u64, name: &str, folder: &str, on_conflict: &str) -> Result<String> {
    let mut create = Request { method: "POST".into(), ..Request::get("/api/uploads") };
    tus(&mut create);
    create.headers.push(("upload-length".into(), size.to_string()));
    create.headers.push(("upload-metadata".into(), metadata(&[("filename", name), ("parentId", folder), ("onConflict", on_conflict)])));
    let answer = client.send(&create).await?;
    if let Some(id) = header(&answer, "x-node-id") {
        return Ok(id);
    }
    let location =
        header(&answer, "location").filter(|l| l.starts_with("/api/uploads/")).ok_or_else(|| Error::failed("The server didn't say where to send the file"))?;
    let mut handle = tokio::fs::File::open(file).await?;
    let (mut offset, mut failed) = (0u64, 0u32);
    loop {
        let length = (size - offset).min(CHUNK as u64) as usize;
        let mut chunk = vec![0; length];
        handle.seek(SeekFrom::Start(offset)).await?;
        handle.read_exact(&mut chunk).await.map_err(|e| Error::failed(format!("{} changed while it was uploaded: {e}", file.display())))?;
        let mut part = Request { method: "PATCH".into(), body: Body::Bytes(chunk, "application/offset+octet-stream".into()), ..Request::get(location.clone()) };
        tus(&mut part);
        part.headers.push(("upload-offset".into(), offset.to_string()));
        match client.send(&part).await {
            Ok(answer) => {
                if let Some(id) = header(&answer, "x-node-id") {
                    return Ok(id);
                }
                let next = header(&answer, "upload-offset").and_then(|v| v.parse::<u64>().ok());
                let Some(next) = next.filter(|n| *n > offset && *n < size) else { return Err(Error::failed("The server didn't take the next part of the file")) };
                (offset, failed) = (next, 0);
            }
            // The connection broke, the server is busy, or it has another idea of how much arrived: ask, and go on
            Err(e) if failed < TRIES && (e.exit == Exit::Later || e.status.is_none_or(|s| s >= 500 && s != 507) || e.status == Some(409)) => {
                failed += 1;
                tokio::time::sleep(Duration::from_secs(1 << failed.min(4))).await;
                let mut ask = Request { method: "HEAD".into(), ..Request::get(location.clone()) };
                tus(&mut ask);
                match client.send(&ask).await {
                    Ok(answer) => {
                        if let Some(id) = header(&answer, "x-node-id") {
                            return Ok(id);
                        }
                        if let Some(arrived) = header(&answer, "upload-offset").and_then(|v| v.parse::<u64>().ok()).filter(|a| *a < size) {
                            offset = arrived;
                        }
                    }
                    Err(e) if e.exit == Exit::Later => {}
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// `files upload <file>... <folder>`
pub async fn upload(context: &Context, matches: &ArgMatches) -> Result<()> {
    let mut arguments = run::texts(matches, "arguments");
    if arguments.len() < 2 {
        return Err(Error::usage("Give the files to upload, then the folder: tfile files upload <FILE>... <FOLDER>"));
    }
    let folder = arguments.pop().unwrap_or_default();
    // Every file is looked at before the first is sent
    let mut files = Vec::new();
    for given in &arguments {
        let path = PathBuf::from(given);
        let found = std::fs::metadata(&path).map_err(|e| Error::new(Exit::Usage, "io", format!("{given}: {e}")))?;
        if !found.is_file() {
            return Err(Error::usage(format!("{given} isn't a file (folders can't be uploaded yet)")));
        }
        let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| Error::usage(format!("{given}: the name isn't text")))?.to_string();
        files.push((path, name, found.len()));
    }
    let on_conflict = run::text(matches, "on-conflict").unwrap_or("fail");
    if run::flag(matches, "dry-run") {
        let planned: Vec<Value> = files.iter().map(|(path, name, size)| json!({ "file": path.to_string_lossy(), "name": name, "bytes": size })).collect();
        run::print(&json!({ "dry_run": true, "method": "POST", "path": "/api/uploads", "folder": folder, "on_conflict": on_conflict, "files": planned }));
        return Ok(());
    }
    let client = context.client()?;
    let folder = paths::id(client, &folder, &context.space).await?;
    if on_conflict == "fail" {
        let names: Vec<&String> = files.iter().map(|(_, name, _)| name).collect();
        let taken = client.json(&Request::post("/api/nodes/conflicts", json!({ "dest_id": folder, "names": names }))).await?;
        if let Some(first) = taken.as_array().and_then(|t| t.first()) {
            let name = first["name"].as_str().unwrap_or_default();
            return Err(Error::new(Exit::Conflict, "conflict", format!("The folder already contains \"{name}\": choose --on-conflict keep or replace")));
        }
    }
    if on_conflict == "replace" {
        run::confirm(matches, "tfile files upload: files with the same name get the new content")?;
    }
    // (the server keeps both unless told to replace)
    let choice = if on_conflict == "replace" { "replace" } else { "keep" };
    let mut done = Vec::new();
    for (path, name, size) in &files {
        match send(client, path, *size, name, &folder, choice).await {
            Ok(id) => done.push(json!({ "id": id, "file": path.to_string_lossy(), "bytes": size })),
            Err(mut e) => {
                if !done.is_empty() {
                    run::print(&json!({ "items": done, "next": null }));
                    e.message = format!("{} of {} files were uploaded; \"{name}\" failed: {}", done.len(), files.len(), e.message);
                    e.exit = Exit::Partial;
                }
                return Err(e);
            }
        }
    }
    run::print(&json!({ "items": done, "next": null }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_names_become_files() {
        for fine in ["a.txt", "report (1).docx", "報告.pdf", ".gitignore", "console.log"] {
            assert!(safe_name(fine), "{fine}");
        }
        for refused in ["", ".", "..", "a/b", "..\\x", "C:x", "a\nb"] {
            assert!(!safe_name(refused), "{refused:?}");
        }
        assert_eq!(safe_name("nul.txt"), !cfg!(windows));
        assert_eq!(safe_name("COM1"), !cfg!(windows));
    }

    #[test]
    fn upload_metadata_is_base64() {
        assert_eq!(metadata(&[("filename", "a.txt"), ("parentId", "f1")]), "filename YS50eHQ=,parentId ZjE=");
    }
}
