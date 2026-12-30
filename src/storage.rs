use crate::models::{
    SearchHit, Session, SessionStatus, Speaker, TranscriptSegment, WebhookConfig, WebhookDelivery,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Debug, Default, Clone)]
pub struct ListSessionsFilter {
    pub status: Option<String>,
    pub tag: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Default, Clone)]
pub struct SearchQuery {
    pub query: String,
    pub speaker: Option<Speaker>,
    pub session_id: Option<Uuid>,
    pub limit: usize,
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("failed to create database directory {}", parent.display())
                })?;
            }
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open SQLite database {}", path.display()))?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed to open in-memory SQLite")?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            PRAGMA synchronous = NORMAL;

            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                source TEXT NOT NULL,
                status TEXT NOT NULL,
                provider TEXT NOT NULL,
                started_at TEXT NOT NULL,
                ended_at TEXT,
                audio_path TEXT,
                tags_json TEXT NOT NULL DEFAULT '[]',
                metadata_json TEXT NOT NULL DEFAULT '{}'
            );

            CREATE INDEX IF NOT EXISTS idx_sessions_started_at ON sessions(started_at DESC);
            CREATE INDEX IF NOT EXISTS idx_sessions_status ON sessions(status);

            CREATE TABLE IF NOT EXISTS segments (
                rowid_id INTEGER PRIMARY KEY AUTOINCREMENT,
                id TEXT NOT NULL UNIQUE,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                seq INTEGER NOT NULL,
                speaker TEXT NOT NULL,
                text TEXT NOT NULL,
                start_ms INTEGER NOT NULL,
                end_ms INTEGER NOT NULL,
                confidence REAL,
                language TEXT,
                provider TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_segments_session_seq ON segments(session_id, seq);
            CREATE INDEX IF NOT EXISTS idx_segments_created_at ON segments(created_at DESC);

            CREATE VIRTUAL TABLE IF NOT EXISTS segments_fts USING fts5(
                text,
                speaker UNINDEXED,
                session_id UNINDEXED,
                content='segments',
                content_rowid='rowid_id',
                tokenize='porter unicode61'
            );

            CREATE TRIGGER IF NOT EXISTS segments_ai AFTER INSERT ON segments BEGIN
                INSERT INTO segments_fts(rowid, text, speaker, session_id)
                VALUES (new.rowid_id, new.text, new.speaker, new.session_id);
            END;

            CREATE TRIGGER IF NOT EXISTS segments_ad AFTER DELETE ON segments BEGIN
                INSERT INTO segments_fts(segments_fts, rowid, text, speaker, session_id)
                VALUES ('delete', old.rowid_id, old.text, old.speaker, old.session_id);
            END;

            CREATE TRIGGER IF NOT EXISTS segments_au AFTER UPDATE ON segments BEGIN
                INSERT INTO segments_fts(segments_fts, rowid, text, speaker, session_id)
                VALUES ('delete', old.rowid_id, old.text, old.speaker, old.session_id);
                INSERT INTO segments_fts(rowid, text, speaker, session_id)
                VALUES (new.rowid_id, new.text, new.speaker, new.session_id);
            END;

            CREATE TABLE IF NOT EXISTS webhooks (
                id TEXT PRIMARY KEY,
                url TEXT NOT NULL,
                secret TEXT,
                events_json TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS webhook_deliveries (
                id TEXT PRIMARY KEY,
                webhook_id TEXT NOT NULL REFERENCES webhooks(id) ON DELETE CASCADE,
                event_type TEXT NOT NULL,
                status_code INTEGER,
                success INTEGER NOT NULL,
                attempts INTEGER NOT NULL,
                error TEXT,
                delivered_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_deliveries_delivered_at ON webhook_deliveries(delivered_at DESC);
            "#,
        )
        .context("failed to initialize VoxTray SQLite schema")?;

        // Any sessions left in 'recording' or 'paused' state from a previous abrupt crash
        // should be marked stopped on startup so state stays clean.
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE sessions SET status = 'stopped', ended_at = COALESCE(ended_at, ?1) WHERE status IN ('recording', 'paused')",
            params![now],
        )?;
        Ok(())
    }

    pub fn create_session(&self, session: &Session) -> Result<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO sessions (id, title, source, status, provider, started_at, ended_at, audio_path, tags_json, metadata_json)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                session.id.to_string(),
                session.title,
                session.source,
                session.status.as_str(),
                session.provider,
                session.started_at.to_rfc3339(),
                session.ended_at.map(|t| t.to_rfc3339()),
                session.audio_path,
                serde_json::to_string(&session.tags)?,
                serde_json::to_string(&session.metadata)?,
            ],
        )?;
        Ok(())
    }

    pub fn update_session_status(
        &self,
        session_id: Uuid,
        status: SessionStatus,
        ended_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            "UPDATE sessions SET status = ?1, ended_at = COALESCE(?2, ended_at) WHERE id = ?3",
            params![
                status.as_str(),
                ended_at.map(|t| t.to_rfc3339()),
                session_id.to_string()
            ],
        )?;
        Ok(())
    }

    pub fn update_session_metadata(
        &self,
        session_id: Uuid,
        title: Option<String>,
        tags: Option<Vec<String>>,
        metadata: Option<HashMap<String, serde_json::Value>>,
    ) -> Result<Option<Session>> {
        let existing = match self.get_session(session_id)? {
            Some(s) => s,
            None => return Ok(None),
        };
        let new_title = title.unwrap_or(existing.title);
        let new_tags = tags.unwrap_or(existing.tags);
        let mut new_meta = existing.metadata;
        if let Some(m) = metadata {
            for (k, v) in m {
                new_meta.insert(k, v);
            }
        }
        {
            let conn = self.conn.lock().expect("storage mutex poisoned");
            conn.execute(
                "UPDATE sessions SET title = ?1, tags_json = ?2, metadata_json = ?3 WHERE id = ?4",
                params![
                    new_title,
                    serde_json::to_string(&new_tags)?,
                    serde_json::to_string(&new_meta)?,
                    session_id.to_string(),
                ],
            )?;
        }
        self.get_session(session_id)
    }

    pub fn get_session(&self, session_id: Uuid) -> Result<Option<Session>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let row = conn
            .query_row(
                r#"
                SELECT s.id, s.title, s.source, s.status, s.provider, s.started_at, s.ended_at,
                       s.audio_path, s.tags_json, s.metadata_json,
                       (SELECT COUNT(*) FROM segments seg WHERE seg.session_id = s.id) AS seg_count
                FROM sessions s
                WHERE s.id = ?1
                "#,
                params![session_id.to_string()],
                row_to_session,
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_sessions(&self, filter: &ListSessionsFilter) -> Result<Vec<Session>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let limit = if filter.limit == 0 { 50 } else { filter.limit.min(500) };

        let mut sql = String::from(
            r#"
            SELECT s.id, s.title, s.source, s.status, s.provider, s.started_at, s.ended_at,
                   s.audio_path, s.tags_json, s.metadata_json,
                   (SELECT COUNT(*) FROM segments seg WHERE seg.session_id = s.id) AS seg_count
            FROM sessions s
            WHERE 1=1
            "#,
        );
        let mut boxed_params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

        if let Some(status) = &filter.status {
            sql.push_str(" AND s.status = ?");
            boxed_params.push(Box::new(status.clone()));
        }
        if let Some(since) = &filter.since {
            sql.push_str(" AND s.started_at >= ?");
            boxed_params.push(Box::new(since.to_rfc3339()));
        }
        if let Some(until) = &filter.until {
            sql.push_str(" AND s.started_at <= ?");
            boxed_params.push(Box::new(until.to_rfc3339()));
        }
        sql.push_str(" ORDER BY s.started_at DESC LIMIT ? OFFSET ?");
        boxed_params.push(Box::new(limit as i64));
        boxed_params.push(Box::new(filter.offset as i64));

        let param_refs: Vec<&dyn rusqlite::ToSql> =
            boxed_params.iter().map(|b| b.as_ref()).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(param_refs.as_slice(), row_to_session)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        if let Some(tag) = &filter.tag {
            let tag_lower = tag.to_ascii_lowercase();
            Ok(rows
                .into_iter()
                .filter(|s| s.tags.iter().any(|t| t.to_ascii_lowercase() == tag_lower))
                .collect())
        } else {
            Ok(rows)
        }
    }

    pub fn delete_session(&self, session_id: Uuid) -> Result<bool> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let affected = conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            params![session_id.to_string()],
        )?;
        Ok(affected > 0)
    }

    pub fn insert_segment(&self, seg: &TranscriptSegment) -> Result<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO segments (id, session_id, seq, speaker, text, start_ms, end_ms, confidence, language, provider, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            "#,
            params![
                seg.id.to_string(),
                seg.session_id.to_string(),
                seg.seq,
                seg.speaker.as_str(),
                seg.text,
                seg.start_ms,
                seg.end_ms,
                seg.confidence,
                seg.language,
                seg.provider,
                seg.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn next_segment_seq(&self, session_id: Uuid) -> Result<i64> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let next: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM segments WHERE session_id = ?1",
            params![session_id.to_string()],
            |r| r.get(0),
        )?;
        Ok(next)
    }

    pub fn get_segments(&self, session_id: Uuid) -> Result<Vec<TranscriptSegment>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT id, session_id, seq, speaker, text, start_ms, end_ms, confidence, language, provider, created_at
            FROM segments
            WHERE session_id = ?1
            ORDER BY seq ASC
            "#,
        )?;
        let rows = stmt
            .query_map(params![session_id.to_string()], row_to_segment)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Retrieve recent transcript segments across all sessions within the last `minutes` minutes.
    /// Designed for proactive AI assistants (Jarvis) to pull live conversational context.
    pub fn get_recent_segments(
        &self,
        minutes: i64,
        limit: usize,
    ) -> Result<Vec<(String, TranscriptSegment)>> {
        let cutoff = (Utc::now() - Duration::minutes(minutes.max(1))).to_rfc3339();
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT s.title, seg.id, seg.session_id, seg.seq, seg.speaker, seg.text,
                   seg.start_ms, seg.end_ms, seg.confidence, seg.language, seg.provider, seg.created_at
            FROM segments seg
            JOIN sessions s ON s.id = seg.session_id
            WHERE seg.created_at >= ?1
            ORDER BY seg.created_at ASC
            LIMIT ?2
            "#,
        )?;
        let rows = stmt
            .query_map(params![cutoff, limit.min(1000) as i64], |r| {
                let title: String = r.get(0)?;
                let seg = TranscriptSegment {
                    id: parse_uuid(&r.get::<_, String>(1)?),
                    session_id: parse_uuid(&r.get::<_, String>(2)?),
                    seq: r.get(3)?,
                    speaker: Speaker::from_str_loose(&r.get::<_, String>(4)?),
                    text: r.get(5)?,
                    start_ms: r.get(6)?,
                    end_ms: r.get(7)?,
                    confidence: r.get(8)?,
                    language: r.get(9)?,
                    provider: r.get(10)?,
                    created_at: parse_dt(&r.get::<_, String>(11)?),
                };
                Ok((title, seg))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Full-text search across all persisted transcript segments using SQLite FTS5 + BM25.
    pub fn search_segments(&self, q: &SearchQuery) -> Result<Vec<SearchHit>> {
        let trimmed = q.query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let fts_query = sanitize_fts5_query(trimmed);
        let limit = if q.limit == 0 { 25 } else { q.limit.min(200) };

        let conn = self.conn.lock().expect("storage mutex poisoned");
        let mut sql = String::from(
            r#"
            SELECT seg.id, seg.session_id, seg.seq, seg.speaker, seg.text, seg.start_ms,
                   seg.end_ms, seg.confidence, seg.language, seg.provider, seg.created_at,
                   s.title, s.started_at,
                   snippet(segments_fts, 0, '[', ']', '...', 18) AS snip,
                   bm25(segments_fts) AS score
            FROM segments_fts
            JOIN segments seg ON seg.rowid_id = segments_fts.rowid
            JOIN sessions s ON s.id = seg.session_id
            WHERE segments_fts MATCH ?1
            "#,
        );
        let mut boxed_params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(fts_query)];

        if let Some(speaker) = q.speaker {
            sql.push_str(" AND seg.speaker = ?");
            boxed_params.push(Box::new(speaker.as_str().to_string()));
        }
        if let Some(sid) = q.session_id {
            sql.push_str(" AND seg.session_id = ?");
            boxed_params.push(Box::new(sid.to_string()));
        }
        sql.push_str(" ORDER BY score ASC LIMIT ?");
        boxed_params.push(Box::new(limit as i64));

        let param_refs: Vec<&dyn rusqlite::ToSql> =
            boxed_params.iter().map(|b| b.as_ref()).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(param_refs.as_slice(), |r| {
                let segment = TranscriptSegment {
                    id: parse_uuid(&r.get::<_, String>(0)?),
                    session_id: parse_uuid(&r.get::<_, String>(1)?),
                    seq: r.get(2)?,
                    speaker: Speaker::from_str_loose(&r.get::<_, String>(3)?),
                    text: r.get(4)?,
                    start_ms: r.get(5)?,
                    end_ms: r.get(6)?,
                    confidence: r.get(7)?,
                    language: r.get(8)?,
                    provider: r.get(9)?,
                    created_at: parse_dt(&r.get::<_, String>(10)?),
                };
                Ok(SearchHit {
                    segment,
                    session_title: r.get(11)?,
                    session_started_at: parse_dt(&r.get::<_, String>(12)?),
                    snippet: r.get(13)?,
                    score: r.get(14)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(rows)
    }

    // ---- Webhooks ----

    pub fn upsert_webhook(&self, wh: &WebhookConfig) -> Result<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO webhooks (id, url, secret, events_json, enabled, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(id) DO UPDATE SET
                url = excluded.url,
                secret = excluded.secret,
                events_json = excluded.events_json,
                enabled = excluded.enabled
            "#,
            params![
                wh.id.to_string(),
                wh.url,
                wh.secret,
                serde_json::to_string(&wh.events)?,
                if wh.enabled { 1 } else { 0 },
                wh.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_webhooks(&self, include_secrets: bool) -> Result<Vec<WebhookConfig>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, url, secret, events_json, enabled, created_at FROM webhooks ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let raw_secret: Option<String> = r.get(2)?;
                let has_secret = raw_secret.as_deref().is_some_and(|s| !s.is_empty());
                let events_json: String = r.get(3)?;
                let events: Vec<String> = serde_json::from_str(&events_json).unwrap_or_default();
                Ok(WebhookConfig {
                    id: parse_uuid(&r.get::<_, String>(0)?),
                    url: r.get(1)?,
                    secret: if include_secrets { raw_secret } else { None },
                    has_secret,
                    events,
                    enabled: r.get::<_, i64>(4)? != 0,
                    created_at: parse_dt(&r.get::<_, String>(5)?),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_webhook(&self, id: Uuid, include_secret: bool) -> Result<Option<WebhookConfig>> {
        let all = self.list_webhooks(include_secret)?;
        Ok(all.into_iter().find(|w| w.id == id))
    }

    pub fn delete_webhook(&self, id: Uuid) -> Result<bool> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let n = conn.execute("DELETE FROM webhooks WHERE id = ?1", params![id.to_string()])?;
        Ok(n > 0)
    }

    pub fn record_webhook_delivery(&self, d: &WebhookDelivery) -> Result<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO webhook_deliveries (id, webhook_id, event_type, status_code, success, attempts, error, delivered_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            "#,
            params![
                d.id.to_string(),
                d.webhook_id.to_string(),
                d.event_type,
                d.status_code.map(|c| c as i64),
                if d.success { 1 } else { 0 },
                d.attempts as i64,
                d.error,
                d.delivered_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_webhook_deliveries(&self, limit: usize) -> Result<Vec<WebhookDelivery>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT id, webhook_id, event_type, status_code, success, attempts, error, delivered_at
            FROM webhook_deliveries
            ORDER BY delivered_at DESC
            LIMIT ?1
            "#,
        )?;
        let rows = stmt
            .query_map(params![limit.min(500) as i64], |r| {
                let code: Option<i64> = r.get(3)?;
                Ok(WebhookDelivery {
                    id: parse_uuid(&r.get::<_, String>(0)?),
                    webhook_id: parse_uuid(&r.get::<_, String>(1)?),
                    event_type: r.get(2)?,
                    status_code: code.map(|c| c as u16),
                    success: r.get::<_, i64>(4)? != 0,
                    attempts: r.get::<_, i64>(5)? as u32,
                    error: r.get(6)?,
                    delivered_at: parse_dt(&r.get::<_, String>(7)?),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn stats(&self) -> Result<(usize, usize, usize)> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let sessions: i64 = conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
        let segments: i64 = conn.query_row("SELECT COUNT(*) FROM segments", [], |r| r.get(0))?;
        let webhooks: i64 =
            conn.query_row("SELECT COUNT(*) FROM webhooks WHERE enabled = 1", [], |r| r.get(0))?;
        Ok((sessions as usize, segments as usize, webhooks as usize))
    }
}

fn row_to_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    let tags_json: String = r.get(8)?;
    let meta_json: String = r.get(9)?;
    let ended_raw: Option<String> = r.get(6)?;
    Ok(Session {
        id: parse_uuid(&r.get::<_, String>(0)?),
        title: r.get(1)?,
        source: r.get(2)?,
        status: SessionStatus::from_db(&r.get::<_, String>(3)?),
        provider: r.get(4)?,
        started_at: parse_dt(&r.get::<_, String>(5)?),
        ended_at: ended_raw.map(|s| parse_dt(&s)),
        audio_path: r.get(7)?,
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        metadata: serde_json::from_str(&meta_json).unwrap_or_default(),
        segment_count: r.get::<_, i64>(10)? as usize,
    })
}

fn row_to_segment(r: &rusqlite::Row<'_>) -> rusqlite::Result<TranscriptSegment> {
    Ok(TranscriptSegment {
        id: parse_uuid(&r.get::<_, String>(0)?),
        session_id: parse_uuid(&r.get::<_, String>(1)?),
        seq: r.get(2)?,
        speaker: Speaker::from_str_loose(&r.get::<_, String>(3)?),
        text: r.get(4)?,
        start_ms: r.get(5)?,
        end_ms: r.get(6)?,
        confidence: r.get(7)?,
        language: r.get(8)?,
        provider: r.get(9)?,
        created_at: parse_dt(&r.get::<_, String>(10)?),
    })
}

fn parse_uuid(s: &str) -> Uuid {
    Uuid::parse_str(s).unwrap_or_else(|_| Uuid::nil())
}

fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

/// Convert a user search string into a safe FTS5 query while preserving explicit phrases.
fn sanitize_fts5_query(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        return trimmed.to_string();
    }
    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .filter_map(|word| {
            let cleaned: String = word
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                Some(format!("\"{cleaned}\"*"))
            }
        })
        .collect();
    if tokens.is_empty() {
        format!("\"{}\"", trimmed.replace('"', ""))
    } else {
        tokens.join(" AND ")
    }
}
