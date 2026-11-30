//! `tfile`, the command line of ThirtyFile: for people, scripts and AI agents.
//!
//! Results go to stdout as JSON; everything else goes to stderr, errors as JSON too, with an exit code that says what
//! kind of failure it was (error.rs). Most commands are made from the server's description of its API (spec.rs).

mod auth;
mod client;
mod command;
mod config;
mod device;
mod discover;
mod error;
mod keyring;
mod mcp;
mod paths;
mod resume;
mod run;
mod spec;
mod transfer;

use std::{io::Write, process::ExitCode};

use clap::{ArgMatches, error::ErrorKind};
use serde_json::json;

use crate::{
    client::{Client, Request},
    config::{Config, Env},
    error::{Error, Result},
    run::Context,
    spec::Spec,
};

/// The release number the program was built for (THIRTYFILE_VERSION at build time), else "dev"
pub const VERSION: &str = match option_env!("THIRTYFILE_VERSION") {
    Some(v) => v,
    None => "dev",
};

/// The profile named on the command line, read before the commands are known (they come from its server)
fn named_profile(arguments: &[String]) -> Option<&str> {
    arguments.iter().enumerate().find_map(|(i, a)| match a.strip_prefix("--profile") {
        Some("") => arguments.get(i + 1).map(String::as_str),
        Some(rest) => rest.strip_prefix('='),
        None => None,
    })
}

async fn start(arguments: Vec<String>) -> Result<()> {
    let env = Env::read();
    let here = std::env::current_dir()?;
    let dir = config::dir()?;
    let config = Config::load(&dir)?;
    let connection = config::connection(&config, &env, named_profile(&arguments), &here);
    // The commands of the server this command line is for; the built-in ones before sign-in
    let spec = Spec::for_profile(&dir, connection.as_ref().ok().and_then(|c| c.profile.as_deref()));
    let matches = match command::build(&spec).try_get_matches_from(&arguments) {
        Ok(matches) => matches,
        Err(e) if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand) => {
            let _ = write!(std::io::stdout(), "{}", e.render());
            return Ok(());
        }
        Err(e) => {
            // What only a person does in the web interface isn't a command: it says so, and where to do it
            let typed: Vec<String> = arguments.iter().skip(1).filter(|a| !a.starts_with('-')).cloned().collect();
            if let Some(b) = spec.browser_only.iter().find(|b| typed.windows(b.command.len()).any(|w| w == b.command.as_slice())) {
                return Err(Error::new(error::Exit::Forbidden, "browser_only", b.told()));
            }
            return Err(Error::usage(e.render().to_string().trim().trim_start_matches("error: ").to_string()));
        }
    };
    let mut words: Vec<String> = Vec::new();
    let mut leaf: &ArgMatches = &matches;
    while let Some((word, next)) = leaf.subcommand() {
        words.push(word.to_string());
        leaf = next;
    }
    let word = |i: usize| words.get(i).map(String::as_str).unwrap_or_default();
    match (word(0), word(1)) {
        ("auth", name) => return auth::command(name, leaf, &env, &dir, &here).await,
        ("cli", "search") => {
            run::print(&discover::search(&spec, &run::texts(leaf, "task").join(" ")));
            return Ok(());
        }
        ("complete", _) => {
            // The commands of the profile in use: run again after signing in to another server, or after it is updated
            if let Some(shell) = leaf.get_one::<clap_complete::Shell>("shell") {
                clap_complete::generate(*shell, &mut command::build(&spec), "tfile", &mut std::io::stdout());
            }
            return Ok(());
        }
        ("mcp", _) => {
            // Not signed in, search still works; the reason is told when an operation is run
            let (client, space, missing) = match connection.and_then(|c| Client::new(&c).map(|client| (client, c.space))) {
                Ok((client, space)) => (Some(client), space, None),
                Err(e) => (None, env.space.clone(), Some(e)),
            };
            let space = run::text(leaf, "space").map(str::to_string).or(space).unwrap_or_else(|| paths::DEFAULT_SPACE.into());
            return mcp::serve(mcp::Server::new(spec, Context { client, space }, missing)).await;
        }
        ("schema", _) => {
            run::print(&discover::schema(&spec, &run::texts(leaf, "words"))?);
            return Ok(());
        }
        _ => {}
    }
    // A dry run sends nothing, so it needs no sign-in
    let dry = run::flag(leaf, "dry-run");
    let (client, space) = match connection {
        Ok(c) => (Some(Client::new(&c)?), c.space),
        Err(_) if dry || word(0) == "version" => (None, env.space.clone()),
        Err(e) => return Err(e),
    };
    let context = Context { client, space: run::text(leaf, "space").map(str::to_string).or(space).unwrap_or_else(|| paths::DEFAULT_SPACE.into()) };
    match (word(0), word(1), words.len()) {
        ("version", _, 1) => {
            let mut out = json!({ "client": VERSION });
            if let Some(client) = &context.client
                && let Ok(me) = client.json(&Request::get("/api/auth/me")).await
            {
                out["server"] = me["version"].clone();
            }
            run::print(&out);
            Ok(())
        }
        ("approvals", "wait", 2) => {
            let id = client::path_part(run::text(leaf, "id").unwrap_or_default())?;
            let approval = context.client()?.json(&Request::get(format!("/api/approvals/{id}"))).await?;
            run::print(&run::approved(&context, approval).await?);
            Ok(())
        }
        ("jobs", "wait", 2) => {
            let id = client::path_part(run::text(leaf, "id").unwrap_or_default())?;
            let job = context.client()?.json(&Request::get(format!("/api/jobs/{id}"))).await?;
            run::print(&run::follow(&context, &run::Options::of(leaf), job).await?);
            Ok(())
        }
        ("files", "download", 2) => transfer::download(&context, leaf).await,
        ("files", "upload", 2) => transfer::upload(&context, leaf).await,
        _ => {
            let op = spec.find(&words).ok_or_else(|| Error::usage("Unknown command (try: tfile cli search \"<task>\")"))?;
            run::operation(&context, op, leaf).await
        }
    }
}

fn main() -> ExitCode {
    let mut arguments = Vec::new();
    for argument in std::env::args_os() {
        match argument.into_string() {
            Ok(a) => arguments.push(a),
            Err(_) => return report(&Error::usage("Arguments have to be text")),
        }
    }
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => return report(&Error::failed(e.to_string())),
    };
    match runtime.block_on(start(arguments)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => report(&e),
    }
}

fn report(e: &Error) -> ExitCode {
    let _ = writeln!(std::io::stderr(), "{}", e.to_json());
    ExitCode::from(e.exit as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_is_read_before_the_commands_are_known() {
        let line = |all: &[&str]| all.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(named_profile(&line(&["tfile", "files", "list", "--profile", "work"])), Some("work"));
        assert_eq!(named_profile(&line(&["tfile", "--profile=work", "files", "list"])), Some("work"));
        assert_eq!(named_profile(&line(&["tfile", "files", "list"])), None);
        assert_eq!(named_profile(&line(&["tfile", "--profiles", "x"])), None);
    }
}
