use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub message_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaAsset {
    pub id: String,
    pub kind: String, // "upload" | "generated_image" | "generated_video"
    pub rel_path: String,
    pub mime_type: String,
    pub original_name: String,
    pub width: u32,
    pub height: u32,
    pub duration_secs: Option<f64>,
    pub byte_size: u64,
    pub sha256: String,
    #[serde(default)]
    pub starred: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GalleryFilter {
    All,
    Starred,
    Images,
    Videos,
}

impl GalleryFilter {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "starred" | "favorites" => Self::Starred,
            "images" | "image" => Self::Images,
            "videos" | "video" => Self::Videos,
            _ => Self::All,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Starred => "starred",
            Self::Images => "images",
            Self::Videos => "videos",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GalleryItem {
    pub asset: MediaAsset,
    pub thread_id: String,
    pub prompt: String,
    pub workflow_used: Option<String>,
    pub stack_used: Option<String>,
}

impl MediaAsset {
    pub fn public_url(&self) -> String {
        format!("/media/{}", self.rel_path.trim_start_matches('/'))
    }

    pub fn is_video(&self) -> bool {
        self.kind == "generated_video"
            || self.kind == "upload_video"
            || self.mime_type.starts_with("video/")
    }

    pub fn is_uploaded_video(&self) -> bool {
        self.kind == "upload_video"
    }

    pub fn is_audio(&self) -> bool {
        self.kind == "upload_audio" || self.mime_type.starts_with("audio/")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub thread_id: String,
    pub role: String, // "user" | "assistant"
    pub prompt: String,
    pub enhanced_prompt: Option<String>,
    pub mode_requested: String,
    pub aspect_requested: String,
    pub duration_secs: Option<f64>,
    pub workflow_used: Option<String>,
    pub stack_used: Option<String>,
    pub director_notes: Option<String>,
    pub status: String, // "completed" | "queued" | "running" | "failed"
    pub error_text: Option<String>,
    pub output_asset: Option<MediaAsset>,
    pub reference_assets: Vec<MediaAsset>,
    pub job_id: Option<String>,
    pub seed: Option<u64>,
    pub steps: Option<u32>,
    pub elapsed_ms: Option<i64>,
    pub created_at: String,
    /// Whether the executed plan was recorded (enables "Upgrade to HD" / "Extend +5s").
    pub has_plan: bool,
}

#[derive(Debug, Clone)]
pub struct NewGenerationTurn {
    pub thread_id: String,
    pub prompt: String,
    pub mode_requested: String,
    pub aspect_requested: String,
    pub duration_secs: Option<f64>,
    pub reference_asset_ids: Vec<String>,
    pub job_id: String,
}

#[derive(Debug, Clone)]
pub struct TurnIds {
    pub user_message_id: String,
    pub assistant_message_id: String,
}

#[derive(Debug, Clone)]
pub struct AssistantCompletion {
    pub assistant_message_id: String,
    pub enhanced_prompt: String,
    pub workflow_used: String,
    pub stack_used: String,
    pub director_notes: String,
    pub output_asset_id: String,
    pub seed: u64,
    pub steps: u32,
    pub elapsed_ms: i64,
    /// Serialized executed plan (`director::PlanRecord`), when the job was a fresh generation.
    pub plan_json: Option<String>,
}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed creating db parent dir {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed opening sqlite db at {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;",
        )?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        db.mark_stale_running_jobs_failed()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS threads (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS assets (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                mime_type TEXT NOT NULL,
                original_name TEXT NOT NULL,
                width INTEGER NOT NULL DEFAULT 0,
                height INTEGER NOT NULL DEFAULT 0,
                duration_secs REAL,
                byte_size INTEGER NOT NULL DEFAULT 0,
                sha256 TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_assets_sha256_kind ON assets(sha256, kind);

            CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
                role TEXT NOT NULL,
                prompt TEXT NOT NULL,
                enhanced_prompt TEXT,
                mode_requested TEXT NOT NULL DEFAULT 'auto',
                aspect_requested TEXT NOT NULL DEFAULT 'auto',
                duration_secs REAL,
                workflow_used TEXT,
                stack_used TEXT,
                director_notes TEXT,
                status TEXT NOT NULL,
                error_text TEXT,
                output_asset_id TEXT REFERENCES assets(id),
                job_id TEXT,
                seed INTEGER,
                steps INTEGER,
                elapsed_ms INTEGER,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_messages_thread_created ON messages(thread_id, created_at);

            CREATE TABLE IF NOT EXISTS message_refs (
                message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                ord INTEGER NOT NULL,
                asset_id TEXT NOT NULL REFERENCES assets(id),
                PRIMARY KEY (message_id, ord)
            );",
        )?;

        // Idempotent schema evolution: add `starred` column on `assets` if missing
        let has_starred: bool = conn
            .prepare("PRAGMA table_info(assets)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(std::result::Result::ok)
            .any(|col| col == "starred");
        if !has_starred {
            conn.execute(
                "ALTER TABLE assets ADD COLUMN starred INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        // Idempotent schema evolution: the executed director plan (JSON) on assistant messages,
        // used by follow-up actions ("Upgrade to HD", "Extend +5s") to re-run the same job.
        let has_plan_json: bool = conn
            .prepare("PRAGMA table_info(messages)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .filter_map(std::result::Result::ok)
            .any(|col| col == "plan_json");
        if !has_plan_json {
            conn.execute("ALTER TABLE messages ADD COLUMN plan_json TEXT", [])?;
        }

        Ok(())
    }

    fn mark_stale_running_jobs_failed(&self) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE messages
             SET status = 'failed',
                 error_text = COALESCE(error_text, 'Server restarted while generation was in progress.')
             WHERE status IN ('queued', 'running')",
            [],
        )?;
        Ok(())
    }

    pub fn ensure_default_thread(&self) -> Result<ThreadSummary> {
        let existing = self.list_threads()?;
        if let Some(first) = existing.into_iter().next() {
            return Ok(first);
        }
        self.create_thread("Studio Session")
    }

    pub fn find_or_create_thread_by_title(&self, title: &str) -> Result<ThreadSummary> {
        let wanted = title.trim();
        let existing = self.list_threads()?;
        if let Some(found) = existing
            .into_iter()
            .find(|t| t.title.eq_ignore_ascii_case(wanted))
        {
            return Ok(found);
        }
        self.create_thread(wanted)
    }

    pub fn create_thread(&self, title: &str) -> Result<ThreadSummary> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let clean_title = if title.trim().is_empty() {
            "New Studio Session"
        } else {
            title.trim()
        };
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO threads (id, title, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, clean_title, now, now],
        )?;
        Ok(ThreadSummary {
            id,
            title: clean_title.to_string(),
            created_at: now.clone(),
            updated_at: now,
            message_count: 0,
        })
    }

    pub fn delete_thread(&self, thread_id: &str) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute("DELETE FROM threads WHERE id = ?1", params![thread_id])?;
        Ok(())
    }

    pub fn get_thread(&self, thread_id: &str) -> Result<Option<ThreadSummary>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.query_row(
            "SELECT t.id, t.title, t.created_at, t.updated_at,
                    (SELECT COUNT(*) FROM messages m WHERE m.thread_id = t.id)
             FROM threads t
             WHERE t.id = ?1",
            params![thread_id],
            |row| {
                Ok(ThreadSummary {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    created_at: row.get(2)?,
                    updated_at: row.get(3)?,
                    message_count: row.get(4)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_threads(&self) -> Result<Vec<ThreadSummary>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT t.id, t.title, t.created_at, t.updated_at,
                    (SELECT COUNT(*) FROM messages m WHERE m.thread_id = t.id)
             FROM threads t
             ORDER BY t.updated_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ThreadSummary {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at: row.get(2)?,
                updated_at: row.get(3)?,
                message_count: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn find_asset_by_sha256(&self, sha256: &str, kind: &str) -> Result<Option<MediaAsset>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.query_row(
            "SELECT id, kind, rel_path, mime_type, original_name, width, height, duration_secs, byte_size, sha256, created_at, starred
             FROM assets WHERE sha256 = ?1 AND kind = ?2 LIMIT 1",
            params![sha256, kind],
            Self::map_asset_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_asset(&self, id: &str) -> Result<Option<MediaAsset>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.query_row(
            "SELECT id, kind, rel_path, mime_type, original_name, width, height, duration_secs, byte_size, sha256, created_at, starred
             FROM assets WHERE id = ?1",
            params![id],
            Self::map_asset_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_assets_ordered(&self, ids: &[String]) -> Result<Vec<MediaAsset>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(asset) = self.get_asset(id)? {
                out.push(asset);
            }
        }
        Ok(out)
    }

    pub fn insert_asset(&self, asset: &MediaAsset) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO assets (id, kind, rel_path, mime_type, original_name, width, height, duration_secs, byte_size, sha256, starred, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                asset.id,
                asset.kind,
                asset.rel_path,
                asset.mime_type,
                asset.original_name,
                asset.width,
                asset.height,
                asset.duration_secs,
                asset.byte_size as i64,
                asset.sha256,
                i64::from(asset.starred),
                asset.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn toggle_asset_star(&self, asset_id: &str) -> Result<Option<bool>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let cur: Option<i64> = conn
            .query_row(
                "SELECT starred FROM assets WHERE id = ?1",
                params![asset_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(c) = cur else {
            return Ok(None);
        };
        let next = if c == 0 { 1 } else { 0 };
        conn.execute(
            "UPDATE assets SET starred = ?1 WHERE id = ?2",
            params![next, asset_id],
        )?;
        Ok(Some(next != 0))
    }

    pub fn list_gallery_items(
        &self,
        filter: GalleryFilter,
        search_query: &str,
    ) -> Result<Vec<GalleryItem>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT a.id, a.kind, a.rel_path, a.mime_type, a.original_name, a.width, a.height,
                    a.duration_secs, a.byte_size, a.sha256, a.created_at, a.starred,
                    m.thread_id, m.prompt, m.workflow_used, m.stack_used
             FROM messages m
             JOIN assets a ON a.id = m.output_asset_id
             WHERE m.role = 'assistant' AND m.status = 'completed'
             ORDER BY m.created_at DESC
             LIMIT 150",
        )?;

        let needle = search_query.trim().to_ascii_lowercase();
        let rows = stmt.query_map([], |row| {
            let asset = Self::map_asset_row(row)?;
            Ok(GalleryItem {
                asset,
                thread_id: row.get(12)?,
                prompt: row.get(13)?,
                workflow_used: row.get(14)?,
                stack_used: row.get(15)?,
            })
        })?;

        let mut items = Vec::new();
        for r in rows {
            let item = r?;
            let passes_filter = match filter {
                GalleryFilter::All => true,
                GalleryFilter::Starred => item.asset.starred,
                GalleryFilter::Images => !item.asset.is_video(),
                GalleryFilter::Videos => item.asset.is_video(),
            };
            if !passes_filter {
                continue;
            }
            if !needle.is_empty() && !item.prompt.to_ascii_lowercase().contains(&needle) {
                continue;
            }
            items.push(item);
        }
        Ok(items)
    }

    pub fn create_generation_turn(&self, turn: &NewGenerationTurn) -> Result<TurnIds> {
        let mut conn = self.conn.lock().expect("db mutex poisoned");
        let tx = conn.transaction()?;
        let user_now = Utc::now();
        let assistant_now = user_now + chrono::Duration::milliseconds(1);
        let user_ts = user_now.to_rfc3339();
        let assistant_ts = assistant_now.to_rfc3339();

        let user_msg_id = Uuid::new_v4().to_string();
        let assistant_msg_id = Uuid::new_v4().to_string();

        tx.execute(
            "INSERT INTO messages (
                id, thread_id, role, prompt, mode_requested, aspect_requested, duration_secs, status, created_at
             ) VALUES (?1, ?2, 'user', ?3, ?4, ?5, ?6, 'completed', ?7)",
            params![
                user_msg_id,
                turn.thread_id,
                turn.prompt,
                turn.mode_requested,
                turn.aspect_requested,
                turn.duration_secs,
                user_ts,
            ],
        )?;

        for (ord, asset_id) in turn.reference_asset_ids.iter().take(16).enumerate() {
            tx.execute(
                "INSERT INTO message_refs (message_id, ord, asset_id) VALUES (?1, ?2, ?3)",
                params![user_msg_id, ord as i64, asset_id],
            )?;
        }

        tx.execute(
            "INSERT INTO messages (
                id, thread_id, role, prompt, mode_requested, aspect_requested, duration_secs, status, job_id, created_at
             ) VALUES (?1, ?2, 'assistant', ?3, ?4, ?5, ?6, 'queued', ?7, ?8)",
            params![
                assistant_msg_id,
                turn.thread_id,
                turn.prompt,
                turn.mode_requested,
                turn.aspect_requested,
                turn.duration_secs,
                turn.job_id,
                assistant_ts,
            ],
        )?;

        for (ord, asset_id) in turn.reference_asset_ids.iter().take(16).enumerate() {
            tx.execute(
                "INSERT INTO message_refs (message_id, ord, asset_id) VALUES (?1, ?2, ?3)",
                params![assistant_msg_id, ord as i64, asset_id],
            )?;
        }

        // Auto-title thread on first prompt if still default
        let current_title: Option<String> = tx
            .query_row(
                "SELECT title FROM threads WHERE id = ?1",
                params![turn.thread_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(title) = current_title {
            if (title == "Studio Session" || title == "New Studio Session")
                && !turn.prompt.trim().is_empty()
            {
                let snippet: String = turn.prompt.trim().chars().take(42).collect();
                let new_title = if turn.prompt.trim().chars().count() > 42 {
                    format!("{snippet}…")
                } else {
                    snippet
                };
                tx.execute(
                    "UPDATE threads SET title = ?1, updated_at = ?2 WHERE id = ?3",
                    params![new_title, assistant_ts, turn.thread_id],
                )?;
            } else {
                tx.execute(
                    "UPDATE threads SET updated_at = ?1 WHERE id = ?2",
                    params![assistant_ts, turn.thread_id],
                )?;
            }
        }

        tx.commit()?;
        Ok(TurnIds {
            user_message_id: user_msg_id,
            assistant_message_id: assistant_msg_id,
        })
    }

    pub fn update_assistant_running(
        &self,
        assistant_message_id: &str,
        workflow_used: &str,
        stack_used: &str,
        enhanced_prompt: &str,
        director_notes: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE messages
             SET status = 'running',
                 workflow_used = ?1,
                 stack_used = ?2,
                 enhanced_prompt = ?3,
                 director_notes = ?4
             WHERE id = ?5",
            params![
                workflow_used,
                stack_used,
                enhanced_prompt,
                director_notes,
                assistant_message_id
            ],
        )?;
        Ok(())
    }

    pub fn complete_assistant_message(&self, done: &AssistantCompletion) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE messages
             SET status = 'completed',
                 enhanced_prompt = ?1,
                 workflow_used = ?2,
                 stack_used = ?3,
                 director_notes = ?4,
                 output_asset_id = ?5,
                 seed = ?6,
                 steps = ?7,
                 elapsed_ms = ?8,
                 plan_json = ?10,
                 error_text = NULL
             WHERE id = ?9",
            params![
                done.enhanced_prompt,
                done.workflow_used,
                done.stack_used,
                done.director_notes,
                done.output_asset_id,
                done.seed as i64,
                done.steps as i64,
                done.elapsed_ms,
                done.assistant_message_id,
                done.plan_json,
            ],
        )?;
        Ok(())
    }

    pub fn fail_assistant_message(
        &self,
        assistant_message_id: &str,
        error_text: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE messages
             SET status = 'failed',
                 error_text = ?1
             WHERE id = ?2",
            params![error_text, assistant_message_id],
        )?;
        Ok(())
    }

    pub fn cancel_assistant_message(&self, assistant_message_id: &str) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE messages
             SET status = 'canceled',
                 error_text = NULL
             WHERE id = ?1",
            params![assistant_message_id],
        )?;
        Ok(())
    }

    pub fn latest_thread_image_asset(&self, thread_id: &str) -> Result<Option<MediaAsset>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.query_row(
            "SELECT a.id, a.kind, a.rel_path, a.mime_type, a.original_name, a.width, a.height, a.duration_secs, a.byte_size, a.sha256, a.created_at, a.starred
             FROM messages m
             JOIN assets a ON a.id = m.output_asset_id
             WHERE m.thread_id = ?1 AND m.status = 'completed' AND a.kind = 'generated_image'
             ORDER BY m.created_at DESC
             LIMIT 1",
            params![thread_id],
            Self::map_asset_row,
        )
        .optional()
        .map_err(Into::into)
    }

    /// The recorded plan of the completed assistant message that produced `asset_id`.
    pub fn plan_json_for_output_asset(&self, asset_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.query_row(
            "SELECT plan_json FROM messages
             WHERE output_asset_id = ?1 AND role = 'assistant' AND status = 'completed'
               AND plan_json IS NOT NULL
             ORDER BY created_at DESC
             LIMIT 1",
            params![asset_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_messages(&self, thread_id: &str) -> Result<Vec<ChatMessage>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT m.id, m.thread_id, m.role, m.prompt, m.enhanced_prompt, m.mode_requested,
                    m.aspect_requested, m.duration_secs, m.workflow_used, m.stack_used,
                    m.director_notes, m.status, m.error_text, m.output_asset_id, m.job_id,
                    m.seed, m.steps, m.elapsed_ms, m.created_at,
                    m.plan_json IS NOT NULL
             FROM messages m
             WHERE m.thread_id = ?1
             ORDER BY m.created_at ASC",
        )?;

        struct RawMsg {
            id: String,
            thread_id: String,
            role: String,
            prompt: String,
            enhanced_prompt: Option<String>,
            mode_requested: String,
            aspect_requested: String,
            duration_secs: Option<f64>,
            workflow_used: Option<String>,
            stack_used: Option<String>,
            director_notes: Option<String>,
            status: String,
            error_text: Option<String>,
            output_asset_id: Option<String>,
            job_id: Option<String>,
            seed: Option<i64>,
            steps: Option<i64>,
            elapsed_ms: Option<i64>,
            created_at: String,
            has_plan: bool,
        }

        let raw_rows = stmt.query_map(params![thread_id], |row| {
            Ok(RawMsg {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                role: row.get(2)?,
                prompt: row.get(3)?,
                enhanced_prompt: row.get(4)?,
                mode_requested: row.get(5)?,
                aspect_requested: row.get(6)?,
                duration_secs: row.get(7)?,
                workflow_used: row.get(8)?,
                stack_used: row.get(9)?,
                director_notes: row.get(10)?,
                status: row.get(11)?,
                error_text: row.get(12)?,
                output_asset_id: row.get(13)?,
                job_id: row.get(14)?,
                seed: row.get(15)?,
                steps: row.get(16)?,
                elapsed_ms: row.get(17)?,
                created_at: row.get(18)?,
                has_plan: row.get(19)?,
            })
        })?;

        let mut raws = Vec::new();
        for r in raw_rows {
            raws.push(r?);
        }
        drop(stmt);

        let mut ref_stmt = conn.prepare(
            "SELECT a.id, a.kind, a.rel_path, a.mime_type, a.original_name, a.width, a.height, a.duration_secs, a.byte_size, a.sha256, a.created_at, a.starred
             FROM message_refs mr
             JOIN assets a ON a.id = mr.asset_id
             WHERE mr.message_id = ?1
             ORDER BY mr.ord ASC",
        )?;

        let mut out = Vec::with_capacity(raws.len());
        for raw in raws {
            let output_asset = if let Some(ref aid) = raw.output_asset_id {
                conn.query_row(
                    "SELECT id, kind, rel_path, mime_type, original_name, width, height, duration_secs, byte_size, sha256, created_at, starred
                     FROM assets WHERE id = ?1",
                    params![aid],
                    Self::map_asset_row,
                )
                .optional()?
            } else {
                None
            };

            let ref_rows = ref_stmt.query_map(params![raw.id], Self::map_asset_row)?;
            let mut refs = Vec::new();
            for rr in ref_rows {
                refs.push(rr?);
            }

            out.push(ChatMessage {
                id: raw.id,
                thread_id: raw.thread_id,
                role: raw.role,
                prompt: raw.prompt,
                enhanced_prompt: raw.enhanced_prompt,
                mode_requested: raw.mode_requested,
                aspect_requested: raw.aspect_requested,
                duration_secs: raw.duration_secs,
                workflow_used: raw.workflow_used,
                stack_used: raw.stack_used,
                director_notes: raw.director_notes,
                status: raw.status,
                error_text: raw.error_text,
                output_asset,
                reference_assets: refs,
                job_id: raw.job_id,
                seed: raw.seed.map(|v| v as u64),
                steps: raw.steps.map(|v| v as u32),
                elapsed_ms: raw.elapsed_ms,
                created_at: raw.created_at,
                has_plan: raw.has_plan,
            });
        }
        Ok(out)
    }

    pub fn get_message(&self, message_id: &str) -> Result<Option<ChatMessage>> {
        let thread_id: Option<String> = {
            let conn = self.conn.lock().expect("db mutex poisoned");
            conn.query_row(
                "SELECT thread_id FROM messages WHERE id = ?1",
                params![message_id],
                |r| r.get(0),
            )
            .optional()?
        };
        let Some(tid) = thread_id else {
            return Ok(None);
        };
        Ok(self
            .list_messages(&tid)?
            .into_iter()
            .find(|m| m.id == message_id))
    }

    pub fn get_message_by_job_id(&self, job_id: &str) -> Result<Option<ChatMessage>> {
        let msg_id: Option<String> = {
            let conn = self.conn.lock().expect("db mutex poisoned");
            conn.query_row(
                "SELECT id FROM messages WHERE job_id = ?1 AND role = 'assistant' LIMIT 1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()?
        };
        let Some(id) = msg_id else {
            return Ok(None);
        };
        self.get_message(&id)
    }

    fn map_asset_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MediaAsset> {
        let byte_size: i64 = row.get(8)?;
        let starred_int: i64 = row.get(11).unwrap_or(0);
        Ok(MediaAsset {
            id: row.get(0)?,
            kind: row.get(1)?,
            rel_path: row.get(2)?,
            mime_type: row.get(3)?,
            original_name: row.get(4)?,
            width: row.get(5)?,
            height: row.get(6)?,
            duration_secs: row.get(7)?,
            byte_size: byte_size.max(0) as u64,
            sha256: row.get(9)?,
            starred: starred_int != 0,
            created_at: row.get(10)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gallery_and_favorites_filter_and_toggle_cleanly() {
        let tmp = std::env::temp_dir().join(format!("frank-dbtest-{}.sqlite3", Uuid::new_v4()));
        let db = Db::open(&tmp).unwrap();
        let thread = db.create_thread("Gallery Test").unwrap();

        let img_asset = MediaAsset {
            id: "img1".into(),
            kind: "generated_image".into(),
            rel_path: "outputs/img1.png".into(),
            mime_type: "image/png".into(),
            original_name: "img1.png".into(),
            width: 1344,
            height: 768,
            duration_secs: None,
            byte_size: 2048,
            sha256: "sha_img1".into(),
            starred: false,
            created_at: Utc::now().to_rfc3339(),
        };
        let vid_asset = MediaAsset {
            id: "vid1".into(),
            kind: "generated_video".into(),
            rel_path: "outputs/vid1.mp4".into(),
            mime_type: "video/mp4".into(),
            original_name: "vid1.mp4".into(),
            width: 1344,
            height: 768,
            duration_secs: Some(5.2),
            byte_size: 8192,
            sha256: "sha_vid1".into(),
            starred: false,
            created_at: Utc::now().to_rfc3339(),
        };
        db.insert_asset(&img_asset).unwrap();
        db.insert_asset(&vid_asset).unwrap();

        let t1 = db
            .create_generation_turn(&NewGenerationTurn {
                thread_id: thread.id.clone(),
                prompt: "Sunset cabin in snow".into(),
                mode_requested: "fast_image".into(),
                aspect_requested: "16:9".into(),
                duration_secs: None,
                reference_asset_ids: vec![],
                job_id: "j1".into(),
            })
            .unwrap();
        db.complete_assistant_message(&AssistantCompletion {
            assistant_message_id: t1.assistant_message_id,
            enhanced_prompt: "Sunset cabin in snow".into(),
            workflow_used: "moss_t2i".into(),
            stack_used: "moss-image".into(),
            director_notes: "Fast Draft".into(),
            output_asset_id: "img1".into(),
            seed: 10,
            steps: 8,
            elapsed_ms: 1200,
            plan_json: None,
        })
        .unwrap();

        let t2 = db
            .create_generation_turn(&NewGenerationTurn {
                thread_id: thread.id.clone(),
                prompt: "Ocean waves crashing".into(),
                mode_requested: "video".into(),
                aspect_requested: "16:9".into(),
                duration_secs: Some(5.2),
                reference_asset_ids: vec![],
                job_id: "j2".into(),
            })
            .unwrap();
        db.complete_assistant_message(&AssistantCompletion {
            assistant_message_id: t2.assistant_message_id,
            enhanced_prompt: "Ocean waves crashing".into(),
            workflow_used: "minimax_video_t2va".into(),
            stack_used: "minimax".into(),
            director_notes: "Video".into(),
            output_asset_id: "vid1".into(),
            seed: 11,
            steps: 8,
            elapsed_ms: 4500,
            plan_json: None,
        })
        .unwrap();

        assert_eq!(
            db.list_gallery_items(GalleryFilter::All, "").unwrap().len(),
            2
        );
        assert_eq!(
            db.list_gallery_items(GalleryFilter::Images, "")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            db.list_gallery_items(GalleryFilter::Videos, "")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            db.list_gallery_items(GalleryFilter::Starred, "")
                .unwrap()
                .len(),
            0
        );

        // Star img1 and filter by Starred + search query
        assert_eq!(db.toggle_asset_star("img1").unwrap(), Some(true));
        let starred = db
            .list_gallery_items(GalleryFilter::Starred, "cabin")
            .unwrap();
        assert_eq!(starred.len(), 1);
        assert_eq!(starred[0].asset.id, "img1");
        assert!(starred[0].asset.starred);

        // Unstar toggles back to false
        assert_eq!(db.toggle_asset_star("img1").unwrap(), Some(false));
        assert_eq!(
            db.list_gallery_items(GalleryFilter::Starred, "")
                .unwrap()
                .len(),
            0
        );

        let _ = std::fs::remove_file(&tmp);
    }
}
