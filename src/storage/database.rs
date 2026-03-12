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
                sent_at TEXT NOT NULL
            );
            ",
        )?;
        // Idempotent migration: drop legacy modem_path column if it exists.
        let _ = conn.execute("ALTER TABLE sms_messages DROP COLUMN modem_path", []);
        // Any calls still marked 'ongoing' from a previous session that crashed or
        // was killed without recording a final disposition are now unreachable.
        // Mark them missed so they don't linger in the UI.
        conn.execute(
            "UPDATE calls SET disposition='missed', ended_at=CURRENT_TIMESTAMP \
             WHERE disposition='ongoing'",
            [],
        )?;
        Ok(())
    }
}
