//! How a command fails: a stable code, a message for people, and an exit code that tells a script what to do next.

use serde_json::{Value, json};

/// Exit codes. Never change what one means: scripts rely on them
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Something else went wrong, or the person said no
    Failed = 1,
    /// The command or an argument is wrong
    Usage = 2,
    /// Not signed in, or the token no longer works
    Auth = 3,
    /// Not there, or not something the account can see
    NotFound = 4,
    /// Not permitted
    Forbidden = 5,
    /// A name is taken, or something changed meanwhile
    Conflict = 6,
    /// Try again later
    Later = 7,
    /// A person has to agree first (not used yet: tokens are refused what needs approval)
    #[allow(dead_code, reason = "part of the published exit codes; approvals come later")]
    Approval = 8,
    /// Some of it was done
    Partial = 9,
    /// Needs `--force`: it takes something away and there is nobody to ask
    Confirm = 10,
}

#[derive(Debug)]
pub struct Error {
    pub code: String,
    pub message: String,
    /// The status the server answered with, when it did
    pub status: Option<u16>,
    pub exit: Exit,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(exit: Exit, code: &str, message: impl Into<String>) -> Error {
        Error { code: code.into(), message: message.into(), status: None, exit }
    }

    pub fn usage(message: impl Into<String>) -> Error {
        Error::new(Exit::Usage, "usage", message)
    }

    pub fn failed(message: impl Into<String>) -> Error {
        Error::new(Exit::Failed, "failed", message)
    }

    /// What the server answered, with its own code when it gave one
    pub fn answered(status: u16, body: &[u8]) -> Error {
        let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let (exit, code) = match status {
            400 => (Exit::Usage, "invalid"),
            401 => (Exit::Auth, "unauthorized"),
            403 => (Exit::Forbidden, "forbidden"),
            404 => (Exit::NotFound, "not_found"),
            409 | 412 => (Exit::Conflict, "conflict"),
            413 => (Exit::Failed, "too_large"),
            423 | 429 => (Exit::Later, "busy"),
            502..=504 => (Exit::Later, "unavailable"),
            507 => (Exit::Failed, "no_room"),
            _ => (Exit::Failed, "server_error"),
        };
        let message = body["error"].as_str().map(str::to_string).unwrap_or_else(|| format!("The server answered with status {status}"));
        let code = body["code"].as_str().unwrap_or(code);
        // Some codes say more than their status: what is busy or out of reach for now is worth trying again later
        let exit = match code {
            "busy" | "space_moving" | "storage_unavailable" => Exit::Later,
            _ => exit,
        };
        Error { code: code.into(), message, status: Some(status), exit }
    }

    pub fn to_json(&self) -> Value {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(status) = self.status {
            error["status"] = status.into();
        }
        json!({ "error": error })
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::new(Exit::Failed, "io", e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_map_to_exit_codes_and_keep_the_servers_code() {
        let e = Error::answered(403, br#"{"error":"This API token needs the permission files.trash","code":"token_permission"}"#);
        assert_eq!((e.exit, e.code.as_str(), e.status), (Exit::Forbidden, "token_permission", Some(403)));
        assert_eq!(e.to_json()["error"]["message"], "This API token needs the permission files.trash");
        for (status, exit) in [(401, Exit::Auth), (404, Exit::NotFound), (409, Exit::Conflict), (429, Exit::Later), (503, Exit::Later), (500, Exit::Failed)] {
            assert_eq!(Error::answered(status, b"<html>").exit, exit, "{status}");
        }
        // A busy item is worth trying again later, though it answers 409; a taken name is a conflict
        let busy = Error::answered(409, br#"{"error":"This item is still being changed. Try again in a moment.","code":"busy"}"#);
        assert_eq!((busy.exit, busy.code.as_str()), (Exit::Later, "busy"));
        let taken = Error::answered(409, br#"{"error":"\"a.txt\" already exists","code":"name_taken"}"#);
        assert_eq!((taken.exit, taken.code.as_str()), (Exit::Conflict, "name_taken"));
    }
}
