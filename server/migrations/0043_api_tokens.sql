-- API tokens: credentials for programs and agents that call the API, each with its own permissions and an end date.
-- They are kept apart from app passwords, which also sign in WebDAV and SFTP: an API token signs in nothing but the
-- API's registered operations (src/operations/).
CREATE TABLE api_tokens (
  -- Public part of the token (`tft_<id>_<secret>`), used to find it
  id           TEXT PRIMARY KEY,
  user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
  name         TEXT NOT NULL,
  -- SHA-256 of the whole token
  token_hash   TEXT NOT NULL,
  -- The permissions it has, separated by spaces: files.read, files.write, files.trash
  permissions  TEXT NOT NULL,
  created_at   INTEGER NOT NULL,
  -- Every API token ends
  expires_at   INTEGER NOT NULL,
  -- Updated at most every few minutes
  last_used_at INTEGER,
  last_ip      TEXT NOT NULL DEFAULT ''
);
CREATE INDEX api_tokens_user ON api_tokens (user_id);
