use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Storage;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmsRecord {
    pub id: i64,
    pub number: String,
    pub text: String,
    /// "incoming" or "outgoing"
    pub direction: String,
    pub is_read: bool,
    pub sent_at: String,
    pub modem_path: Option<String>,
}

impl Storage {
    /// Insert a new SMS record and return the auto-assigned id.
    pub fn add_sms(
        &self,
        number: &str,
        text: &str,
        direction: &str,
        sent_at: &DateTime<Utc>,
        modem_path: Option<&str>,
    ) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO sms_messages (number, text, direction, is_read, sent_at, modem_path)
             VALUES (?1, ?2, ?3, 0, ?4, ?5)",
            rusqlite::params![number, text, direction, sent_at.to_rfc3339(), modem_path],
        )
        .context("add_sms insert")?;
        Ok(conn.last_insert_rowid())
    }

    /// Mark a message as read.
    pub fn mark_sms_read(&self, id: i64) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE sms_messages SET is_read=1 WHERE id=?1",
            rusqlite::params![id],
        )
        .context("mark_sms_read")?;
        Ok(())
    }

    /// Return SMS records ordered by sent_at descending.
    pub fn get_messages(&self, limit: Option<u32>) -> Result<Vec<SmsRecord>> {
        let conn = self.lock();
        let sql = match limit {
            Some(n) => format!(
                "SELECT id, number, text, direction, is_read, sent_at, modem_path \
                 FROM sms_messages ORDER BY sent_at DESC LIMIT {}",
                n
            ),
            None => "SELECT id, number, text, direction, is_read, sent_at, modem_path \
                     FROM sms_messages ORDER BY sent_at DESC"
                .to_string(),
        };

        let mut stmt = conn.prepare(&sql).context("get_messages prepare")?;
        let records = stmt
            .query_map([], |row| {
                let is_read_int: i64 = row.get(4)?;
                Ok(SmsRecord {
                    id: row.get(0)?,
                    number: row.get(1)?,
                    text: row.get(2)?,
                    direction: row.get(3)?,
                    is_read: is_read_int != 0,
                    sent_at: row.get(5)?,
                    modem_path: row.get(6)?,
                })
            })
            .context("get_messages query_map")?
            .collect::<rusqlite::Result<Vec<_>>>()
            .context("get_messages collect")?;
        Ok(records)
    }

    /// Delete a single SMS record by id.
    pub fn delete_message(&self, id: i64) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM sms_messages WHERE id=?1",
            rusqlite::params![id],
        )
        .context("delete_message")?;
        Ok(())
    }

    /// Count unread incoming messages.
    pub fn get_unread_count(&self) -> Result<u32> {
        let conn = self.lock();
        let count: u32 = conn
            .query_row(
                "SELECT COUNT(*) FROM sms_messages WHERE is_read=0 AND direction='incoming'",
                [],
                |row| row.get(0),
            )
            .context("get_unread_count")?;
        Ok(count)
    }
}
