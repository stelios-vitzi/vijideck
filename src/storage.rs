use rusqlite::{Connection, OptionalExtension, params};
use std::{error::Error, path::PathBuf};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
/// Saved profiler session summary: id, start, target JSON, summary JSON.
pub type ProfileRow = (i64, i64, serde_json::Value, serde_json::Value);
/// Saved profiler session: start, target JSON, summary JSON, samples JSON.
pub type ProfileData = (i64, serde_json::Value, serde_json::Value, serde_json::Value);
/// Saved profiler sessions retained; older ones are removed on save.
pub const MAX_PROFILES: i64 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub auto_refresh: bool,
    pub auto_update_checks: bool,
    pub listeners_only: bool,
    pub protocol: usize,
    pub sort: usize,
    pub descending: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            auto_refresh: true,
            auto_update_checks: true,
            listeners_only: true,
            protocol: 0,
            sort: 0,
            descending: false,
        }
    }
}

pub struct Storage {
    connection: Connection,
}

impl Storage {
    pub fn open_cache() -> Option<Self> {
        if cfg!(feature = "ui-preview") && std::env::var_os("VIJIDECK_SCREENSHOT_TO").is_some() {
            None
        } else {
            Self::open().ok()
        }
    }

    pub fn open() -> Result<Self> {
        let dir = data_dir().ok_or("no user data directory available")?;
        std::fs::create_dir_all(&dir)?;
        Self::initialize(Connection::open(dir.join("vijideck.sqlite3"))?)
    }

    fn initialize(connection: Connection) -> Result<Self> {
        connection.busy_timeout(std::time::Duration::from_millis(250))?;
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match version {
            0 => connection.execute_batch("BEGIN; CREATE TABLE preferences (key TEXT PRIMARY KEY NOT NULL, value INTEGER NOT NULL); CREATE TABLE cache (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL); PRAGMA user_version = 2; COMMIT;")?,
            1 => connection.execute_batch("BEGIN; CREATE TABLE cache (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL); PRAGMA user_version = 2; COMMIT;")?,
            2 => (),
            _ => return Err(format!("unsupported database version {version}").into()),
        }
        // Additive table: older releases ignore it, so the schema version stays 2
        // and downgrading keeps preferences readable.
        connection.execute_batch("CREATE TABLE IF NOT EXISTS profiler_sessions (id INTEGER PRIMARY KEY AUTOINCREMENT, started INTEGER NOT NULL, target TEXT NOT NULL, summary TEXT NOT NULL, samples TEXT NOT NULL);")?;
        Ok(Self { connection })
    }

    pub fn load_cache(&self, key: &str) -> Result<Option<serde_json::Value>> {
        let value: Option<String> = self
            .connection
            .query_row("SELECT value FROM cache WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        value
            .map(|v| serde_json::from_str(&v).map_err(Into::into))
            .transpose()
    }

    pub fn save_cache(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        self.connection.execute("INSERT INTO cache (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![key, serde_json::to_string(value)?])?;
        Ok(())
    }

    /// Saves a profiler session and keeps only the newest [`MAX_PROFILES`].
    pub fn save_profile(
        &mut self,
        started: i64,
        target: &serde_json::Value,
        summary: &serde_json::Value,
        samples: &serde_json::Value,
    ) -> Result<i64> {
        let tx = self.connection.transaction()?;
        tx.execute(
            "INSERT INTO profiler_sessions (started, target, summary, samples) VALUES (?1, ?2, ?3, ?4)",
            params![
                started,
                serde_json::to_string(target)?,
                serde_json::to_string(summary)?,
                serde_json::to_string(samples)?
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "DELETE FROM profiler_sessions WHERE id NOT IN (SELECT id FROM profiler_sessions ORDER BY id DESC LIMIT ?1)",
            [MAX_PROFILES],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Saved sessions without their samples, newest first.
    pub fn list_profiles(&self) -> Result<Vec<ProfileRow>> {
        let mut statement = self.connection.prepare(
            "SELECT id, started, target, summary FROM profiler_sessions ORDER BY id DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut profiles = Vec::new();
        for row in rows {
            let (id, started, target, summary) = row?;
            profiles.push((
                id,
                started,
                serde_json::from_str(&target)?,
                serde_json::from_str(&summary)?,
            ));
        }
        Ok(profiles)
    }

    pub fn load_profile(&self, id: i64) -> Result<Option<ProfileData>> {
        let row: Option<(i64, String, String, String)> = self
            .connection
            .query_row(
                "SELECT started, target, summary, samples FROM profiler_sessions WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        row.map(|(started, target, summary, samples)| {
            Ok((
                started,
                serde_json::from_str(&target)?,
                serde_json::from_str(&summary)?,
                serde_json::from_str(&samples)?,
            ))
        })
        .transpose()
    }

    pub fn delete_profile(&self, id: i64) -> Result<()> {
        self.connection
            .execute("DELETE FROM profiler_sessions WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn load_preferences(&self) -> Result<Preferences> {
        let mut prefs = Preferences::default();
        let get = |key| -> rusqlite::Result<Option<i64>> {
            self.connection
                .query_row(
                    "SELECT value FROM preferences WHERE key = ?1",
                    [key],
                    |row| row.get(0),
                )
                .optional()
        };
        if let Some(value @ 0..=1) = get("auto_refresh")? {
            prefs.auto_refresh = value == 1;
        }
        if let Some(value @ 0..=1) = get("auto_update_checks")? {
            prefs.auto_update_checks = value == 1;
        }
        if let Some(value @ 0..=1) = get("listeners_only")? {
            prefs.listeners_only = value == 1;
        }
        if let Some(value @ 0..=2) = get("protocol")? {
            prefs.protocol = value as usize;
        }
        if let Some(value @ 0..=5) = get("sort")? {
            prefs.sort = value as usize;
        }
        if let Some(value @ 0..=1) = get("descending")? {
            prefs.descending = value == 1;
        }
        Ok(prefs)
    }

    pub fn save_preferences(&mut self, prefs: Preferences) -> Result<()> {
        let tx = self.connection.transaction()?;
        for (key, value) in [
            ("auto_refresh", prefs.auto_refresh as i64),
            ("auto_update_checks", prefs.auto_update_checks as i64),
            ("listeners_only", prefs.listeners_only as i64),
            ("protocol", prefs.protocol as i64),
            ("sort", prefs.sort as i64),
            ("descending", prefs.descending as i64),
        ] {
            tx.execute("INSERT INTO preferences (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![key, value])?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("VijiDeck"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("Library/Application Support/VijiDeck"))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty() && PathBuf::from(v).is_absolute())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|v| PathBuf::from(v).join(".local/share"))
            })
            .map(|v| v.join("vijideck"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preferences_round_trip_and_validate() {
        let mut store = Storage::initialize(Connection::open_in_memory().unwrap()).unwrap();
        assert_eq!(store.load_preferences().unwrap(), Preferences::default());
        let prefs = Preferences {
            auto_refresh: false,
            auto_update_checks: false,
            listeners_only: false,
            protocol: 2,
            sort: 3,
            descending: true,
        };
        store.save_preferences(prefs).unwrap();
        assert_eq!(store.load_preferences().unwrap(), prefs);
        store
            .connection
            .execute(
                "UPDATE preferences SET value = 99 WHERE key = 'protocol'",
                [],
            )
            .unwrap();
        assert_eq!(store.load_preferences().unwrap().protocol, 0);
    }
    #[test]
    fn migrates_existing_preferences_and_round_trips_cache() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE preferences (key TEXT PRIMARY KEY NOT NULL, value INTEGER NOT NULL); INSERT INTO preferences VALUES ('auto_refresh', 0); PRAGMA user_version = 1;").unwrap();
        let store = Storage::initialize(connection).unwrap();
        assert!(!store.load_preferences().unwrap().auto_refresh);
        let value = serde_json::json!({"paths": ["one", "two"]});
        store.save_cache("cleanup", &value).unwrap();
        assert_eq!(store.load_cache("cleanup").unwrap(), Some(value));
    }
    #[test]
    fn profiles_round_trip_newest_first_and_are_pruned() {
        let mut store = Storage::initialize(Connection::open_in_memory().unwrap()).unwrap();
        let target = serde_json::json!({"kind": "project", "root": "/work/app"});
        let summary = serde_json::json!({"peak_cpu": 1.0});
        let samples = serde_json::json!([[1.0]]);
        let first = store.save_profile(10, &target, &summary, &samples).unwrap();
        let second = store.save_profile(20, &target, &summary, &samples).unwrap();
        let listed = store.list_profiles().unwrap();
        assert_eq!(
            listed.iter().map(|row| row.0).collect::<Vec<_>>(),
            [second, first]
        );
        assert_eq!(
            store.load_profile(first).unwrap(),
            Some((10, target.clone(), summary.clone(), samples.clone()))
        );
        store.delete_profile(first).unwrap();
        assert_eq!(store.load_profile(first).unwrap(), None);
        for started in 0..MAX_PROFILES + 5 {
            store
                .save_profile(started, &target, &summary, &samples)
                .unwrap();
        }
        assert_eq!(store.list_profiles().unwrap().len(), MAX_PROFILES as usize);
    }
    #[test]
    fn existing_databases_gain_profiles_without_a_version_change() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE preferences (key TEXT PRIMARY KEY NOT NULL, value INTEGER NOT NULL); CREATE TABLE cache (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL); INSERT INTO preferences VALUES ('sort', 2); PRAGMA user_version = 2;").unwrap();
        let store = Storage::initialize(connection).unwrap();
        assert_eq!(store.load_preferences().unwrap().sort, 2);
        assert!(store.list_profiles().unwrap().is_empty());
        let version: i64 = store
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 2);
    }
    #[test]
    fn rejects_future_schema() {
        let connection = Connection::open_in_memory().unwrap();
        connection.pragma_update(None, "user_version", 3).unwrap();
        assert!(Storage::initialize(connection).is_err());
    }
}
