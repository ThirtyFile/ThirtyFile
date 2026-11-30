//! Tokens kept in the system's keychain (`auth login --use-keyring`) instead of the configuration file: the Keychain
//! on macOS, the Credential Manager on Windows, and the Secret Service (GNOME Keyring, KWallet) on Linux through its
//! `secret-tool` program, so that nothing more is built into the program. A token is under the service `tfile` and an
//! account named after the profile and the configuration folder, so that two configuration folders don't share one.

use crate::{
    config,
    error::{Error, Exit, Result},
};

const SERVICE: &str = "tfile";

/// The account a profile's token is kept under
fn account(profile: &str) -> Result<String> {
    Ok(format!("{profile} ({})", config::dir()?.display()))
}

/// A profile's token; an error says when it isn't there or the keychain doesn't answer
pub fn get(profile: &str) -> Result<String> {
    match system::get(&account(profile)?)? {
        Some(token) => Ok(token),
        None => Err(Error::new(
            Exit::Auth,
            "not_signed_in",
            format!("The token of the profile \"{profile}\" isn't in the system keychain: tfile auth login --profile {profile} --use-keyring"),
        )),
    }
}

pub fn set(profile: &str, token: &str) -> Result<()> {
    system::set(&account(profile)?, &format!("tfile: {profile}"), token)
}

/// Removes a profile's token; one that isn't there is no error
pub fn delete(profile: &str) -> Result<()> {
    system::delete(&account(profile)?)
}

fn unavailable(detail: impl std::fmt::Display) -> Error {
    Error::failed(format!("The system keychain can't be used: {detail}"))
}

#[cfg(any(target_os = "macos", windows))]
mod system {
    use keyring_core::{Entry, Error as Keyring};

    use super::{SERVICE, unavailable};
    use crate::error::Result;

    fn entry(account: &str) -> Result<Entry> {
        static STORE: std::sync::Once = std::sync::Once::new();
        let mut made = Ok(());
        STORE.call_once(|| {
            #[cfg(target_os = "macos")]
            let store = apple_native_keyring_store::keychain::Store::new();
            #[cfg(windows)]
            let store = windows_native_keyring_store::Store::new();
            match store {
                Ok(store) => keyring_core::set_default_store(store),
                Err(e) => made = Err(unavailable(e)),
            }
        });
        made?;
        Entry::new(SERVICE, account).map_err(unavailable)
    }

    pub fn get(account: &str) -> Result<Option<String>> {
        match entry(account)?.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(Keyring::NoEntry) => Ok(None),
            Err(e) => Err(unavailable(e)),
        }
    }

    pub fn set(account: &str, _label: &str, token: &str) -> Result<()> {
        entry(account)?.set_password(token).map_err(unavailable)
    }

    pub fn delete(account: &str) -> Result<()> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(Keyring::NoEntry) => Ok(()),
            Err(e) => Err(unavailable(e)),
        }
    }
}

/// `secret-tool` (libsecret): the token goes in and out through its standard input and output, never as an argument
#[cfg(not(any(target_os = "macos", windows)))]
mod system {
    use std::{
        io::Write,
        process::{Command, Output, Stdio},
    };

    use super::{SERVICE, unavailable};
    use crate::error::Result;

    fn run(arguments: &[&str], input: Option<&str>) -> Result<Output> {
        let mut child = Command::new("secret-tool")
            .args(arguments)
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => unavailable("install secret-tool (the package libsecret-tools, or libsecret)"),
                _ => unavailable(e),
            })?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(input.as_bytes()).map_err(unavailable)?;
        }
        child.wait_with_output().map_err(unavailable)
    }

    fn failure(output: &Output) -> crate::error::Error {
        let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
        unavailable(if said.is_empty() { "secret-tool failed".to_string() } else { said })
    }

    pub fn get(account: &str) -> Result<Option<String>> {
        let output = run(&["lookup", "service", SERVICE, "account", account], None)?;
        let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
        match (output.status.success(), token.is_empty(), output.stderr.is_empty()) {
            (true, false, _) => Ok(Some(token)),
            // Nothing found: no output, and nothing said
            (_, true, true) => Ok(None),
            _ => Err(failure(&output)),
        }
    }

    pub fn set(account: &str, label: &str, token: &str) -> Result<()> {
        let output = run(&["store", "--label", label, "service", SERVICE, "account", account], Some(token))?;
        if output.status.success() { Ok(()) } else { Err(failure(&output)) }
    }

    pub fn delete(account: &str) -> Result<()> {
        let output = run(&["clear", "service", SERVICE, "account", account], None)?;
        // (secret-tool fails when there was nothing to remove, without saying anything)
        if output.status.success() || output.stderr.is_empty() { Ok(()) } else { Err(failure(&output)) }
    }
}
