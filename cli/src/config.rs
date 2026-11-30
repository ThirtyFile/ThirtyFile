//! Profiles: which server to talk to and with which token, kept in the person's own configuration folder.
//!
//! A token is only ever sent to the address it was saved with. No `.env` file is read: a file in a project folder must
//! not decide where a token goes.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Exit, Result};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Config {
    /// The profile used when nothing says otherwise
    pub default: Option<String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    /// Folders bound to a profile (`auth activate`)
    #[serde(default)]
    pub folders: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub server: String,
    /// None for single-user mode, and after `auth logout`
    pub token: Option<String>,
    /// Made with --no-token, for single-user mode on this computer
    #[serde(default)]
    pub single_user: bool,
    /// The space relative paths start in; "My files" when left out
    pub space: Option<String>,
    /// The token is in the system's keychain, not here (--use-keyring)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keyring: bool,
}

/// The environment variables a command reads, taken once so tests can give their own
#[derive(Debug, Default, Clone)]
pub struct Env {
    pub url: Option<String>,
    pub token: Option<String>,
    pub profile: Option<String>,
    pub space: Option<String>,
}

impl Env {
    pub fn read() -> Env {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        Env { url: var("THIRTYFILE_URL"), token: var("THIRTYFILE_TOKEN"), profile: var("THIRTYFILE_PROFILE"), space: var("THIRTYFILE_SPACE") }
    }
}

/// Where a command talks to
#[derive(Debug)]
pub struct Connection {
    pub server: String,
    pub token: Option<String>,
    /// The profile it came from; None when the environment gave it
    pub profile: Option<String>,
    pub space: Option<String>,
    /// The token is read from the system's keychain when the first request is made
    pub keyring: bool,
}

/// The configuration folder: `THIRTYFILE_CONFIG_DIR`, else the system's place for a program's settings
pub fn dir() -> Result<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = var("THIRTYFILE_CONFIG_DIR") {
        return Ok(dir);
    }
    let found = if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|h| h.join(".config")))
    };
    found.map(|d| d.join("tfile")).ok_or_else(|| Error::failed("No folder for settings: set THIRTYFILE_CONFIG_DIR"))
}

impl Config {
    pub fn load(dir: &Path) -> Result<Config> {
        let path = dir.join("config.json");
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| Error::failed(format!("{} can't be read: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes the file so that only its owner can read it: it holds tokens
    pub fn save(&self, dir: &Path) -> Result<()> {
        let text = serde_json::to_vec_pretty(self).map_err(|e| Error::failed(e.to_string()))?;
        write_private(dir, "config.json", &text)
    }
}

/// Replaces a file in the configuration folder in one step. On Unix the folder and the file are the owner's alone; on
/// Windows the user's settings folder already is.
pub fn write_private(dir: &Path, name: &str, content: &[u8]) -> Result<()> {
    let mut folder = std::fs::DirBuilder::new();
    folder.recursive(true);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        folder.mode(0o700);
        options.mode(0o600);
    }
    let path = dir.join(name);
    folder.create(path.parent().unwrap_or(dir))?;
    let staged = path.with_extension(format!("{}.new", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    std::io::Write::write_all(&mut options.open(&staged)?, content)?;
    std::fs::rename(&staged, &path)?;
    Ok(())
}

/// The server's address as it is kept: `https`, or `http` to this computer only, without anything after the path
pub fn server_address(text: &str) -> Result<String> {
    let url = reqwest::Url::parse(text.trim()).map_err(|_| Error::usage(format!("\"{text}\" isn't a web address")))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        "http" => return Err(Error::usage("Use https: over http the token could be read on the way (only localhost may use http)")),
        _ => return Err(Error::usage("The server's address starts with https://")),
    }
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err(Error::usage("Give the server's address alone, without a user name, ? or #"));
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

fn is_local(server: &str) -> bool {
    reqwest::Url::parse(server).is_ok_and(|u| matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}

/// Which server and token a command uses: `THIRTYFILE_TOKEN` with `THIRTYFILE_URL`; else the profile named by
/// `--profile`, by `THIRTYFILE_PROFILE`, bound to this folder or one above it, or the default one
pub fn connection(config: &Config, env: &Env, flag: Option<&str>, folder: &Path) -> Result<Connection> {
    let from_env = |server: &str, token: Option<String>| -> Result<Connection> {
        Ok(Connection { server: server_address(server)?, token, profile: None, space: env.space.clone(), keyring: false })
    };
    if let Some(token) = &env.token {
        let Some(url) = &env.url else { return Err(Error::usage("THIRTYFILE_TOKEN is set: set THIRTYFILE_URL to the server it is for")) };
        return from_env(url, Some(token.clone()));
    }
    if let Some(url) = &env.url {
        // Without a token only single-user mode answers, on this computer
        let server = server_address(url)?;
        if !is_local(&server) {
            return Err(Error::usage("THIRTYFILE_URL is set without THIRTYFILE_TOKEN: set both, or neither to use a profile"));
        }
        return from_env(url, None);
    }
    let bound = folder.ancestors().find_map(|f| config.folders.get(f.to_string_lossy().as_ref()));
    let name = flag.map(str::to_string).or_else(|| env.profile.clone()).or_else(|| bound.cloned()).or_else(|| config.default.clone());
    let Some(name) = name else {
        return Err(Error::new(Exit::Auth, "not_signed_in", "Sign in first: tfile auth login --server https://your.server"));
    };
    let Some(profile) = config.profiles.get(&name) else {
        return Err(Error::new(Exit::Auth, "unknown_profile", format!("There is no profile \"{name}\" (see: tfile auth list)")));
    };
    // A saved address is checked again: the file may have been edited
    let server = server_address(&profile.server)?;
    if profile.token.is_none() && !profile.keyring && !(profile.single_user && is_local(&server)) {
        return Err(Error::new(Exit::Auth, "not_signed_in", format!("The profile \"{name}\" has no token: tfile auth login --profile {name}")));
    }
    let space = env.space.clone().or_else(|| profile.space.clone());
    Ok(Connection { server, token: profile.token.clone(), profile: Some(name), space, keyring: profile.keyring })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(server: &str, token: &str) -> Profile {
        Profile { server: server.into(), token: Some(token.into()), single_user: false, space: None, keyring: false }
    }

    fn config() -> Config {
        let mut c = Config { default: Some("main".into()), ..Config::default() };
        c.profiles.insert("main".into(), profile("https://files.example.com", "tft_main"));
        c.profiles.insert("other".into(), profile("https://other.example.com", "tft_other"));
        c.profiles.insert("bound".into(), profile("https://bound.example.com", "tft_bound"));
        c.folders.insert(Path::new("/work/project").to_string_lossy().into(), "bound".into());
        c
    }

    #[test]
    fn addresses_are_https_or_this_computer() {
        assert_eq!(server_address(" https://files.example.com/ ").unwrap(), "https://files.example.com");
        assert_eq!(server_address("http://localhost:8080").unwrap(), "http://localhost:8080");
        assert_eq!(server_address("http://127.0.0.1:8080/").unwrap(), "http://127.0.0.1:8080");
        assert_eq!(server_address("http://[::1]:8080").unwrap(), "http://[::1]:8080");
        for refused in [
            "http://files.example.com",
            "http://localhost.example.com",
            "ftp://files.example.com",
            "files.example.com",
            "https://amy@files.example.com",
            "https://files.example.com/?token=x",
        ] {
            assert!(server_address(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn the_token_comes_from_the_first_place_that_names_one() {
        let c = config();
        let here = Path::new("/work/elsewhere");
        let mut env = Env::default();
        assert_eq!(connection(&c, &env, None, here).unwrap().token.as_deref(), Some("tft_main"));
        // A bound folder, and the folders in it
        assert_eq!(connection(&c, &env, None, Path::new("/work/project/sub")).unwrap().token.as_deref(), Some("tft_bound"));
        env.profile = Some("other".into());
        assert_eq!(connection(&c, &env, None, Path::new("/work/project")).unwrap().token.as_deref(), Some("tft_other"));
        assert_eq!(connection(&c, &env, Some("main"), here).unwrap().token.as_deref(), Some("tft_main"));
        env.token = Some("tft_env".into());
        assert!(connection(&c, &env, Some("main"), here).is_err(), "a token without its address");
        env.url = Some("https://env.example.com".into());
        let used = connection(&c, &env, Some("main"), here).unwrap();
        assert_eq!((used.server.as_str(), used.token.as_deref(), used.profile), ("https://env.example.com", Some("tft_env"), None));
    }

    /// An address from the environment never gets a saved token
    #[test]
    fn a_saved_token_is_never_sent_to_another_address() {
        let c = config();
        let env = Env { url: Some("https://attacker.example.com".into()), ..Env::default() };
        assert!(connection(&c, &env, None, Path::new("/")).is_err());
        let env = Env { url: Some("http://localhost:8080".into()), ..Env::default() };
        let used = connection(&c, &env, None, Path::new("/")).unwrap();
        assert_eq!(used.token, None, "single-user mode, without a token");
    }

    #[test]
    fn a_profile_without_a_token_works_only_for_single_user_mode_here() {
        let mut c = config();
        let local = c.profiles.get_mut("main").unwrap();
        (local.server, local.token) = ("http://localhost:8080".into(), None);
        let use_it = |c: &Config| connection(c, &Env::default(), None, Path::new("/"));
        assert_eq!(use_it(&c).unwrap_err().code, "not_signed_in", "signed out");
        c.profiles.get_mut("main").unwrap().single_user = true;
        assert_eq!(use_it(&c).unwrap().token, None);
        c.profiles.get_mut("main").unwrap().server = "https://files.example.com".into();
        assert_eq!(use_it(&c).unwrap_err().code, "not_signed_in", "not on this computer");
    }

    #[test]
    fn the_file_keeps_profiles_and_is_private() {
        let dir = std::env::temp_dir().join(format!("tfile-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(Config::load(&dir).unwrap().profiles.is_empty());
        config().save(&dir).unwrap();
        config().save(&dir).unwrap();
        assert_eq!(Config::load(&dir).unwrap().profiles.len(), 3);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join("config.json")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
