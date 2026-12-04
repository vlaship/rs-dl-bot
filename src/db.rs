//! SQLite: file_id cache and short callback IDs for the HD button.

use rusqlite::{params, Connection};
use std::path::Path;
use std::sync::Mutex;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("poisoned db lock")]
    Poisoned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedMedia {
    pub file_ids_json: String,
    pub quality: String,
    pub kind: String,
    pub max_height: Option<u32>,
    pub caption: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallbackRow {
    pub normalized_url: String,
    pub chat_id: i64,
    pub message_id: i32,
    pub max_height: Option<u32>,
}

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;",
        )?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS file_cache (
                normalized_url TEXT NOT NULL,
                quality TEXT NOT NULL,
                file_ids_json TEXT NOT NULL,
                kind TEXT NOT NULL DEFAULT 'video',
                max_height INTEGER,
                caption TEXT,
                created_at INTEGER NOT NULL DEFAULT (strftime('%s','now')),
                PRIMARY KEY (normalized_url, quality)
            );

            CREATE TABLE IF NOT EXISTS callbacks (
                short_id TEXT PRIMARY KEY,
                normalized_url TEXT NOT NULL,
                chat_id INTEGER NOT NULL,
                message_id INTEGER NOT NULL,
                max_height INTEGER,
                created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
            );
            "#,
        )?;
        // Best-effort column adds for existing DBs.
        let _ = conn.execute(
            "ALTER TABLE file_cache ADD COLUMN kind TEXT NOT NULL DEFAULT 'video'",
            [],
        );
        let _ = conn.execute("ALTER TABLE file_cache ADD COLUMN max_height INTEGER", []);
        let _ = conn.execute("ALTER TABLE file_cache ADD COLUMN caption TEXT", []);
        Ok(())
    }

    pub fn get_cache(
        &self,
        normalized_url: &str,
        quality: &str,
    ) -> Result<Option<CachedMedia>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let mut stmt = conn.prepare(
            "SELECT file_ids_json, quality, kind, max_height, caption FROM file_cache WHERE normalized_url = ?1 AND quality = ?2",
        )?;
        let mut rows = stmt.query(params![normalized_url, quality])?;
        if let Some(row) = rows.next()? {
            Ok(Some(CachedMedia {
                file_ids_json: row.get(0)?,
                quality: row.get(1)?,
                kind: row.get::<_, String>(2).unwrap_or_else(|_| "video".into()),
                max_height: row.get(3)?,
                caption: row.get(4)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn put_cache(
        &self,
        normalized_url: &str,
        quality: &str,
        file_ids_json: &str,
        kind: &str,
        max_height: Option<u32>,
        caption: Option<&str>,
    ) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        conn.execute(
            r#"
            INSERT INTO file_cache (normalized_url, quality, file_ids_json, kind, max_height, caption)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(normalized_url, quality) DO UPDATE SET
                file_ids_json = excluded.file_ids_json,
                kind = excluded.kind,
                max_height = excluded.max_height,
                caption = COALESCE(excluded.caption, file_cache.caption),
                created_at = strftime('%s','now')
            "#,
            params![normalized_url, quality, file_ids_json, kind, max_height, caption],
        )?;
        Ok(())
    }

    pub fn create_callback(
        &self,
        normalized_url: &str,
        chat_id: i64,
        message_id: i32,
        max_height: Option<u32>,
    ) -> Result<String, DbError> {
        let short_id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        conn.execute(
            r#"
            INSERT INTO callbacks (short_id, normalized_url, chat_id, message_id, max_height)
            VALUES (?1, ?2, ?3, ?4, ?5)
            "#,
            params![short_id, normalized_url, chat_id, message_id, max_height],
        )?;
        Ok(short_id)
    }

    pub fn update_callback_message(
        &self,
        short_id: &str,
        message_id: i32,
    ) -> Result<(), DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        conn.execute(
            "UPDATE callbacks SET message_id = ?1 WHERE short_id = ?2",
            params![message_id, short_id],
        )?;
        Ok(())
    }

    pub fn get_callback(&self, short_id: &str) -> Result<Option<CallbackRow>, DbError> {
        let conn = self.conn.lock().map_err(|_| DbError::Poisoned)?;
        let mut stmt = conn.prepare(
            "SELECT normalized_url, chat_id, message_id, max_height FROM callbacks WHERE short_id = ?1",
        )?;
        let mut rows = stmt.query(params![short_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(CallbackRow {
                normalized_url: row.get(0)?,
                chat_id: row.get(1)?,
                message_id: row.get(2)?,
                max_height: row.get(3)?,
            }))
        } else {
            Ok(None)
        }
    }
}
