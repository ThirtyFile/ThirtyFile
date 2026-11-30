//! The registry of the API's operations (list.rs): what a token may call, and what `GET /api/spec` describes.
//!
//! A route takes a token (an app password or an API token, see tokens.rs and api_tokens.rs) only when it is in the
//! registry; every other route needs a browser session. A test fails for a route that is neither registered nor listed as not offered
//! (not_offered.rs), so a new route is always decided about.
//!
//! The description of the operations is an OpenAPI document made from this registry and from the types of the handlers.
//! It is committed as `server/openapi.json` and built into the program; a test makes it again and compares
//! (`THIRTYFILE_UPDATE_SPEC=1 cargo test api_spec` writes the file).

use std::{collections::HashMap, sync::LazyLock};

use axum::{
    extract::{MatchedPath, Request, State},
    http::{Method, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::{
    VERSION,
    auth::{User, app_passwords},
    state::AppState,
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

/// What an operation needs. An API token is checked for it (auth/api_tokens.rs); an app password only tells reading
/// from changing (auth/app_passwords.rs)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// Any token
    Any,
    FilesRead,
    FilesWrite,
    FilesTrash,
    FilesPurge,
    /// See share links, who has access, the activity log, published folders
    SharesRead,
    /// Make, change and remove share links and published folders
    SharesManage,
    /// Give and take away access, restrict folders
    AccessManage,
    /// Read the Control panel: settings, accounts, logs, usage, storage, backups (administrators only, #757)
    AdminRead,
}

impl Permission {
    /// As it is written in tokens, requests and the description of the API
    pub fn name(self) -> &'static str {
        match self {
            Permission::Any => "any",
            Permission::FilesRead => "files.read",
            Permission::FilesWrite => "files.write",
            Permission::FilesTrash => "files.trash",
            Permission::FilesPurge => "files.purge",
            Permission::SharesRead => "shares.read",
            Permission::SharesManage => "shares.manage",
            Permission::AccessManage => "access.manage",
            Permission::AdminRead => "admin.read",
        }
    }
    pub const ALL: [Permission; 8] = [
        Permission::FilesRead,
        Permission::FilesWrite,
        Permission::FilesTrash,
        Permission::FilesPurge,
        Permission::SharesRead,
        Permission::SharesManage,
        Permission::AccessManage,
        Permission::AdminRead,
    ];
    pub fn parse(name: &str) -> Option<Permission> {
        Permission::ALL.into_iter().find(|p| p.name() == name)
    }
    /// What a token needs with this permission: changing files needs seeing them, and so on
    pub fn needs(self) -> Option<Permission> {
        match self {
            Permission::Any | Permission::FilesRead => None,
            Permission::FilesWrite | Permission::SharesRead | Permission::AdminRead => Some(Permission::FilesRead),
            Permission::FilesTrash => Some(Permission::FilesWrite),
            Permission::FilesPurge => Some(Permission::FilesTrash),
            Permission::SharesManage | Permission::AccessManage => Some(Permission::SharesRead),
        }
    }
    /// About files (or needing nothing): the only operations app passwords, which tell reading from changing files and
    /// nothing else, reach. Sharing and administration are for API tokens with a permission for them
    pub fn files(self) -> bool {
        matches!(self, Permission::Any | Permission::FilesRead | Permission::FilesWrite | Permission::FilesTrash | Permission::FilesPurge)
    }
    /// Administration: only an administrator's token can have it, never limited to a folder, for at most 90 days, and
    /// it stops working when the account is no longer an administrator (api_tokens.rs, auth/api_tokens.rs)
    pub fn admin(self) -> bool {
        matches!(self, Permission::AdminRead)
    }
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

/// How a command line takes an operation's values, besides a flag for each
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(test), expect(dead_code, reason = "read by the test that writes server/openapi.json, for command lines"))]
pub struct Cli {
    /// The parameters and body fields given as arguments, in order; one that is a list takes any number of them
    pub positional: &'static [&'static str],
    /// The fields that name items: a command line also takes a path for them, and finds the id
    pub items: &'static [&'static str],
    /// One argument naming an item to be made: the field for its folder's id, and the field for its name
    pub new_item: Option<(&'static str, &'static str)>,
    /// Takes something away, so a command line asks first
    pub destructive: bool,
}

impl Cli {
    pub const NONE: Cli = Cli { positional: &[], items: &[], new_item: None, destructive: false };
}

/// One operation of the API
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code, reason = "some of what describes an operation is read only by the test that writes server/openapi.json"))]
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
    pub cli: Cli,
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

/// The operation a request is for, kept with it so signing in can check what a token allows
#[derive(Clone, Copy)]
pub struct Matched(pub &'static Operation);

/// Middleware of the API: requests for a registered operation may sign in with a token
pub async fn tokens(State(st): State<AppState>, matched: Option<MatchedPath>, mut req: Request, next: Next) -> Response {
    let operation = matched.as_ref().and_then(|m| m.as_str().strip_prefix("/api")).and_then(|path| find(req.method(), path));
    let Some(operation) = operation else { return next.run(req).await };
    // What can't be undone, asked for with an API token, waits for its owner to approve (approvals.rs)
    let api_token = matches!(app_passwords::credential(req.headers()), Some(app_passwords::Credential::Bearer(t)) if t.starts_with(crate::auth::api_tokens::PREFIX));
    if operation.level == Level::Approval && api_token && req.extensions().get::<crate::auth::api_tokens::Approving>().is_none() {
        return crate::approvals::capture(&st, operation, req).await;
    }
    req.extensions_mut().insert(Matched(operation));
    app_passwords::allow(req, next).await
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
