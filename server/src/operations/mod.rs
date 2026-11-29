//! The registry of the API's operations (list.rs): what a token may call, and what `GET /api/spec` describes.
//!
//! A route takes a token (an app password, see tokens.rs) only when it is in the registry; every other route needs a
//! browser session. A test fails for a route that is neither registered nor listed as not offered
//! (not_offered.rs), so a new route is always decided about.
//!
//! The description of the operations is an OpenAPI document made from this registry and from the types of the handlers.
//! It is committed as `server/openapi.json` and built into the program; a test makes it again and compares
//! (`THIRTYFILE_UPDATE_SPEC=1 cargo test api_spec` writes the file).

use std::{collections::HashMap, sync::LazyLock};

use axum::{
    extract::{MatchedPath, Request},
    http::{Method, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::{
    VERSION,
    auth::{User, app_passwords},
};

#[cfg(test)]
mod describe;
mod list;
#[cfg(test)]
mod not_offered;
#[cfg(test)]
mod tests;

pub use list::OPERATIONS;

/// What an operation is to a program using the API
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A command of its own, named by the operation's id (`files.move` is `files move`)
    Command,
    /// Used by other commands: a step of an upload, a check before a change
    Support,
    /// For the web interface only (scroll positions, thumbnails): it takes tokens, but isn't described
    Interface,
}

/// What an operation needs. Tokens only tell reading from changing so far (auth/app_passwords.rs)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// Any token
    Any,
    FilesRead,
    FilesWrite,
    FilesTrash,
    FilesPurge,
}

/// How risky an operation is for a program to run on its own
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Reading, or a change that can be undone
    Direct,
    /// A person should agree first: it can't be undone
    Approval,
}

/// A request header an operation reads: its name, whether it must be sent, and what it is
pub type Header = (&'static str, bool, &'static str);

/// One operation of the API
#[derive(Debug)]
#[cfg_attr(not(test), expect(dead_code, reason = "everything but the route describes the operation, in server/openapi.json"))]
pub struct Operation {
    pub method: &'static str,
    /// The route below `/api`
    pub path: &'static str,
    /// Never changes once released
    pub id: &'static str,
    pub kind: Kind,
    pub permission: Permission,
    pub level: Level,
    pub summary: &'static str,
    /// The id of the operation that tells what this one would do
    pub preview: Option<&'static str>,
    pub headers: &'static [Header],
    /// The content type of a request body that isn't JSON, when it isn't `application/octet-stream`
    pub body_type: Option<&'static str>,
    /// Answers with the content of a file
    pub file: bool,
    /// The handler the route calls, which the request and the answer are described from
    #[cfg(test)]
    pub handler: describe::Handler,
}

/// The operation a request of this method to this route (below `/api`) is. HEAD is answered by the GET operation
/// unless the route has its own.
pub fn find(method: &Method, path: &str) -> Option<&'static Operation> {
    static ROUTES: LazyLock<HashMap<(&str, &str), &Operation>> = LazyLock::new(|| OPERATIONS.iter().map(|o| ((o.method, o.path), o)).collect());
    ROUTES.get(&(method.as_str(), path)).or_else(|| (method == Method::HEAD).then(|| ROUTES.get(&("GET", path))).flatten()).copied()
}

/// Middleware of the API: requests for a registered operation may sign in with a token
pub async fn tokens(matched: Option<MatchedPath>, req: Request, next: Next) -> Response {
    let registered = matched.as_ref().and_then(|m| m.as_str().strip_prefix("/api")).is_some_and(|path| find(req.method(), path).is_some());
    if registered { app_passwords::allow(req, next).await } else { next.run(req).await }
}

/// `GET /api/spec`: the OpenAPI document of the operations, with this server's version
pub async fn spec(_user: User) -> Response {
    static SPEC: LazyLock<String> = LazyLock::new(|| {
        let mut spec: serde_json::Value = serde_json::from_str(include_str!("../../openapi.json")).expect("openapi.json is checked by the tests");
        spec["info"]["version"] = VERSION.into();
        spec.to_string()
    });
    ([(header::CONTENT_TYPE, "application/json")], SPEC.as_str()).into_response()
}
