-- The first Ting with Silicon Accounts (commit b9e5840): sign-ins without the accounts column.
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS account_sessions(id TEXT PRIMARY KEY,payload BLOB NOT NULL,revoked INTEGER NOT NULL DEFAULT 0,revoke_pending INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS account_logins(id TEXT PRIMARY KEY,credential_hash TEXT NOT NULL,response BLOB NOT NULL,session TEXT NOT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS account_login_credential ON account_logins(credential_hash);
CREATE TABLE IF NOT EXISTS account_exchanges(id TEXT PRIMARY KEY,credential_hash TEXT NOT NULL UNIQUE);
