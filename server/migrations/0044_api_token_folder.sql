-- An API token can be limited to one folder and what is below it (#752). The folder is named by its id, so the limit
-- follows it when it is moved or renamed. No foreign key: a folder deleted for good must stop the token, not widen it,
-- so signing in refuses a token whose folder is gone or no longer open to its account.
ALTER TABLE api_tokens ADD COLUMN folder_id TEXT;
