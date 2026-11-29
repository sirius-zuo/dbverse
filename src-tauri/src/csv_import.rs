use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    catalog::{
        describe_pg_object, describe_sqlite_table, pg_qualified, ColumnDetail, ObjectDetail,
        ObjectKind, ObjectRef,
    },
    connectors::{
        postgres::open_postgres,
        relational::{self, Client as RemoteClient, RemoteError},
    },
    domain::{ConnectionConfig, ConnectionProfile},
    operation::{Operation, OperationState, OperationStatus},
    row_edits::{
        insert_sql, pg_params, sqlite_target, sqlite_value, writable_column, WriteDialect,
    },
    session::pg_connection_lost,
};

const BATCH_SIZE: usize = 500;
const SAMPLE_SIZE: usize = 20;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CsvOptions {
    has_header: bool,
    null_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CsvMapping {
    source_index: usize,
    column: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct CsvPreview {
    fields: Vec<String>,
    sample: Vec<Vec<Option<String>>>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ImportError {
    #[error("This import is no longer available.")]
    Missing,
    #[error("The CSV file has no fields.")]
    Empty,
    #[error("CSV record {number}: {message}")]
    Record { number: u64, message: String },
    #[error("Import was cancelled.")]
    Cancelled,
    #[error("Could not confirm the import outcome: {0}")]
    Unknown(String),
    #[error("{0}")]
    Destination(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn destination(error: impl std::fmt::Display) -> ImportError {
    ImportError::Destination(error.to_string())
}

fn pg_message(error: &tokio_postgres::Error) -> String {
    error
        .as_db_error()
        .map_or_else(|| error.to_string(), |error| error.message().into())
}

struct Input {
    reader: csv::Reader<CheckedCsv>,
    fields: Vec<String>,
    record: u64,
}

impl Input {
    fn open(path: &Path, options: &CsvOptions) -> Result<Self, ImportError> {
        let mut source = BufReader::new(File::open(path)?);
        if source.fill_buf()?.starts_with(&[0xef, 0xbb, 0xbf]) {
            source.consume(3);
        }
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(options.has_header)
            .from_reader(CheckedCsv {
                source,
                state: Quoting::Start,
                record: 1,
                populated: false,
                previous_cr: false,
            });
        let header = reader.headers().map_err(|error| at_record(1, error))?;
        if header.is_empty() {
            return Err(ImportError::Empty);
        }
        let fields = if options.has_header {
            header.iter().map(str::to_owned).collect()
        } else {
            (1..=header.len())
                .map(|index| format!("Column {index}"))
                .collect()
        };
        Ok(Self {
            reader,
            fields,
            record: u64::from(options.has_header),
        })
    }

    fn batch(&mut self, limit: usize) -> Result<Vec<(u64, csv::StringRecord)>, ImportError> {
        let mut batch = Vec::with_capacity(limit);
        for _ in 0..limit {
            let mut row = csv::StringRecord::new();
            let number = self.record + 1;
            if !self
                .reader
                .read_record(&mut row)
                .map_err(|error| at_record(number, error))?
            {
                break;
            }
            self.record = number;
            batch.push((number, row));
        }
        Ok(batch)
    }
}

fn at_record(number: u64, error: impl std::fmt::Display) -> ImportError {
    ImportError::Record {
        number,
        message: error.to_string(),
    }
}

// The csv reader handles records and UTF-8. Check quoting separately because
// its lexer accepts unterminated quotes and some invalid closing delimiters.
#[derive(PartialEq, Eq)]
enum Quoting {
    Start,
    Simple,
    Quoted,
    Closed,
}

struct CheckedCsv {
    source: BufReader<File>,
    state: Quoting,
    record: u64,
    populated: bool,
    previous_cr: bool,
}

impl Read for CheckedCsv {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let count = self.source.read(buffer)?;
        let invalid = |record, detail| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid quoting in CSV record {record}: {detail}"),
            )
        };
        if count == 0 && self.state == Quoting::Quoted {
            return Err(invalid(self.record, "unterminated quoted field"));
        }
        for &byte in &buffer[..count] {
            if self.previous_cr && byte == b'\n' {
                self.previous_cr = false;
                continue;
            }
            self.previous_cr = false;
            if self.state != Quoting::Quoted && matches!(byte, b'\n' | b'\r') {
                if self.populated {
                    self.record += 1;
                }
                self.populated = false;
                self.state = Quoting::Start;
                self.previous_cr = byte == b'\r';
                continue;
            }
            self.populated = true;
            self.state = match (&self.state, byte) {
                (Quoting::Start | Quoting::Closed, b'"') => Quoting::Quoted,
                (Quoting::Quoted, b'"') => Quoting::Closed,
                (Quoting::Quoted, _) => Quoting::Quoted,
                (Quoting::Closed | Quoting::Simple | Quoting::Start, b',') => Quoting::Start,
                (Quoting::Closed, _) => {
                    return Err(invalid(self.record, "expected a comma or record ending"))
                }
                (Quoting::Simple, b'"') => {
                    return Err(invalid(self.record, "quote inside an unquoted field"))
                }
                _ => Quoting::Simple,
            };
        }
        Ok(count)
    }
}

fn decode<'a>(value: &'a str, options: &CsvOptions) -> Option<&'a str> {
    (options.null_token.as_deref() != Some(value)).then_some(value)
}

pub(crate) fn preview_csv(path: &Path, options: &CsvOptions) -> Result<CsvPreview, ImportError> {
    let mut input = Input::open(path, options)?;
    let sample = input
        .batch(SAMPLE_SIZE)?
        .into_iter()
        .map(|(_, row)| {
            row.iter()
                .map(|value| decode(value, options).map(str::to_owned))
                .collect()
        })
        .collect();
    Ok(CsvPreview {
        fields: input.fields,
        sample,
    })
}

fn columns<'a>(
    detail: &'a ObjectDetail,
    mapping: &[CsvMapping],
    fields: usize,
) -> Result<Vec<&'a ColumnDetail>, ImportError> {
    if !detail.editable {
        return Err(destination(
            "The destination must be a writable base table.",
        ));
    }
    if mapping.is_empty() {
        return Err(destination("Map at least one CSV field before importing."));
    }
    let mut used = HashSet::new();
    let mut source_fields = HashSet::new();
    let columns = mapping
        .iter()
        .map(|selected| {
            if selected.source_index >= fields || !source_fields.insert(selected.source_index) {
                return Err(destination(
                    "Check the source field numbers in the mapping.",
                ));
            }
            if !used.insert(selected.column.as_str()) {
                return Err(destination(format!(
                    "Destination column {} is mapped more than once.",
                    selected.column
                )));
            }
            writable_column(detail, &selected.column).map_err(destination)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(column) = detail.columns.iter().find(|column| {
        column.writable
            && !column.nullable
            && column.default_expression.is_none()
            && !used.contains(column.name.as_str())
    }) {
        return Err(destination(format!(
            "Required destination column {} has no mapping.",
            column.name
        )));
    }
    Ok(columns)
}

fn row_values<'a>(
    row: &'a csv::StringRecord,
    options: &CsvOptions,
    mapping: &[CsvMapping],
    columns: &[&ColumnDetail],
    number: u64,
) -> Result<Vec<Option<&'a str>>, ImportError> {
    mapping
        .iter()
        .zip(columns)
        .map(|(entry, column)| {
            let value = row.get(entry.source_index).ok_or_else(|| {
                at_record(
                    number,
                    format!("Missing source field {}.", entry.source_index + 1),
                )
            })?;
            let value = decode(value, options);
            if value.is_none() && !column.nullable {
                return Err(at_record(
                    number,
                    format!("Column {} requires a non-NULL value.", column.name),
                ));
            }
            Ok(value)
        })
        .collect()
}

fn ensure_running(operation: &Operation) -> Result<(), ImportError> {
    if operation.cancellation_requested() {
        Err(ImportError::Cancelled)
    } else {
        Ok(())
    }
}

fn sqlite_import(
    connection: &mut rusqlite::Connection,
    object: &ObjectRef,
    path: &Path,
    options: &CsvOptions,
    mapping: &[CsvMapping],
    operation: &Operation,
) -> Result<u64, ImportError> {
    ensure_running(operation)?;
    let table = sqlite_target(object).map_err(destination)?;
    let mut input = Input::open(path, options)?;
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|error| {
            if matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            ) {
                destination("SQLite is busy. Finish any open writer transaction before importing.")
            } else {
                destination(error)
            }
        })?;
    let result = (|| {
        let detail = describe_sqlite_table(&transaction, &object.name).map_err(destination)?;
        let columns = columns(&detail, mapping, input.fields.len())?;
        let mut statement = transaction
            .prepare(&insert_sql(&table, &columns, WriteDialect::Sqlite))
            .map_err(destination)?;
        let mut count = 0;
        loop {
            ensure_running(operation)?;
            let batch = input.batch(BATCH_SIZE)?;
            if batch.is_empty() {
                break;
            }
            for (number, row) in batch {
                ensure_running(operation)?;
                let source = row_values(&row, options, mapping, &columns, number)?;
                let values = columns
                    .iter()
                    .zip(source)
                    .map(|(column, value)| sqlite_value(column, value))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| at_record(number, error))?;
                let written = statement
                    .execute(rusqlite::params_from_iter(values))
                    .map_err(|error| at_record(number, error))?;
                if written != 1 {
                    return Err(at_record(number, "The insert did not write a row."));
                }
                count += 1;
            }
            operation.set_progress(count);
        }
        ensure_running(operation)?;
        Ok(count as u64)
    })();
    match result {
        Ok(count) => transaction.commit().map(|_| count).map_err(destination),
        Err(error) => {
            if !transaction.is_autocommit() {
                transaction
                    .rollback()
                    .map_err(|rollback| ImportError::Unknown(rollback.to_string()))?;
            }
            Err(error)
        }
    }
}

async fn pg_import(
    mut client: tokio_postgres::Client,
    object: ObjectRef,
    path: PathBuf,
    options: CsvOptions,
    mapping: Vec<CsvMapping>,
    operation: &Operation,
) -> Result<u64, ImportError> {
    ensure_running(operation)?;
    if object.kind != ObjectKind::Table {
        return Err(destination("The destination must be a base table."));
    }
    let table = pg_qualified(&object).map_err(destination)?;
    let reader = tokio::task::spawn_blocking(move || {
        Input::open(&path, &options).map(|input| (input, options))
    })
    .await
    .map_err(destination)??;
    let (mut input, options) = reader;
    let transaction = client
        .transaction()
        .await
        .map_err(|error| destination(pg_message(&error)))?;
    let result = async {
        transaction
            .batch_execute(&format!("LOCK TABLE {table} IN ROW EXCLUSIVE MODE"))
            .await
            .map_err(|error| destination(pg_message(&error)))?;
        let detail = describe_pg_object(&transaction, &object)
            .await
            .map_err(destination)?;
        let columns = columns(&detail, &mapping, input.fields.len())?;
        let statement = transaction
            .prepare(&insert_sql(&table, &columns, WriteDialect::Pg))
            .await
            .map_err(|error| destination(pg_message(&error)))?;
        let mut count = 0;
        loop {
            ensure_running(operation)?;
            let (updated_input, batch) = tokio::task::spawn_blocking(move || {
                input.batch(BATCH_SIZE).map(|batch| (input, batch))
            })
            .await
            .map_err(destination)??;
            input = updated_input;
            if batch.is_empty() {
                break;
            }
            for (number, row) in batch {
                ensure_running(operation)?;
                let values = row_values(&row, &options, &mapping, &columns, number)?
                    .into_iter()
                    .map(|value| value.map(str::to_owned))
                    .collect::<Vec<_>>();
                let written = transaction
                    .execute(&statement, &pg_params(&values))
                    .await
                    .map_err(|error| at_record(number, pg_message(&error)))?;
                if written != 1 {
                    return Err(at_record(number, "The insert did not write a row."));
                }
                count += 1;
            }
            operation.set_progress(count);
        }
        ensure_running(operation)?;
        Ok(count as u64)
    }
    .await;
    match result {
        Ok(count) => transaction.commit().await.map(|_| count).map_err(|error| {
            if pg_connection_lost(&error) {
                ImportError::Unknown(pg_message(&error))
            } else {
                destination(pg_message(&error))
            }
        }),
        Err(error) => {
            transaction
                .rollback()
                .await
                .map_err(|error| ImportError::Unknown(pg_message(&error)))?;
            Err(error)
        }
    }
}

async fn remote_import(
    mut client: RemoteClient,
    object: ObjectRef,
    path: PathBuf,
    options: CsvOptions,
    mapping: Vec<CsvMapping>,
    operation: &Operation,
) -> Result<u64, ImportError> {
    ensure_running(operation)?;
    if object.kind != ObjectKind::Table {
        return Err(destination("The destination must be a base table."));
    }
    let (mut input, options) = tokio::task::spawn_blocking(move || {
        Input::open(&path, &options).map(|input| (input, options))
    })
    .await
    .map_err(destination)??;
    client.begin().await.map_err(destination)?;
    let result = async {
        client
            .lock_import_target(&object)
            .await
            .map_err(destination)?;
        let detail = client.describe(&object).await.map_err(destination)?;
        let columns = columns(&detail, &mapping, input.fields.len())?;
        let mut count = 0;
        loop {
            ensure_running(operation)?;
            let (updated_input, batch) = tokio::task::spawn_blocking(move || {
                input.batch(BATCH_SIZE).map(|batch| (input, batch))
            })
            .await
            .map_err(destination)??;
            input = updated_input;
            if batch.is_empty() {
                break;
            }
            for (number, row) in batch {
                ensure_running(operation)?;
                let values = row_values(&row, &options, &mapping, &columns, number)?
                    .into_iter()
                    .map(|value| value.map(str::to_owned))
                    .collect::<Vec<_>>();
                client
                    .insert_csv_row(&object, &columns, &values)
                    .await
                    .map_err(|error| at_record(number, error))?;
                count += 1;
            }
            operation.set_progress(count);
        }
        ensure_running(operation)?;
        Ok(count as u64)
    }
    .await;
    match result {
        Ok(count) => client
            .command("COMMIT")
            .await
            .map(|_| count)
            .map_err(|error| {
                if matches!(error, RemoteError::Unknown(_)) {
                    ImportError::Unknown(error.to_string())
                } else {
                    destination(error)
                }
            }),
        Err(error) => {
            client
                .command("ROLLBACK")
                .await
                .map_err(|error| ImportError::Unknown(error.to_string()))?;
            Err(error)
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct ImportJobs(Arc<Mutex<HashMap<Uuid, Arc<Operation>>>>);

impl ImportJobs {
    pub(crate) fn start(
        &self,
        profile: ConnectionProfile,
        password: Option<String>,
        object: ObjectRef,
        path: PathBuf,
        options: CsvOptions,
        mapping: Vec<CsvMapping>,
    ) -> Uuid {
        let operation = Arc::new(Operation::new());
        let id = operation.id();
        self.0
            .lock()
            .expect("imports")
            .insert(id, operation.clone());
        tauri::async_runtime::spawn(async move {
            let result = match &profile.config {
                ConnectionConfig::Sqlite { path: database } => {
                    let database = database.clone();
                    let running = operation.clone();
                    tokio::task::spawn_blocking(move || {
                        let mut conn = rusqlite::Connection::open_with_flags(
                            database,
                            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
                        )
                        .map_err(destination)?;
                        conn.busy_timeout(std::time::Duration::from_millis(250))
                            .map_err(destination)?;
                        conn.pragma_update(None, "foreign_keys", true)
                            .map_err(destination)?;
                        sqlite_import(&mut conn, &object, &path, &options, &mapping, &running)
                    })
                    .await
                    .map_err(destination)
                    .and_then(|result| result)
                }
                ConnectionConfig::Postgresql { .. } => {
                    match open_postgres(&profile, password.as_deref(), None).await {
                        Ok((client, _driver)) => {
                            pg_import(client, object, path, options, mapping, &operation).await
                        }
                        Err(error) => Err(destination(error)),
                    }
                }
                config if relational::supported(config) => {
                    match RemoteClient::open(&profile, password.as_deref()).await {
                        Ok(client) => {
                            remote_import(client, object, path, options, mapping, &operation).await
                        }
                        Err(error) => Err(destination(error)),
                    }
                }
                _ => Err(destination("This database does not support CSV import.")),
            };
            match result {
                Ok(rows) => operation.finish(OperationState::Completed, Some(rows), None),
                Err(ImportError::Cancelled) => {
                    operation.finish(OperationState::Cancelled, Some(0), None)
                }
                Err(error @ ImportError::Unknown(_)) => {
                    operation.finish(OperationState::Unknown, None, Some(error.to_string()))
                }
                Err(error) => {
                    operation.finish(OperationState::Failed, None, Some(error.to_string()))
                }
            }
        });
        id
    }

    fn get(&self, id: Uuid) -> Result<Arc<Operation>, ImportError> {
        self.0
            .lock()
            .expect("imports")
            .get(&id)
            .cloned()
            .ok_or(ImportError::Missing)
    }

    pub(crate) fn status(&self, id: Uuid) -> Result<OperationStatus, ImportError> {
        Ok(self.get(id)?.status())
    }

    pub(crate) fn stop(&self, id: Uuid) -> Result<(), ImportError> {
        let operation = self.get(id)?;
        if operation.request_stop() {
            operation.stop_sent(None);
        }
        Ok(())
    }

    pub(crate) fn release(&self, id: Uuid) {
        self.0.lock().expect("imports").remove(&id);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_import_atomicity_sqlite() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("data.csv");
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE items (id INT NOT NULL PRIMARY KEY, note TEXT NOT NULL, optional TEXT);
            CREATE TABLE spare (id INT);",
        )
        .unwrap();
        let target = ObjectRef {
            catalog: "main".into(),
            schema: None,
            name: "items".into(),
            kind: ObjectKind::Table,
            identity: None,
        };
        let mut options = CsvOptions {
            has_header: true,
            null_token: Some("<NULL>".into()),
        };
        let mapping = ["id", "note", "optional"]
            .into_iter()
            .enumerate()
            .map(|(source_index, column)| CsvMapping {
                source_index,
                column: column.into(),
            })
            .collect::<Vec<_>>();
        std::fs::write(
            &path,
            "id,note,optional\n1,\"你好,\"\"one\"\"\nline\",<NULL>\n2,,",
        )
        .unwrap();
        assert_eq!(preview_csv(&path, &options).unwrap().sample[0][2], None);
        let op = Operation::new();
        assert_eq!(
            sqlite_import(&mut db, &target, &path, &options, &mapping, &op).unwrap(),
            2
        );
        assert_eq!(
            db.query_row("SELECT note,optional FROM items WHERE id=1", [], |row| Ok(
                (row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)
            ))
            .unwrap(),
            ("你好,\"one\"\nline".into(), None)
        );
        assert_eq!(
            db.query_row("SELECT note,optional FROM items WHERE id=2", [], |row| Ok(
                (row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)
            ))
            .unwrap(),
            ("".into(), Some("".into()))
        );

        options.has_header = false;
        std::fs::write(&path, "3,third,\n4,next,\n1,duplicate,\n").unwrap();
        assert!(sqlite_import(
            &mut db,
            &target,
            &path,
            &options,
            &mapping,
            &Operation::new()
        )
        .unwrap_err()
        .to_string()
        .contains("record 3"));
        assert_eq!(
            db.query_row("SELECT count(*) FROM items", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
        std::fs::write(&path, "3,ok,\n4,\"unclosed").unwrap();
        assert!(sqlite_import(
            &mut db,
            &target,
            &path,
            &options,
            &mapping,
            &Operation::new()
        )
        .is_err());
        std::fs::write(&path, "3,ok,\nnotAnInt,next,\n").unwrap();
        assert!(sqlite_import(
            &mut db,
            &target,
            &path,
            &options,
            &mapping,
            &Operation::new()
        )
        .unwrap_err()
        .to_string()
        .contains("record 2"));
        std::fs::write(&path, "3,ok,\n4,<NULL>,\n").unwrap();
        assert!(sqlite_import(
            &mut db,
            &target,
            &path,
            &options,
            &mapping,
            &Operation::new()
        )
        .unwrap_err()
        .to_string()
        .contains("record 2"));
        assert_eq!(
            db.query_row("SELECT count(*) FROM items", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );

        let database = temp.path().join("contended.db");
        let console = rusqlite::Connection::open(&database).unwrap();
        console.execute_batch("CREATE TABLE items (id INT NOT NULL PRIMARY KEY, note TEXT NOT NULL, optional TEXT);
            BEGIN IMMEDIATE; INSERT INTO items VALUES(7,'pending',NULL);").unwrap();
        let mut writer = rusqlite::Connection::open(&database).unwrap();
        writer.busy_timeout(std::time::Duration::ZERO).unwrap();
        assert!(sqlite_import(
            &mut writer,
            &target,
            &path,
            &options,
            &mapping,
            &Operation::new()
        )
        .unwrap_err()
        .to_string()
        .contains("SQLite is busy"));
        console.execute_batch("COMMIT").unwrap();
        assert_eq!(
            writer
                .query_row("SELECT id FROM items", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            7
        );
    }
    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL TLS fixture"]
    async fn csv_import_atomicity_pg() {
        use crate::{
            domain::{DatabaseKind, PostgresSslMode},
            test_support::required_env,
        };
        let config = required_env("DBVERSE_TEST_PG_URL")
            .parse::<tokio_postgres::Config>()
            .unwrap();
        let profile = ConnectionProfile {
            id: Uuid::new_v4(),
            display_name: "Fixture".into(),
            kind: DatabaseKind::Postgresql,
            config: ConnectionConfig::Postgresql {
                host: "localhost".into(),
                port: config.get_ports()[0],
                username: config.get_user().unwrap().into(),
                database: config.get_dbname().unwrap().into(),
                ssl_mode: PostgresSslMode::VerifyFull,
                tls_root_certificate: Some(required_env("DBVERSE_TEST_PG_CA")),
            },
            secret_refs: vec![],
            last_used_at: None,
            ssh: None,
        };
        let password = config
            .get_password()
            .map(|value| std::str::from_utf8(value).unwrap());
        let (other, _driver) = open_postgres(&profile, password, None).await.unwrap();
        let (console, _console_driver) = open_postgres(&profile, password, None).await.unwrap();
        let schema = format!("t_{}", Uuid::new_v4().simple());
        other.batch_execute(&format!("CREATE SCHEMA {schema};
            CREATE TABLE {schema}.items (id INT NOT NULL PRIMARY KEY, note TEXT NOT NULL, optional TEXT);
            CREATE TABLE {schema}.console (value TEXT);
            CREATE FUNCTION {schema}.slow() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN IF NEW.id=503 THEN PERFORM pg_sleep(0.4); END IF; RETURN NEW; END $$;
            CREATE TRIGGER delay BEFORE INSERT ON {schema}.items FOR EACH ROW EXECUTE FUNCTION {schema}.slow();")).await.unwrap();
        console
            .batch_execute(&format!(
                "BEGIN; INSERT INTO {schema}.console VALUES ('keep')"
            ))
            .await
            .unwrap();
        let object = ObjectRef {
            catalog: config.get_dbname().unwrap().into(),
            schema: Some(schema.clone()),
            name: "items".into(),
            kind: ObjectKind::Table,
            identity: None,
        };
        let mapping = || {
            ["id", "note", "optional"]
                .into_iter()
                .enumerate()
                .map(|(source_index, column)| CsvMapping {
                    source_index,
                    column: column.into(),
                })
                .collect::<Vec<_>>()
        };
        let options = || CsvOptions {
            has_header: true,
            null_token: Some("NULL".into()),
        };
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("input.csv");
        std::fs::write(
            &path,
            r#"id,note,optional
1,"你好,""one""
line",NULL
2,,"#,
        )
        .unwrap();
        let (writer, _writer_driver) = open_postgres(&profile, password, None).await.unwrap();
        assert_eq!(
            pg_import(
                writer,
                object.clone(),
                path.clone(),
                options(),
                mapping(),
                &Operation::new()
            )
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            other
                .query_one(&format!("SELECT note FROM {schema}.items WHERE id=1"), &[])
                .await
                .unwrap()
                .get::<_, String>(0),
            r#"你好,"one"
line"#
        );
        std::fs::write(
            &path,
            "id,note,optional
3,new,
4,new,
2,duplicate,",
        )
        .unwrap();
        let (writer, _writer_driver) = open_postgres(&profile, password, None).await.unwrap();
        let error = pg_import(
            writer,
            object.clone(),
            path.clone(),
            options(),
            mapping(),
            &Operation::new(),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("record 4"));
        assert!(error.to_string().contains("duplicate"));

        let mut body = String::from(
            "id,note,optional
",
        );
        for id in 3..2000 {
            body.push_str(&format!(
                "{id},cancel,
"
            ));
        }
        std::fs::write(&path, body).unwrap();
        let (writer, _writer_driver) = open_postgres(&profile, password, None).await.unwrap();
        let operation = Arc::new(Operation::new());
        let work = operation.clone();
        let job = tokio::spawn(async move {
            pg_import(writer, object, path, options(), mapping(), &work).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while operation.status().fetched_rows < 500 {
                assert!(!job.is_finished(), "import ended before first batch");
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(operation.request_stop());
        assert!(matches!(job.await.unwrap(), Err(ImportError::Cancelled)));
        assert_eq!(
            other
                .query_one(&format!("SELECT count(*) FROM {schema}.items"), &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            2
        );
        console.batch_execute("COMMIT").await.unwrap();
        assert_eq!(
            other
                .query_one(&format!("SELECT count(*) FROM {schema}.console"), &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            1
        );
        other
            .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
            .await
            .unwrap();
    }
}
