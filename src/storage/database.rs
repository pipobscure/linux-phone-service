use anyhow::Result;

use super::Storage;

impl Storage {
    /// Initialise the SQLite schema (idempotent).
    pub fn init_schema(&self) -> Result<()> {
        let conn = self.lock();
        conn.execute_batch(
            "
            PRAGMA journal_mode=WAL;
            PRAGMA foreign_keys=ON;

            CREATE TABLE IF NOT EXISTS calls (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                number TEXT NOT NULL,
                direction TEXT NOT NULL CHECK(direction IN ('incoming', 'outgoing')),
                disposition TEXT NOT NULL CHECK(disposition IN ('answered', 'missed', 'declined', 'ongoing')),
                started_at TEXT NOT NULL,
                ended_at TEXT,
                duration_seconds INTEGER
            );

            CREATE TABLE IF NOT EXISTS sms_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                number TEXT NOT NULL,
                text TEXT NOT NULL,
                direction TEXT NOT NULL CHECK(direction IN ('incoming', 'outgoing')),
                is_read INTEGER NOT NULL DEFAULT 0,
                sent_at TEXT NOT NULL,
                modem_path TEXT
            );
            ",
        )?;
        Ok(())
    }
}
