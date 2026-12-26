-- The first Ting with Silicon Accounts (commit b9e5840): no silent_state, no digest and so on.
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS types(ctx TEXT,app TEXT,name TEXT,description TEXT,PRIMARY KEY(ctx,name));
CREATE INDEX IF NOT EXISTS accounts_types_app ON types(ctx,app,name);
CREATE TABLE IF NOT EXISTS grants(id TEXT PRIMARY KEY,ctx TEXT,app TEXT,recipient TEXT,active INTEGER,UNIQUE(ctx,app,recipient));
CREATE TABLE IF NOT EXISTS preferences(ctx TEXT,recipient TEXT,app TEXT,scope TEXT,enabled INTEGER,PRIMARY KEY(ctx,recipient,app,scope));
CREATE TABLE IF NOT EXISTS tings(id TEXT PRIMARY KEY,ctx TEXT,app TEXT,recipient TEXT,type TEXT,created TEXT,body TEXT,silent INTEGER,read INTEGER DEFAULT 0);
CREATE INDEX IF NOT EXISTS accounts_inbox ON tings(ctx,recipient,created,id);
CREATE INDEX IF NOT EXISTS accounts_ting_age ON tings(created);
CREATE INDEX IF NOT EXISTS accounts_sent ON tings(ctx,app,created,id);
CREATE TABLE IF NOT EXISTS keys(ctx TEXT,owner TEXT,kind TEXT,key TEXT,fingerprint TEXT,response TEXT,expires INTEGER,PRIMARY KEY(ctx,owner,kind,key));
CREATE TABLE IF NOT EXISTS hooks(id TEXT PRIMARY KEY,ctx TEXT,recipient TEXT,state TEXT,receiver TEXT,session TEXT);
CREATE INDEX IF NOT EXISTS accounts_hooks_owner ON hooks(ctx,recipient);
CREATE TABLE IF NOT EXISTS deliveries(hook TEXT,message TEXT,offered INTEGER DEFAULT 0,offer_receiver TEXT,delivery INTEGER DEFAULT 0,read INTEGER DEFAULT 0,last_offer INTEGER DEFAULT 0,PRIMARY KEY(hook,message),FOREIGN KEY(hook) REFERENCES hooks(id),FOREIGN KEY(message) REFERENCES tings(id));
CREATE TABLE IF NOT EXISTS cursors(id TEXT PRIMARY KEY,binding TEXT,position INTEGER,boundary TEXT,expires INTEGER);
CREATE TABLE IF NOT EXISTS login_attempts(id TEXT PRIMARY KEY,next TEXT,expires INTEGER);
