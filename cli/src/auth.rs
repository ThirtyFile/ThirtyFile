//! `tfile auth`: profiles and their tokens.

use std::{
    io::IsTerminal,
    path::{Path, PathBuf},
};

use clap::ArgMatches;
use serde_json::{Value, json};

use crate::{
    client::{Client, Request},
    config::{self, Config, Connection, Env, Profile},
    error::{Error, Exit, Result},
    run,
    spec::{self, Spec},
};

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(Error::usage("A profile's name is up to 64 letters, digits, - and _"));
    }
    Ok(())
}

/// The token, pasted at a prompt that doesn't show it, or read from stdin. Never an argument: those show up in the
/// shell's history and in the list of processes
fn read_token() -> Result<String> {
    let token = if std::io::stdin().is_terminal() {
        rpassword::prompt_password("Paste the API token (it isn't shown): ")?
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        line
    };
    let token = token.trim().to_string();
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_graphic()) {
        return Err(Error::usage("That isn't a token. Make one in the web interface under API tokens in the account menu"));
    }
    Ok(token)
}

/// Keeps the server's description of its operations for a profile; an older server without one leaves the built-in one
async fn keep_description(client: &Client, dir: &Path, profile: &str) -> Result<()> {
    match client.json(&Request::get("/api/spec")).await {
        Ok(document) => {
            let text = document.to_string();
            if Spec::parse(&text).is_some() {
                config::write_private(dir, &spec::cached(profile), text.as_bytes())?;
            }
            Ok(())
        }
        Err(e) if e.exit == Exit::NotFound => {
            let _ = std::fs::remove_file(dir.join(spec::cached(profile)));
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Signs a profile in: checks the token against the server, then saves it
async fn sign_in(dir: &Path, config: &mut Config, name: &str, matches: &ArgMatches) -> Result<()> {
    check_name(name)?;
    let known = config.profiles.get(name);
    let server = match run::text(matches, "server") {
        Some(given) => config::server_address(given)?,
        None => match known {
            Some(profile) => config::server_address(&profile.server)?,
            None => return Err(Error::usage("Say which server: --server https://your.server")),
        },
    };
    let single_user = run::flag(matches, "no-token");
    let token = if single_user { None } else { Some(read_token()?) };
    let space = run::text(matches, "space").map(str::to_string).or_else(|| known.and_then(|p| p.space.clone()));
    let client = Client::new(&Connection { server: server.clone(), token: token.clone(), profile: None, space: None })?;
    let me = client.json(&Request::get("/api/auth/me")).await.map_err(|mut e| {
        if e.exit == Exit::Auth {
            e.message = "The server doesn't accept this token".into();
        }
        e
    })?;
    keep_description(&client, dir, name).await?;
    config.profiles.insert(name.to_string(), Profile { server: server.clone(), token, single_user, space });
    config.default.get_or_insert_with(|| name.to_string());
    config.save(dir)?;
    run::print(&json!({ "profile": name, "server": server, "username": me["username"] }));
    Ok(())
}

/// The folder a command names (this one when it names none), written the same way however it was typed
fn folder(matches: &ArgMatches, here: &Path) -> Result<PathBuf> {
    let given = run::text(matches, "folder").map(PathBuf::from).unwrap_or_else(|| here.to_path_buf());
    // The same form as the current folder is read in (std::env::current_dir gives no \\?\ prefix on Windows)
    let absolute = if given.is_absolute() { given } else { here.join(given) };
    if !absolute.is_dir() {
        return Err(Error::usage(format!("{} isn't a folder", absolute.display())));
    }
    Ok(absolute.components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect())
}

pub async fn command(name: &str, matches: &ArgMatches, env: &Env, dir: &Path, here: &Path) -> Result<()> {
    let mut config = Config::load(dir)?;
    // With a token in the environment, commands don't use profiles: changing them would only confuse
    if env.token.is_some() && matches!(name, "create" | "activate" | "deactivate" | "delete") {
        return Err(Error::usage("THIRTYFILE_TOKEN is set, so profiles aren't used: unset it first"));
    }
    let named = || run::text(matches, "name").unwrap_or_default().to_string();
    let unknown = |name: &str| Error::new(Exit::NotFound, "unknown_profile", format!("There is no profile \"{name}\""));
    let selected = |config: &Config| run::text(matches, "profile").map(str::to_string).or_else(|| env.profile.clone()).or_else(|| config.default.clone());
    match name {
        "login" => {
            let name = selected(&config).unwrap_or_else(|| "default".into());
            sign_in(dir, &mut config, &name, matches).await
        }
        "create" => {
            let name = named();
            if config.profiles.contains_key(&name) {
                return Err(Error::new(Exit::Conflict, "exists", format!("There is a profile \"{name}\" already: tfile auth login --profile {name}")));
            }
            sign_in(dir, &mut config, &name, matches).await
        }
        "activate" => {
            let name = named();
            if !config.profiles.contains_key(&name) {
                return Err(unknown(&name));
            }
            let folder = folder(matches, here)?.to_string_lossy().into_owned();
            config.folders.insert(folder.clone(), name.clone());
            config.save(dir)?;
            run::print(&json!({ "profile": name, "folder": folder }));
            Ok(())
        }
        "deactivate" => {
            let folder = folder(matches, here)?.to_string_lossy().into_owned();
            let was = config.folders.remove(&folder);
            config.save(dir)?;
            run::print(&json!({ "profile": was, "folder": folder }));
            Ok(())
        }
        "delete" => {
            let name = named();
            run::confirm(matches, &format!("tfile auth delete: the profile \"{name}\" and its token are removed from this computer"))?;
            if config.profiles.remove(&name).is_none() {
                return Err(unknown(&name));
            }
            config.folders.retain(|_, p| *p != name);
            if config.default.as_deref() == Some(&name) {
                config.default = config.profiles.keys().next().cloned();
            }
            let _ = std::fs::remove_file(dir.join(spec::cached(&name)));
            config.save(dir)?;
            run::print(&json!({ "deleted": name }));
            Ok(())
        }
        "list" => {
            // (never the tokens)
            let items: Vec<Value> = config
                .profiles
                .iter()
                .map(|(name, p)| {
                    let folders: Vec<&String> = config.folders.iter().filter(|(_, p)| *p == name).map(|(f, _)| f).collect();
                    let signed_in = p.token.is_some() || p.single_user;
                    json!({ "name": name, "server": p.server, "signed_in": signed_in, "default": config.default.as_ref() == Some(name), "folders": folders })
                })
                .collect();
            run::print(&json!({ "items": items, "next": null }));
            Ok(())
        }
        "logout" => {
            let name = selected(&config).ok_or_else(|| Error::usage("There is no profile to sign out"))?;
            let profile = config.profiles.get_mut(&name).ok_or_else(|| unknown(&name))?;
            (profile.token, profile.single_user) = (None, false);
            config.save(dir)?;
            if !run::flag(matches, "quiet") {
                eprintln!("The token was removed from this computer. It still works until you remove it in the web interface, under API tokens.");
            }
            run::print(&json!({ "profile": name, "signed_in": false }));
            Ok(())
        }
        "whoami" => {
            let connection = config::connection(&config, env, run::text(matches, "profile"), here)?;
            let client = Client::new(&connection)?;
            let me = client.json(&Request::get("/api/auth/me")).await?;
            if let Some(profile) = &connection.profile {
                keep_description(&client, dir, profile).await?;
            }
            let credential = match &connection.token {
                Some(t) if t.starts_with("tft_") => "api_token",
                Some(_) => "app_password",
                None => "none",
            };
            run::print(&json!({
                "profile": connection.profile,
                "server": connection.server,
                "server_version": me["version"],
                "username": me["username"],
                "display_name": me["display_name"],
                "credential": credential,
            }));
            Ok(())
        }
        _ => Err(Error::usage("Unknown command")),
    }
}
