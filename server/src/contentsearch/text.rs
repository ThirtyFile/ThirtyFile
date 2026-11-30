//! The text read from a file for search inside files (`GET /files/{id}/text`): what a program or an AI agent can read
//! without downloading and opening the file. Only what the index already holds is returned, as it was squashed for
//! searching (single spaces, cut at `extract::MAX_BYTES`); nothing is read from the file in the request.

use axum::{
    Json,
    extract::{Path, State},
};
use serde::Serialize;

use crate::{
    auth::User,
    error::{AppError, AppResult},
    state::AppState,
    tree,
};

/// Where a file's text is
#[derive(Serialize, Debug, PartialEq, Clone, Copy)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum TextState {
    /// Read: `text` holds it
    Read,
    /// Not read yet, or being read again since its content changed
    Pending,
    /// Not read: a kind of file that isn't, or too large (`note` says which)
    Skipped,
    /// Reading it failed (`note`)
    Failed,
}

#[derive(Serialize, Debug)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct FileText {
    pub state: TextState,
    /// The text read from the file, with its spaces squashed (only when `state` is `read`)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The text was cut at the most that is kept of a file (3 MB)
    pub truncated: bool,
    /// Why it wasn't read
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The text search inside files read from a file. Refused (`content_search_off`) while search inside files is off.
pub async fn file_text(State(st): State<AppState>, user: User, Path(id): Path<String>) -> AppResult<Json<FileText>> {
    let mut c = st.db.acquire().await?;
    let node = tree::readable_node(&mut c, &user, &id).await?;
    if node.kind != "file" {
        return Err(AppError::bad_request("This isn't a file"));
    }
    if !super::enabled(&mut c).await? {
        return Err(AppError::conflict("Search inside files is off").with_code("content_search_off"));
    }
    let row: Option<(String, String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT ci.stamp, ci.state, ci.note, f.body FROM content_index ci LEFT JOIN content_fts f ON f.rowid = ci.fts_rowid WHERE ci.node_id = ?")
            .bind(&node.id)
            .fetch_optional(&mut *c)
            .await?;
    let now = super::indexer::stamp_of(&mut c, &node.id).await?;
    let pending = FileText { state: TextState::Pending, text: None, truncated: false, note: None };
    let Some((_, state, note, body)) = row.filter(|(stamp, ..)| Some(stamp) == now.as_ref()) else { return Ok(Json(pending)) };
    Ok(Json(match state.as_str() {
        "indexed" => {
            let text = body.unwrap_or_default();
            // Cut where the limit was reached (on a character boundary, so a little before it)
            let truncated = text.len() + 4 >= super::extract::MAX_BYTES;
            FileText { state: TextState::Read, text: Some(text), truncated, note: None }
        }
        "skipped" => FileText { state: TextState::Skipped, text: None, truncated: false, note },
        "failed" => FileText { state: TextState::Failed, text: None, truncated: false, note },
        _ => pending,
    }))
}
