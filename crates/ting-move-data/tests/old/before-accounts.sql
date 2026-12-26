-- The tables from before Silicon Accounts (commit b9e5840~1), as Ting 0.4 renamed them.
CREATE TABLE legacy_types(ctx TEXT,org TEXT,app TEXT,name TEXT,description TEXT,PRIMARY KEY(ctx,org,name));
CREATE TABLE legacy_grants(id TEXT PRIMARY KEY,ctx TEXT,org TEXT,app TEXT,recipient TEXT,active INTEGER,UNIQUE(ctx,org,app,recipient));
CREATE TABLE legacy_preferences(ctx TEXT,org TEXT,recipient TEXT,app TEXT,scope TEXT,enabled INTEGER,PRIMARY KEY(ctx,org,recipient,app,scope));
CREATE TABLE legacy_tings(id TEXT PRIMARY KEY,ctx TEXT,org TEXT,app TEXT,recipient TEXT,type TEXT,created TEXT,body TEXT,silent INTEGER,read INTEGER DEFAULT 0);
CREATE TABLE legacy_keys(ctx TEXT,org TEXT,owner TEXT,kind TEXT,key TEXT,fingerprint TEXT,response TEXT,expires INTEGER,PRIMARY KEY(ctx,org,owner,kind,key));
CREATE TABLE legacy_hooks(id TEXT PRIMARY KEY,ctx TEXT,org TEXT,recipient TEXT,state TEXT,receiver TEXT,session TEXT);
CREATE TABLE legacy_deliveries(hook TEXT,message TEXT,offered INTEGER DEFAULT 0,offer_receiver TEXT,delivery INTEGER DEFAULT 0,read INTEGER DEFAULT 0,last_offer INTEGER DEFAULT 0,PRIMARY KEY(hook,message),FOREIGN KEY(hook) REFERENCES legacy_hooks(id),FOREIGN KEY(message) REFERENCES legacy_tings(id));
CREATE TABLE legacy_cursors(id TEXT PRIMARY KEY,binding TEXT,position INTEGER,boundary TEXT,expires INTEGER);
CREATE TABLE legacy_lifecycle_environments(id TEXT PRIMARY KEY,revision INTEGER NOT NULL,generation INTEGER NOT NULL,key_version INTEGER NOT NULL,key_hash TEXT NOT NULL,state TEXT NOT NULL);
CREATE TABLE legacy_login_attempts(id TEXT PRIMARY KEY,next TEXT,expires INTEGER);
CREATE TABLE legacy_receiver_sessions(id TEXT PRIMARY KEY,token_hash TEXT NOT NULL UNIQUE,payload TEXT NOT NULL,revoked INTEGER NOT NULL DEFAULT 0);
CREATE TABLE legacy_receiver_operations(id TEXT PRIMARY KEY,ctx TEXT NOT NULL,fingerprint TEXT NOT NULL,response BLOB NOT NULL);
CREATE TABLE legacy_lifecycle_operations(id TEXT PRIMARY KEY,environment TEXT NOT NULL,fingerprint TEXT NOT NULL,state TEXT NOT NULL,receipt TEXT NOT NULL);
CREATE TABLE legacy_public_identifier_migration(version INTEGER PRIMARY KEY,checksum TEXT NOT NULL,manifest TEXT NOT NULL,completed INTEGER NOT NULL);
