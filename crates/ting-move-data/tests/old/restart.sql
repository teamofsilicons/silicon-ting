-- Ting 0.4.0: what Store::open changes at every start, copied from crates/ting-server/src/store.rs
-- and migration.rs. Without the cleaning by age, which the new server does by itself.
UPDATE hooks SET receiver=NULL,session=NULL,state=CASE WHEN state='connected' THEN 'disconnected' ELSE state END;
UPDATE deliveries SET delivery=0,offer_receiver=NULL,last_offer=0 WHERE read=0;
INSERT OR IGNORE INTO types(ctx,app,name,description) SELECT 'accounts',app,name,description FROM legacy_types WHERE ctx='production' ORDER BY name;
INSERT OR IGNORE INTO ting_preferences SELECT ctx,recipient,app,scope,CASE enabled WHEN 1 THEN 'allowed' ELSE 'silent' END FROM preferences WHERE scope<>'delivery:required' AND scope NOT LIKE 'service:%';
INSERT OR IGNORE INTO ting_preferences SELECT p.ctx,p.recipient,p.app,'type:'||t.name,CASE p.enabled WHEN 1 THEN 'allowed' ELSE 'silent' END FROM preferences p JOIN types t ON t.ctx=p.ctx AND t.app=p.app AND substr(t.name,instr(t.name,'.')+1) LIKE substr(p.scope,9)||'.%' WHERE p.scope LIKE 'service:%';
DELETE FROM preferences WHERE scope LIKE 'service:%';
INSERT OR IGNORE INTO silent_state(message) SELECT id FROM tings WHERE silent=1;
DELETE FROM receiver_sessions;
DELETE FROM grants WHERE recipient LIKE 'session:%';
DELETE FROM silent_schedules WHERE recipient LIKE 'session:%';
DELETE FROM ting_preferences WHERE recipient LIKE 'session:%';
