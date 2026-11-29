use std::{path::Path, time::Duration};

use rusqlite::{params, Connection};
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub(crate) enum LibraryError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error("Enter a name and query to save.")]
    EmptyQuery,
    #[error("Queries that manage credentials cannot be saved.")]
    Credentials,
}

pub(crate) struct Library(Connection);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryEntry {
    id: i64,
    text: String,
    succeeded: bool,
    ran_at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavedQuery {
    id: Uuid,
    name: String,
    text: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct QueryLibrary {
    history: Vec<HistoryEntry>,
    saved: Vec<SavedQuery>,
}

impl Library {
    pub(crate) fn open(app_data: &Path) -> Result<Self, LibraryError> {
        std::fs::create_dir_all(app_data)?;
        let connection = Connection::open(app_data.join("queries.sqlite3"))?;
        connection.busy_timeout(Duration::from_secs(2))?;
        connection.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS execution_history (
                id INTEGER PRIMARY KEY, profile TEXT NOT NULL, text TEXT NOT NULL,
                succeeded BOOLEAN NOT NULL, ran_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE INDEX IF NOT EXISTS execution_history_by_profile
                ON execution_history(profile, id DESC);
            CREATE TABLE IF NOT EXISTS saved_query (
                profile TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL, text TEXT NOT NULL,
                PRIMARY KEY(profile, id)
            );
        ",
        )?;
        Ok(Self(connection))
    }

    pub(crate) fn record(
        &self,
        profile: Uuid,
        text: &str,
        succeeded: bool,
    ) -> Result<(), LibraryError> {
        if text.trim().is_empty() || manages_credentials(text) {
            return Ok(());
        }
        self.0.execute(
            "INSERT INTO execution_history(profile, text, succeeded) VALUES (?1, ?2, ?3)",
            params![profile.to_string(), text, succeeded],
        )?;
        Ok(())
    }

    pub(crate) fn save(
        &self,
        profile: Uuid,
        id: Uuid,
        name: &str,
        text: &str,
    ) -> Result<(), LibraryError> {
        let name = name.trim();
        if name.is_empty() || text.trim().is_empty() {
            return Err(LibraryError::EmptyQuery);
        }
        if manages_credentials(text) {
            return Err(LibraryError::Credentials);
        }
        self.0.execute(
            "
            INSERT INTO saved_query(profile, id, name, text) VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(profile, id) DO UPDATE SET name=excluded.name, text=excluded.text
        ",
            params![profile.to_string(), id.to_string(), name, text],
        )?;
        Ok(())
    }

    pub(crate) fn delete_saved(&self, profile: Uuid, id: Uuid) -> Result<(), LibraryError> {
        self.0.execute(
            "DELETE FROM saved_query WHERE profile=?1 AND id=?2",
            params![profile.to_string(), id.to_string()],
        )?;
        Ok(())
    }

    pub(crate) fn search(&self, profile: Uuid, search: &str) -> Result<QueryLibrary, LibraryError> {
        let profile = profile.to_string();
        let search = search.trim();
        let mut history_query = self.0.prepare(
            "
            SELECT id, text, succeeded, ran_at FROM execution_history
            WHERE profile=?1 AND instr(lower(text), lower(?2))>0 ORDER BY id DESC LIMIT 500
        ",
        )?;
        let history = history_query
            .query_map(params![&profile, search], |row| {
                Ok(HistoryEntry {
                    id: row.get(0)?,
                    text: row.get(1)?,
                    succeeded: row.get(2)?,
                    ran_at: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut saved_query = self.0.prepare(
            "
            SELECT id, name, text FROM saved_query WHERE profile=?1 AND
                (instr(lower(name), lower(?2))>0 OR instr(lower(text), lower(?2))>0)
            ORDER BY name COLLATE NOCASE, id
        ",
        )?;
        let saved = saved_query
            .query_map(params![&profile, search], |row| {
                let id: String = row.get(0)?;
                let id = Uuid::parse_str(&id).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?;
                Ok(SavedQuery {
                    id,
                    name: row.get(1)?,
                    text: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(QueryLibrary { history, saved })
    }
}

fn manages_credentials(text: &str) -> bool {
    let words: Vec<String> = text
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let touches_password = words.iter().any(|word| {
        matches!(
            word.as_str(),
            "password" | "changeuserpassword" | "changepassword"
        )
    });
    let account_command = words
        .iter()
        .any(|word| matches!(word.as_str(), "alter" | "create" | "call" | "set"));
    let identified_by = words
        .windows(2)
        .any(|pair| pair[0] == "identified" && pair[1] == "by");
    (touches_password && account_command) || identified_by
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_library_restart() {
        let directory = tempfile::tempdir().unwrap();
        let profile = uuid::Uuid::new_v4();
        let other = uuid::Uuid::new_v4();
        let saved_id = uuid::Uuid::new_v4();
        {
            let library = Library::open(directory.path()).unwrap();
            library.record(profile, "SELECT 'needle%'", true).unwrap();
            library
                .record(profile, "SELECT invalid_column", false)
                .unwrap();
            library
                .record(profile, "ALTER USER fixture PASSWORD 'secret'", true)
                .unwrap();
            library
                .record(other, "SELECT 'different profile'", true)
                .unwrap();
            library
                .save(profile, saved_id, "Report", "SELECT 42")
                .unwrap();
            library
                .save(profile, saved_id, "Report revised", "SELECT 84")
                .unwrap();
            library
                .save(other, uuid::Uuid::new_v4(), "Other", "SELECT 90")
                .unwrap();
        }
        let library = Library::open(directory.path()).unwrap();
        let result = library.search(profile, "").unwrap();
        assert_eq!(result.history.len(), 2);
        assert!(!result.history[0].succeeded);
        assert_eq!(result.saved.len(), 1);
        assert_eq!(result.saved[0].id, saved_id);
        assert_eq!(result.saved[0].text, "SELECT 84");
        assert_eq!(library.search(profile, "Needle%").unwrap().history.len(), 1);
        library.delete_saved(profile, saved_id).unwrap();
        assert!(library.search(profile, "").unwrap().saved.is_empty());
    }
}
