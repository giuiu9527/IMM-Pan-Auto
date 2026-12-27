PRAGMA journal_mode=WAL;
PRAGMA synchronous=FULL;
CREATE TABLE IF NOT EXISTS accounts(
 id INTEGER PRIMARY KEY, provider TEXT NOT NULL, username TEXT NOT NULL, cookies BLOB NOT NULL,
 is_active INTEGER NOT NULL DEFAULT 0, UNIQUE(provider,username));
CREATE TABLE IF NOT EXISTS tasks(
 id INTEGER PRIMARY KEY AUTOINCREMENT, account_id INTEGER, kind TEXT DEFAULT 'share',
 link TEXT, pwd TEXT, target_dir TEXT, interval TEXT, rename_on INTEGER DEFAULT 0, note TEXT,
 enabled INTEGER DEFAULT 0, last_run INTEGER, created_at INTEGER, entity_id TEXT, entity_name TEXT,
 ad_skip INTEGER DEFAULT 0, fail_count INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS transferred(
 task_id INTEGER NOT NULL, fs_key TEXT NOT NULL, name TEXT, ts INTEGER,
 PRIMARY KEY(task_id,fs_key)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS rename_rules(
 id INTEGER PRIMARY KEY,task_id INTEGER,rule_type TEXT,pattern TEXT,replacement TEXT,ordering INTEGER,enabled INTEGER DEFAULT 1);
CREATE TABLE IF NOT EXISTS app_settings(key TEXT PRIMARY KEY,value TEXT);
CREATE TABLE IF NOT EXISTS logs(id INTEGER PRIMARY KEY AUTOINCREMENT,ts INTEGER,task_id INTEGER,level TEXT,message TEXT,detail TEXT,run_id INTEGER);
CREATE TABLE IF NOT EXISTS share_codes(account_id INTEGER,share_id TEXT,code TEXT,view_limit INTEGER,PRIMARY KEY(account_id,share_id));
CREATE TABLE IF NOT EXISTS runs(task_id INTEGER PRIMARY KEY, started INTEGER, phase TEXT);
CREATE TABLE IF NOT EXISTS stages(task_id INTEGER PRIMARY KEY, path TEXT NOT NULL, fs_id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS pending_rename(task_id INTEGER,fs_key TEXT,source_id TEXT,desired TEXT,PRIMARY KEY(task_id,fs_key));
CREATE TABLE IF NOT EXISTS stage_batches(
 task_id INTEGER PRIMARY KEY,relative TEXT NOT NULL,items TEXT NOT NULL,merged INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS log_errors ON logs(ts) WHERE level='error';
-- Maintain the overview count incrementally. Polling the open window must not
-- scan the entire transfer history or grow with the number of files.
CREATE TABLE IF NOT EXISTS totals(id INTEGER PRIMARY KEY, saved INTEGER NOT NULL);
INSERT OR IGNORE INTO totals SELECT 1, (SELECT count(*) FROM transferred
 WHERE fs_key NOT GLOB 'ad_*' AND fs_key NOT GLOB 'deep_*')
 WHERE NOT EXISTS(SELECT 1 FROM totals WHERE id=1);
CREATE TRIGGER IF NOT EXISTS count_saved AFTER INSERT ON transferred
 WHEN NEW.fs_key NOT GLOB 'ad_*' AND NEW.fs_key NOT GLOB 'deep_*'
 BEGIN UPDATE totals SET saved=saved+1 WHERE id=1; END;
CREATE TRIGGER IF NOT EXISTS count_removed AFTER DELETE ON transferred
 WHEN OLD.fs_key NOT GLOB 'ad_*' AND OLD.fs_key NOT GLOB 'deep_*'
 BEGIN UPDATE totals SET saved=saved-1 WHERE id=1; END;
