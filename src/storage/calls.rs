use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Storage;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallRecord {
    pub id: i64,
    pub number: String,
    /// "incoming" or "outgoing"
    pub direction: String,
    /// "answered", "missed", "declined", or "ongoing"
    pub disposition: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub duration_seconds: Option<i64>,
}

impl Storage {
    /// Insert a new call record and return the auto-assigned id.
    pub fn add_call(
        &self,
        number: &str,
        direction: &str,
        disposition: &str,
        started_at: &DateTime<Utc>,
    ) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO calls (number, direction, disposition, started_at)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![number, direction, disposition, started_at.to_rfc3339()],
        )
        .context("add_call insert")?;
        Ok(conn.last_insert_rowid())
    }

    /// Update the disposition and optional end-time / duration for an existing record.
    pub fn update_call_disposition(
        &self,
        id: i64,
        disposition: &str,
        ended_at: Option<&DateTime<Utc>>,
        duration_secs: Option<i64>,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE calls SET disposition=?1, ended_at=?2, duration_seconds=?3 WHERE id=?4",
            rusqlite::params![
                disposition,
                ended_at.map(|t| t.to_rfc3339()),
                duration_secs,
                id,
            ],
        )
        .context("update_call_disposition")?;
        Ok(())
    }

    /// Return call records ordered by start time descending.
    /// `limit = None` returns all records.
    pub fn get_calls(&self, limit: Option<u32>) -> Result<Vec<CallRecord>> {
        let conn = self.lock();
        let sql = match limit {
            Some(n) => format!(
                "SELECT id, number, direction, disposition, started_at, ended_at, duration_seconds \
                 FROM calls ORDER BY started_at DESC LIMIT {}",
                n
            ),
            None => "SELECT id, number, direction, disposition, started_at, ended_at, duration_seconds \
                     FROM calls ORDER BY started_at DESC"
                .to_string(),
        };

        let mut stmt = conn.prepare(&sql).context("get_calls prepare")?;
        let records = stmt
            .query_map([], |row| {
                Ok(CallRecord {
                    id: row.get(0)?,
                    number: row.get(1)?,
                    direction: row.get(2)?,
                    disposition: row.get(3)?,
                    started_at: row.get(4)?,
                    ended_at: row.get(5)?,
                    duration_seconds: row.get(6)?,
                })
            })
            .context("get_calls query_map")?
            .collect::<rusqlite::Result<Vec<_>>>()
            .context("get_calls collect")?;
        Ok(records)
    }

    /// Return the disposition of a single call record by id, or None if not found.
    pub fn get_call_disposition(&self, id: i64) -> Result<Option<String>> {
        let conn = self.lock();
        match conn.query_row(
            "SELECT disposition FROM calls WHERE id=?1",
            rusqlite::params![id],
            |row| row.get(0),
        ) {
            Ok(d) => Ok(Some(d)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e).context("get_call_disposition"),
        }
    }

    /// Delete a single call record by id.
    pub fn delete_call(&self, id: i64) -> Result<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM calls WHERE id=?1", rusqlite::params![id])
            .context("delete_call")?;
        Ok(())
    }

    /// Delete all call records.
    pub fn clear_call_history(&self) -> Result<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM calls", [])
            .context("clear_call_history")?;
        Ok(())
    }
}
