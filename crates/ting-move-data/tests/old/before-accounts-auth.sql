-- The sign-in tables from before Silicon Accounts (commit b9e5840~1). Nothing ever renamed them.
CREATE TABLE IF NOT EXISTS sessions (id TEXT PRIMARY KEY, payload BLOB NOT NULL, revoked INTEGER NOT NULL DEFAULT 0, revoke_pending INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS logins (id TEXT PRIMARY KEY, slt_hash TEXT NOT NULL, created INTEGER NOT NULL, payload BLOB, response BLOB);
CREATE TABLE IF NOT EXISTS invalidated_logins (id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS testing_contexts (id TEXT PRIMARY KEY,state TEXT NOT NULL,key_hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS catalog_authorizations(id TEXT PRIMARY KEY,payload BLOB NOT NULL,context TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS catalog_grants(id TEXT PRIMARY KEY,payload BLOB NOT NULL,context TEXT NOT NULL);
