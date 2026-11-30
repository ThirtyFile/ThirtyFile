-- MCP clients that registered themselves to sign in with OAuth (#759, mcp/oauth.rs): what the sign-in page names, and
-- where a sign-in may return. A client gets nothing by registering; the person signs in and chooses what its API token
-- may do. Clients unused for 90 days are removed.
CREATE TABLE oauth_clients (
  id            TEXT PRIMARY KEY,
  name          TEXT NOT NULL,
  -- JSON list of the addresses a sign-in may return to, exactly as registered
  redirect_uris TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  last_used_at  INTEGER
);
