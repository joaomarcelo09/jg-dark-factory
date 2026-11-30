//! The lab memory: what must outlive a session or a handover, in **one SQLite file**
//! (`/lab/memory/memory.db`), searched with FTS5 (BM25 ranking). No server, no vector database,
//! nothing fetched from outside.
//!
//! Scopes follow the roles: the Orchestrator reads and writes the whole lab memory; a Coordinator
//! reads and writes its own project's scope plus the lab entries the Orchestrator shares; workers
//! have no access (their Coordinator briefs them).
//!
//! Semantic search is not turned on: it is reserved for the case where a spike on real lab content
//! shows that keyword search misses too much, and would then live in this same file.

use std::path::Path;

use df_core::redact::redact;
use df_core::roles::{MemoryAccess, Role};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Largest entry body accepted, in bytes.
pub const MAX_BODY: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    Lab,
    Project(String),
}

impl Scope {
    pub fn key(&self) -> String {
        match self {
            Scope::Lab => "lab".into(),
            Scope::Project(p) => format!("project:{p}"),
        }
    }
    pub fn parse(s: &str) -> Result<Scope, MemoryError> {
        match s {
            "lab" => Ok(Scope::Lab),
            _ => s
                .strip_prefix("project:")
                .filter(|p| df_core::paths::valid_name(p))
                .map(|p| Scope::Project(p.into()))
                .ok_or_else(|| {
                    MemoryError::Invalid(format!(
                        "scope \"{s}\" is not \"lab\" or \"project:<name>\""
                    ))
                }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    User,
    Decision,
    Handover,
    Spec,
    Task,
    Ci,
    Lesson,
}

impl Source {
    pub const ALL: [Source; 7] = [
        Source::User,
        Source::Decision,
        Source::Handover,
        Source::Spec,
        Source::Task,
        Source::Ci,
        Source::Lesson,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Source::User => "user",
            Source::Decision => "decision",
            Source::Handover => "handover",
            Source::Spec => "spec",
            Source::Task => "task",
            Source::Ci => "ci",
            Source::Lesson => "lesson",
        }
    }
    pub fn parse(s: &str) -> Result<Source, MemoryError> {
        Source::ALL
            .into_iter()
            .find(|x| x.as_str() == s)
            .ok_or_else(|| MemoryError::Invalid(format!("unknown source \"{s}\"; use one of user, decision, handover, spec, task, ci, lesson")))
    }
    /// Weight in start-up briefs: what the user said and decided matters most.
    fn brief_rank(self) -> i32 {
        match self {
            Source::User => 0,
            Source::Decision => 1,
            Source::Handover => 2,
            Source::Lesson => 3,
            Source::Spec => 4,
            Source::Ci => 5,
            Source::Task => 6,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: i64,
    pub scope: Scope,
    /// A lab entry the Orchestrator shares with every team.
    pub shared: bool,
    pub source: Source,
    pub author: String,
    pub created: String,
    pub title: String,
    pub body: String,
    /// Files or messages the entry came from.
    pub links: Vec<String>,
    pub superseded_by: Option<i64>,
}

/// Who is calling: identity comes from `df-init`, never from the caller's own claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub agent: String,
    pub role: Role,
    /// The Coordinator's project.
    pub project: Option<String>,
}

impl Caller {
    pub fn orchestrator() -> Caller {
        Caller {
            agent: "orchestrator".into(),
            role: Role::Orchestrator,
            project: None,
        }
    }
    pub fn coordinator(project: &str) -> Caller {
        Caller {
            agent: format!("coordinator-{project}"),
            role: Role::Coordinator,
            project: Some(project.into()),
        }
    }
    /// The host (desktop): sees and edits everything, like the Orchestrator.
    pub fn user() -> Caller {
        Caller {
            agent: "user".into(),
            role: Role::Orchestrator,
            project: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("{0}")]
    Denied(String),
    #[error("{0}")]
    Invalid(String),
    #[error("no memory entry {0}")]
    NotFound(i64),
    #[error("memory database error: {0}")]
    Db(#[from] rusqlite::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEntry {
    pub scope: Scope,
    pub shared: bool,
    pub source: Source,
    pub title: String,
    pub body: String,
    pub links: Vec<String>,
}

pub struct Memory {
    conn: Connection,
}

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS entries (
    id INTEGER PRIMARY KEY,
    scope TEXT NOT NULL,
    shared INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL,
    author TEXT NOT NULL,
    created TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL,
    links TEXT NOT NULL DEFAULT '[]',
    digest TEXT NOT NULL,
    superseded_by INTEGER REFERENCES entries(id) ON DELETE SET NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS entries_dedup ON entries(scope, digest);
CREATE INDEX IF NOT EXISTS entries_scope ON entries(scope, superseded_by);
CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
    title, body, content='entries', content_rowid='id',
    tokenize = \"unicode61 tokenchars '-_/'\"
);
CREATE TRIGGER IF NOT EXISTS entries_ai AFTER INSERT ON entries BEGIN
    INSERT INTO entries_fts(rowid, title, body) VALUES (new.id, new.title, new.body);
END;
CREATE TRIGGER IF NOT EXISTS entries_ad AFTER DELETE ON entries BEGIN
    INSERT INTO entries_fts(entries_fts, rowid, title, body) VALUES ('delete', old.id, old.title, old.body);
END;
CREATE TRIGGER IF NOT EXISTS entries_au AFTER UPDATE OF title, body ON entries BEGIN
    INSERT INTO entries_fts(entries_fts, rowid, title, body) VALUES ('delete', old.id, old.title, old.body);
    INSERT INTO entries_fts(rowid, title, body) VALUES (new.id, new.title, new.body);
END;
";

fn digest(title: &str, body: &str) -> String {
    let norm: String = format!("{title}\n{body}")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    hex::encode(Sha256::digest(norm.as_bytes()))
}

/// Builds an FTS5 query: every word quoted (so ids, paths and error text are literal), all words
/// required.
fn fts_query(q: &str, any: bool) -> String {
    q.split_whitespace()
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(if any { " OR " } else { " " })
}

impl Memory {
    pub fn open(path: &Path) -> Result<Memory, MemoryError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| {
                MemoryError::Invalid(format!("cannot create {}: {e}", dir.display()))
            })?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Memory { conn })
    }

    pub fn open_in_memory() -> Result<Memory, MemoryError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(Memory { conn })
    }

    fn check_access(caller: &Caller, scope: &Scope, write: bool) -> Result<(), MemoryError> {
        match caller.role.memory_access() {
            MemoryAccess::WholeLab => Ok(()),
            MemoryAccess::None => Err(MemoryError::Denied(format!(
                "{} ({}) has no memory access: workers get what they need in their brief from their Coordinator",
                caller.agent, caller.role
            ))),
            MemoryAccess::OwnProject => {
                let own = caller.project.as_deref().unwrap_or("");
                match scope {
                    Scope::Project(p) if p == own => Ok(()),
                    Scope::Lab if !write => Ok(()),
                    Scope::Lab => Err(MemoryError::Denied(format!(
                        "{} cannot write lab-level memory; ask the Orchestrator to record or share it",
                        caller.agent
                    ))),
                    Scope::Project(p) => Err(MemoryError::Denied(format!(
                        "{} can only use project \"{own}\"'s memory, not \"{p}\"",
                        caller.agent
                    ))),
                }
            }
        }
    }

    /// SQL filter (and params) for what a caller may read.
    fn visible(caller: &Caller) -> Result<(String, Vec<String>), MemoryError> {
        match caller.role.memory_access() {
            MemoryAccess::WholeLab => Ok(("1".into(), vec![])),
            MemoryAccess::OwnProject => Ok((
                "(e.scope = ?1 OR (e.scope = 'lab' AND e.shared = 1))".into(),
                vec![Scope::Project(caller.project.clone().unwrap_or_default()).key()],
            )),
            MemoryAccess::None => Err(MemoryError::Denied(format!(
                "{} ({}) has no memory access: workers get what they need in their brief from their Coordinator",
                caller.agent, caller.role
            ))),
        }
    }

    /// Adds an entry. Secrets are redacted first; an identical entry in the same scope is merged
    /// (its links are added to the existing one) and its id returned.
    pub fn add(&self, caller: &Caller, e: NewEntry) -> Result<i64, MemoryError> {
        Self::add_on(&self.conn, caller, e)
    }

    fn add_on(conn: &Connection, caller: &Caller, e: NewEntry) -> Result<i64, MemoryError> {
        Self::check_access(caller, &e.scope, true)?;
        if e.shared && (caller.role != Role::Orchestrator || e.scope != Scope::Lab) {
            return Err(MemoryError::Denied(
                "only the Orchestrator shares lab entries with teams".into(),
            ));
        }
        let title = redact(e.title.trim());
        let body = redact(e.body.trim());
        if body.is_empty() {
            return Err(MemoryError::Invalid("an entry needs a body".into()));
        }
        if body.len() > MAX_BODY {
            return Err(MemoryError::Invalid(format!(
                "entry is {} bytes; the limit is {MAX_BODY}. Store a summary and link the file instead",
                body.len()
            )));
        }
        let links: Vec<String> = e.links.iter().map(|l| redact(l)).collect();
        let d = digest(&title, &body);
        let scope = e.scope.key();
        if let Some((id, old_links)) = conn
            .query_row(
                "SELECT id, links FROM entries WHERE scope = ?1 AND digest = ?2",
                params![scope, d],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            let mut merged: Vec<String> = serde_json::from_str(&old_links).unwrap_or_default();
            for l in links {
                if !merged.contains(&l) {
                    merged.push(l);
                }
            }
            conn.execute(
                "UPDATE entries SET links = ?1, shared = MAX(shared, ?2), superseded_by = NULL WHERE id = ?3",
                params![serde_json::to_string(&merged).unwrap(), e.shared as i32, id],
            )?;
            return Ok(id);
        }
        conn.execute(
            "INSERT INTO entries (scope, shared, source, author, created, title, body, links, digest) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                scope,
                e.shared as i32,
                e.source.as_str(),
                caller.agent,
                chrono::Utc::now().to_rfc3339(),
                title,
                body,
                serde_json::to_string(&links).unwrap(),
                d
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
        let scope: String = r.get("scope")?;
        let source: String = r.get("source")?;
        let links: String = r.get("links")?;
        Ok(Entry {
            id: r.get("id")?,
            scope: Scope::parse(&scope).unwrap_or(Scope::Lab),
            shared: r.get::<_, i32>("shared")? != 0,
            source: Source::parse(&source).unwrap_or(Source::Lesson),
            author: r.get("author")?,
            created: r.get("created")?,
            title: r.get("title")?,
            body: r.get("body")?,
            links: serde_json::from_str(&links).unwrap_or_default(),
            superseded_by: r.get("superseded_by")?,
        })
    }

    pub fn get(&self, caller: &Caller, id: i64) -> Result<Entry, MemoryError> {
        let (filter, p) = Self::visible(caller)?;
        let sql = format!(
            "SELECT e.* FROM entries e WHERE e.id = ?{} AND {filter}",
            p.len() + 1
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut args: Vec<&dyn rusqlite::ToSql> =
            p.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        args.push(&id);
        stmt.query_row(args.as_slice(), Self::row)
            .optional()?
            .ok_or(MemoryError::NotFound(id))
    }

    /// Full-text search, best first (BM25; title matches weigh more). Superseded entries are left
    /// out unless asked for. All words are required; if nothing matches, any word may match.
    pub fn search(
        &self,
        caller: &Caller,
        query: &str,
        limit: usize,
        include_superseded: bool,
    ) -> Result<Vec<Entry>, MemoryError> {
        let (filter, p) = Self::visible(caller)?;
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let sup = if include_superseded {
            ""
        } else {
            "AND e.superseded_by IS NULL"
        };
        let n = p.len();
        let sql = format!(
            "SELECT e.* FROM entries_fts f JOIN entries e ON e.id = f.rowid
             WHERE entries_fts MATCH ?{} AND {filter} {sup}
             ORDER BY bm25(entries_fts, 4.0, 1.0) LIMIT ?{}",
            n + 1,
            n + 2
        );
        for any in [false, true] {
            let q = fts_query(query, any);
            let mut stmt = self.conn.prepare(&sql)?;
            let lim = limit as i64;
            let mut args: Vec<&dyn rusqlite::ToSql> =
                p.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            args.push(&q);
            args.push(&lim);
            let rows: Vec<Entry> = stmt
                .query_map(args.as_slice(), Self::row)?
                .collect::<Result<_, _>>()?;
            if !rows.is_empty() || any {
                return Ok(rows);
            }
        }
        Ok(Vec::new())
    }

    /// Marks `old` as superseded by `new` (both must be writable by the caller).
    pub fn supersede(&self, caller: &Caller, old: i64, new: i64) -> Result<(), MemoryError> {
        let o = self.get(caller, old)?;
        let n = self.get(caller, new)?;
        Self::check_access(caller, &o.scope, true)?;
        Self::check_access(caller, &n.scope, true)?;
        if old == new {
            return Err(MemoryError::Invalid(
                "an entry cannot supersede itself".into(),
            ));
        }
        self.conn.execute(
            "UPDATE entries SET superseded_by = ?1 WHERE id = ?2",
            params![new, old],
        )?;
        Ok(())
    }

    /// Edits an entry's title and body (the desktop's edit). Redacted like `add`.
    pub fn edit(
        &self,
        caller: &Caller,
        id: i64,
        title: &str,
        body: &str,
    ) -> Result<(), MemoryError> {
        let e = self.get(caller, id)?;
        Self::check_access(caller, &e.scope, true)?;
        let (title, body) = (redact(title.trim()), redact(body.trim()));
        if body.is_empty() || body.len() > MAX_BODY {
            return Err(MemoryError::Invalid(format!(
                "body must be 1..={MAX_BODY} bytes"
            )));
        }
        self.conn.execute(
            "UPDATE entries SET title = ?1, body = ?2, digest = ?3 WHERE id = ?4",
            params![title, body, digest(&title, &body), id],
        )?;
        Ok(())
    }

    /// Deletes an entry for good.
    pub fn forget(&self, caller: &Caller, id: i64) -> Result<(), MemoryError> {
        let e = self.get(caller, id)?;
        Self::check_access(caller, &e.scope, true)?;
        self.conn
            .execute("DELETE FROM entries WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Rebuilds the full-text index from the entries (its sources).
    pub fn rebuild_index(&self) -> Result<(), MemoryError> {
        self.conn.execute(
            "INSERT INTO entries_fts(entries_fts) VALUES ('rebuild')",
            [],
        )?;
        Ok(())
    }

    /// Every entry a caller can see, newest first (the desktop's memory view).
    pub fn list(&self, caller: &Caller, limit: usize) -> Result<Vec<Entry>, MemoryError> {
        let (filter, p) = Self::visible(caller)?;
        let sql = format!(
            "SELECT e.* FROM entries e WHERE {filter} ORDER BY e.id DESC LIMIT ?{}",
            p.len() + 1
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let lim = limit as i64;
        let mut args: Vec<&dyn rusqlite::ToSql> =
            p.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        args.push(&lim);
        Ok(stmt
            .query_map(args.as_slice(), Self::row)?
            .collect::<Result<_, _>>()?)
    }

    /// A short start-up or handover brief: the caller's most important current entries, within
    /// `token_budget` (about 4 characters per token). Never a dump.
    pub fn brief(&self, caller: &Caller, token_budget: usize) -> Result<String, MemoryError> {
        let mut entries: Vec<Entry> = self
            .list(caller, 500)?
            .into_iter()
            .filter(|e| e.superseded_by.is_none())
            .collect();
        entries.sort_by_key(|e| (e.source.brief_rank(), std::cmp::Reverse(e.id)));
        let budget = token_budget * 4;
        let mut out = String::from(
            "Lab memory (most relevant first; search with `dark-factory memory search`):\n",
        );
        for e in entries {
            let line = format!(
                "- [{}#{}] {}{}\n",
                e.source.as_str(),
                e.id,
                if e.title.is_empty() {
                    String::new()
                } else {
                    format!("{}: ", e.title)
                },
                e.body.replace('\n', " ")
            );
            let line: String = if line.len() > 400 {
                format!(
                    "{}…\n",
                    &line[..line.char_indices().nth(396).map_or(line.len(), |(i, _)| i)]
                )
            } else {
                line
            };
            if out.len() + line.len() > budget {
                break;
            }
            out.push_str(&line);
        }
        Ok(out)
    }

    pub fn count(&self) -> Result<i64, MemoryError> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))?)
    }

    /// Bulk insert for tests and imports (one transaction).
    pub fn add_many(&mut self, caller: &Caller, entries: Vec<NewEntry>) -> Result<(), MemoryError> {
        let tx = self.conn.transaction()?;
        for e in entries {
            Self::add_on(&tx, caller, e)?;
        }
        tx.commit()?;
        Ok(())
    }
}
