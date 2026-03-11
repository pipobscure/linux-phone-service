pub mod calls;
pub mod database;
pub mod sms;

use std::sync::{Arc, Mutex};

use anyhow::Result;
use rusqlite::Connection;


/// Shared SQLite storage, wrapped in Arc<Mutex> for safe concurrent access.
#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

impl Storage {
    /// Open (or create) the database at the given path and initialise the schema.
    pub fn open(path: &str) -> Result<Self> {
        let conn = Connection::open(path)?;
        let storage = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        storage.init_schema()?;
        Ok(storage)
    }

    /// Acquire a lock on the underlying connection.
    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("storage mutex poisoned")
    }
}
