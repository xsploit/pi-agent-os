//! Durable state in one SQLite file: tasks, goals, approvals, rules, inbox,
//! memory, audit. The brain cannot open it (owned by root, 0600).
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex;

const SCHEMA: &str = r#"
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS tasks(id TEXT PRIMARY KEY, created REAL, updated REAL, source TEXT,
  prompt TEXT, role TEXT, status TEXT, result TEXT DEFAULT '', proactive INTEGER DEFAULT 0,
  allow_actions INTEGER DEFAULT 0, goal_id TEXT DEFAULT '', parent TEXT DEFAULT '');
CREATE TABLE IF NOT EXISTS task_log(task_id TEXT, ts REAL, kind TEXT, data TEXT);
CREATE TABLE IF NOT EXISTS goals(id TEXT PRIMARY KEY, created REAL, text TEXT, status TEXT,
  every_s INTEGER DEFAULT 0, at_hhmm TEXT DEFAULT '', last_run REAL DEFAULT 0,
  allow_actions INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS approvals(id TEXT PRIMARY KEY, created REAL, task_id TEXT, tool TEXT,
  args TEXT, reason TEXT, review TEXT DEFAULT '', status TEXT, choice TEXT DEFAULT '', risk TEXT DEFAULT '',
  feedback TEXT DEFAULT '', requirement TEXT);
CREATE TABLE IF NOT EXISTS rules(id TEXT PRIMARY KEY, created REAL, tool TEXT, key TEXT, decision TEXT);
CREATE TABLE IF NOT EXISTS inbox(id TEXT PRIMARY KEY, created REAL, kind TEXT, text TEXT, status TEXT);
CREATE TABLE IF NOT EXISTS memory(key TEXT PRIMARY KEY, updated REAL, value TEXT);
CREATE TABLE IF NOT EXISTS chats(id TEXT PRIMARY KEY, created REAL, title TEXT, archived INTEGER DEFAULT 0);
INSERT OR IGNORE INTO chats VALUES('main', 0, 'Chat', 0);
CREATE TABLE IF NOT EXISTS items(id TEXT PRIMARY KEY, created REAL, updated REAL, kind TEXT, title TEXT, body TEXT,
  data TEXT DEFAULT '{}', status TEXT);
CREATE INDEX IF NOT EXISTS items_kind ON items(kind, created);
CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS jobs(id TEXT PRIMARY KEY, enabled INTEGER DEFAULT 1, last_run REAL DEFAULT 0,
  last_status TEXT DEFAULT '', summary TEXT DEFAULT '');
CREATE TABLE IF NOT EXISTS audit(ts REAL, task_id TEXT, caller TEXT, tool TEXT, args TEXT,
  decision TEXT, ok INTEGER, summary TEXT);
"#;

pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64()
}
pub fn new_id(prefix: &str) -> String {
    format!("{}_{}", prefix, &uuid::Uuid::new_v4().simple().to_string()[..12])
}

/// Columns added after the first release; adding one that exists is a harmless error.
fn migrate(db: &Connection) {
    for c in ["approvals ADD COLUMN risk TEXT DEFAULT ''", "tasks ADD COLUMN chat_id TEXT DEFAULT 'main'",
              "tasks ADD COLUMN attachments TEXT DEFAULT '[]'", "tasks ADD COLUMN reaction TEXT DEFAULT ''",
              "goals ADD COLUMN parent TEXT DEFAULT ''", "goals ADD COLUMN note TEXT DEFAULT ''"] {
        let _ = db.execute(&format!("ALTER TABLE {c}"), []);
    }
}

pub struct Store { db: Mutex<Connection> }

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(p) = path.parent() { std::fs::create_dir_all(p)?; }
        let db = Connection::open(path)?;
        db.execute_batch(SCHEMA)?;
        migrate(&db);
        Ok(Store { db: Mutex::new(db) })
    }
    pub fn memory() -> anyhow::Result<Self> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        migrate(&db);
        Ok(Store { db: Mutex::new(db) })
    }

    /// Run a query and return rows as JSON objects.
    pub fn q(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Vec<Value> {
        let db = self.db.lock().unwrap();
        let mut st = match db.prepare(sql) { Ok(s) => s, Err(e) => { eprintln!("sql: {e}: {sql}"); return vec![]; } };
        let names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
        let rows = st.query_map(args, |r| {
            let mut o = serde_json::Map::new();
            for (i, n) in names.iter().enumerate() {
                let v: rusqlite::types::Value = r.get(i)?;
                o.insert(n.clone(), match v {
                    rusqlite::types::Value::Null => Value::Null,
                    rusqlite::types::Value::Integer(i) => json!(i),
                    rusqlite::types::Value::Real(f) => json!(f),
                    rusqlite::types::Value::Text(t) => json!(t),
                    rusqlite::types::Value::Blob(_) => Value::Null,
                });
            }
            Ok(Value::Object(o))
        });
        match rows { Ok(it) => it.filter_map(|r| r.ok()).collect(), Err(e) => { eprintln!("sql: {e}"); vec![] } }
    }
    pub fn one(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Option<Value> {
        self.q(sql, args).into_iter().next()
    }
    pub fn exec(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> usize {
        let db = self.db.lock().unwrap();
        db.execute(sql, args).unwrap_or_else(|e| { eprintln!("sql: {e}: {sql}"); 0 })
    }

    // ---- tasks
    #[allow(clippy::too_many_arguments)]
    pub fn add_task(&self, prompt: &str, source: &str, role: &str, proactive: bool,
                    allow_actions: bool, goal_id: &str, parent: &str, chat: &str, attachments: &str) -> Value {
        let id = new_id("task");
        let t = now();
        self.exec("INSERT INTO tasks(id,created,updated,source,prompt,role,status,proactive,allow_actions,goal_id,parent,chat_id,attachments)
                   VALUES(?,?,?,?,?,?,'queued',?,?,?,?,?,?)",
                  params![id, t, t, source, prompt, role, proactive as i64, allow_actions as i64, goal_id, parent, chat, attachments]);
        self.task(&id).unwrap()
    }
    pub fn task(&self, id: &str) -> Option<Value> { self.one("SELECT * FROM tasks WHERE id=?", params![id]) }
    pub fn set_task(&self, id: &str, status: &str, result: Option<&str>) {
        match result {
            Some(r) => self.exec("UPDATE tasks SET status=?, result=?, updated=? WHERE id=?", params![status, r, now(), id]),
            None => self.exec("UPDATE tasks SET status=?, updated=? WHERE id=?", params![status, now(), id]),
        };
    }
    pub fn log(&self, task_id: &str, kind: &str, data: &Value) {
        self.exec("INSERT INTO task_log VALUES(?,?,?,?)", params![task_id, now(), kind, data.to_string()]);
    }
    /// Atomically claim the oldest queued task.
    pub fn claim(&self) -> Option<Value> {
        let db = self.db.lock().unwrap();
        let id: Option<String> = db.query_row(
            "UPDATE tasks SET status='running', updated=?1 WHERE id=(SELECT id FROM tasks WHERE status='queued' ORDER BY created LIMIT 1) RETURNING id",
            params![now()], |r| r.get(0)).optional().ok().flatten();
        drop(db);
        id.and_then(|i| self.task(&i))
    }
    pub fn requeue_running(&self) -> usize {
        self.exec("UPDATE tasks SET status='queued' WHERE status='running'", params![])
    }

    // ---- audit / memory
    pub fn audit(&self, task_id: &str, caller: &str, tool: &str, args: &Value, decision: &str, ok: bool, summary: &str) {
        let a: String = args.to_string().chars().take(4000).collect();
        let s: String = summary.chars().take(1000).collect();
        self.exec("INSERT INTO audit VALUES(?,?,?,?,?,?,?,?)", params![now(), task_id, caller, tool, a, decision, ok as i64, s]);
    }
    pub fn mem_set(&self, key: &str, value: &str) {
        self.exec("INSERT INTO memory VALUES(?,?,?) ON CONFLICT(key) DO UPDATE SET updated=excluded.updated, value=excluded.value",
                  params![key, now(), value]);
    }
    pub fn mem_del(&self, key: &str) { self.exec("DELETE FROM memory WHERE key=?", params![key]); }
    pub fn mem_all(&self) -> Value {
        let mut o = serde_json::Map::new();
        for r in self.q("SELECT key,value FROM memory ORDER BY key", params![]) {
            o.insert(r["key"].as_str().unwrap_or("").into(), r["value"].clone());
        }
        Value::Object(o)
    }
}
