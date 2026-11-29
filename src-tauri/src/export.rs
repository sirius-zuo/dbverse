use std::{
    collections::{HashMap, HashSet},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{ser::SerializeMap, Deserialize, Serialize, Serializer};
use uuid::Uuid;

use crate::{
    operation::{Operation, OperationState, SpoolError},
    result_model::{ResultSet, Value},
};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ExportFormat {
    Csv,
    Json,
}

impl ExportFormat {
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ExportScope {
    Page { start: usize, length: usize },
    Full,
}

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ResultSource {
    Session { owner: Uuid, result: Uuid },
    Capture { owner: Uuid, result: Uuid },
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ExportError {
    #[error("The export was cancelled. Incomplete output was discarded.")]
    Cancelled,
    #[error("Finish fetching the result before exporting all rows.")]
    Incomplete,
    #[error("The selected result is no longer available.")]
    Missing,
    #[error(transparent)]
    Spool(#[from] SpoolError),
    #[error("Could not write the export file: {0}")]
    Io(#[from] io::Error),
    #[error("Could not write CSV: {0}")]
    Csv(#[from] csv::Error),
    #[error("Could not write JSON: {0}")]
    Json(#[from] serde_json::Error),
}

fn headers(names: &[String]) -> Vec<String> {
    let reserved: HashSet<_> = names.iter().map(String::as_str).collect();
    let mut used = HashSet::new();
    names
        .iter()
        .map(|name| {
            if used.insert(name.clone()) {
                return name.clone();
            }
            for suffix in 2.. {
                let candidate = format!("{name}_{suffix}");
                if !reserved.contains(candidate.as_str()) && used.insert(candidate.clone()) {
                    return candidate;
                }
            }
            unreachable!()
        })
        .collect()
}

fn make_safe_json(value: &serde_json::Value) -> serde_json::Value {
    const MAX_SAFE: u64 = 9_007_199_254_740_991;
    match value {
        serde_json::Value::Number(number)
            if number
                .as_i64()
                .is_some_and(|number| number.unsigned_abs() > MAX_SAFE)
                || number.as_u64().is_some_and(|number| number > MAX_SAFE) =>
        {
            serde_json::Value::String(number.to_string())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(make_safe_json).collect())
        }
        serde_json::Value::Object(fields) => serde_json::Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), make_safe_json(value)))
                .collect(),
        ),
        value => value.clone(),
    }
}

pub(crate) fn export_value(value: &Value) -> serde_json::Value {
    use serde_json::{json, Value as Json};
    match value {
        Value::Null => Json::Null,
        Value::Boolean(value) => json!(value),
        Value::Integer(value) => make_safe_json(&json!(value)),
        Value::Float(value) => json!(value),
        Value::Decimal(value)
        | Value::IntegerText(value)
        | Value::Text(value)
        | Value::DateTime(value)
        | Value::DatabaseSpecific(value) => json!(value),
        Value::Json(value) => make_safe_json(value),
        Value::Binary(value) => json!(STANDARD.encode(value)),
        Value::Vector(value) => json!(value),
        Value::Unsupported(value) => json!(format!("Unsupported type: {value}")),
        Value::Undecodable(value) => json!(format!("Could not decode: {value}")),
    }
}

struct JsonRow<'a>(&'a [String], &'a [Value]);

impl Serialize for JsonRow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in self.0.iter().zip(self.1) {
            map.serialize_entry(key, &export_value(value))?;
        }
        map.end()
    }
}

fn write_result(
    captured: &Operation,
    result: Uuid,
    scope: ExportScope,
    format: ExportFormat,
    destination: &Path,
    mut stopped: impl FnMut(usize) -> bool,
) -> Result<usize, ExportError> {
    let status = captured.status();
    if matches!(scope, ExportScope::Full) && status.state != OperationState::Completed {
        return Err(ExportError::Incomplete);
    }
    let (mut start, end) = match scope {
        ExportScope::Page { start, length } => {
            (start, start.saturating_add(length).min(status.fetched_rows))
        }
        ExportScope::Full => (0, status.fetched_rows),
    };
    if stopped(0) {
        return Err(ExportError::Cancelled);
    }
    let destination_dir = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(destination_dir)?;
    let mut writer = BufWriter::new(file.as_file_mut());
    let first = captured.page(result, start, 1)?;
    let names = first
        .result
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect::<Vec<_>>();
    let keys = headers(&names);
    let mut written = 0;

    if matches!(format, ExportFormat::Csv) {
        let mut csv = csv::Writer::from_writer(&mut writer);
        csv.write_record(&names)?;
        while start < end {
            let page = captured.page(result, start, (end - start).min(100))?;
            for row in page.result.rows {
                if stopped(written) {
                    return Err(ExportError::Cancelled);
                }
                let fields = row.iter().map(|value| match export_value(value) {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::String(value) => value,
                    value => value.to_string(),
                });
                csv.write_record(fields)?;
                written += 1;
                start += 1;
            }
        }
        csv.flush()?;
    } else {
        writer.write_all(b"[")?;
        while start < end {
            let page = captured.page(result, start, (end - start).min(100))?;
            for row in page.result.rows {
                if stopped(written) {
                    return Err(ExportError::Cancelled);
                }
                if written > 0 {
                    writer.write_all(b",")?;
                }
                writer.write_all(b"\n")?;
                serde_json::to_writer(&mut writer, &JsonRow(&keys, &row))?;
                written += 1;
                start += 1;
            }
        }
        writer.write_all(if written == 0 { b"]" } else { b"\n]" })?;
    }
    writer.flush()?;
    drop(writer);
    file.as_file().sync_all()?;
    if stopped(written) {
        return Err(ExportError::Cancelled);
    }
    file.persist(destination).map_err(|error| error.error)?;
    Ok(written)
}

#[derive(Clone, Default)]
pub(crate) struct CaptureStore(Arc<Mutex<HashMap<Uuid, Arc<Operation>>>>);

impl CaptureStore {
    pub(crate) fn reserve(&self, owner: Uuid) -> Arc<Operation> {
        let capture = Arc::new(Operation::new());
        if let Some(previous) = self
            .0
            .lock()
            .expect("capture store")
            .insert(owner, capture.clone())
        {
            previous.request_stop();
            previous.stop_sent(None);
        }
        capture
    }

    pub(crate) fn complete(&self, owner: Uuid, result: &ResultSet) -> Result<Uuid, ExportError> {
        let captured = self.reserve(owner);
        captured.publish(result.columns.clone())?;
        for row in &result.rows {
            captured.append(row)?;
        }
        let id = captured.status().result_id.ok_or(ExportError::Missing)?;
        captured.finish(OperationState::Completed, None, None);
        Ok(id)
    }

    pub(crate) fn get(&self, owner: Uuid) -> Result<Arc<Operation>, ExportError> {
        self.0
            .lock()
            .expect("capture store")
            .get(&owner)
            .cloned()
            .ok_or(ExportError::Missing)
    }

    pub(crate) fn release(&self, owner: Uuid) {
        if let Some(capture) = self.0.lock().expect("capture store").remove(&owner) {
            capture.request_stop();
            capture.stop_sent(None);
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct ExportJobs(Arc<Mutex<HashMap<Uuid, Arc<ExportJob>>>>);

struct ExportJob {
    cancel: AtomicBool,
    status: Mutex<ExportStatus>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportStatus {
    state: OperationState,
    rows_written: usize,
    message: Option<String>,
}

impl ExportJobs {
    pub(crate) fn start(
        &self,
        capture: Arc<Operation>,
        result: Uuid,
        scope: ExportScope,
        format: ExportFormat,
        destination: PathBuf,
    ) -> Result<Uuid, ExportError> {
        if capture.status().result_id != Some(result) {
            return Err(ExportError::Missing);
        }
        let id = Uuid::new_v4();
        let job = Arc::new(ExportJob {
            cancel: AtomicBool::new(false),
            status: Mutex::new(ExportStatus {
                state: OperationState::Running,
                rows_written: 0,
                message: None,
            }),
        });
        self.0.lock().expect("export jobs").insert(id, job.clone());
        tokio::task::spawn_blocking(move || {
            let outcome = write_result(&capture, result, scope, format, &destination, |rows| {
                job.status.lock().expect("export status").rows_written = rows;
                job.cancel.load(Ordering::Acquire)
            });
            let mut status = job.status.lock().expect("export status");
            match outcome {
                Ok(rows) => {
                    status.state = OperationState::Completed;
                    status.rows_written = rows;
                }
                Err(ExportError::Cancelled) => {
                    status.state = OperationState::Cancelled;
                    status.message = Some(ExportError::Cancelled.to_string());
                }
                Err(error) => {
                    status.state = OperationState::Failed;
                    status.message = Some(format!("{error} Incomplete output was discarded."));
                }
            }
        });
        Ok(id)
    }

    pub(crate) fn poll(&self, id: Uuid) -> Result<ExportStatus, ExportError> {
        let jobs = self.0.lock().expect("export jobs");
        let job = jobs.get(&id).ok_or(ExportError::Missing)?;
        let status = job.status.lock().expect("export status").clone();
        Ok(status)
    }

    pub(crate) fn cancel(&self, id: Uuid) {
        if let Some(job) = self.0.lock().expect("export jobs").get(&id) {
            let mut status = job.status.lock().expect("export status");
            if !status.state.is_terminal() {
                status.state = OperationState::CancellationRequested;
                job.cancel.store(true, Ordering::Release);
            }
        }
    }

    pub(crate) fn release(&self, id: Uuid) {
        self.cancel(id);
        self.0.lock().expect("export jobs").remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result_model::Value;

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL fixture"]
    async fn result_transfer_pg() {
        use crate::{
            domain::{ConnectionConfig, ConnectionProfile, DatabaseKind, PostgresSslMode},
            session::SessionStore,
            test_support::required_env,
        };
        let config = required_env("DBVERSE_TEST_PG_URL").parse::<tokio_postgres::Config>().unwrap();
        let tokio_postgres::config::Host::Tcp(host) = &config.get_hosts()[0] else { panic!("TCP fixture required"); };
        let profile = ConnectionProfile {
            id: Uuid::new_v4(), display_name: "Export fixture".into(), kind: DatabaseKind::Postgresql,
            config: ConnectionConfig::Postgresql {
                host: host.clone(), port: config.get_ports()[0],
                database: config.get_dbname().unwrap().into(), username: config.get_user().unwrap().into(),
                ssl_mode: PostgresSslMode::Require, tls_root_certificate: None,
            },
            secret_refs: vec![], last_used_at: None, ssh: None,
        };
        let store = SessionStore::default();
        let password = config.get_password().map(|bytes| std::str::from_utf8(bytes).unwrap());
        let session = store.open(&profile, Uuid::new_v4(), password).await.unwrap();
        async fn run(store: &SessionStore, session: Uuid, sql: &str) -> crate::operation::OperationStatus {
            let id = store.start(session, sql.into()).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let state = store.poll(session, id).unwrap();
                    if state.state.is_terminal() {
                        assert_eq!(state.state, OperationState::Completed, "{:?}", state.message);
                        return state;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }).await.unwrap()
        }
        run(&store, session, "CREATE TEMP TABLE transfer_fixture(value integer)").await;
        let result = run(&store, session, "INSERT INTO transfer_fixture SELECT generate_series(1,205)
            RETURNING value, 123456789012345678901234567890.00100::numeric AS exact").await.result_id.unwrap();
        let capture = store.captured_result(session, result).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("full.json");
        assert_eq!(write_result(&capture, result, ExportScope::Full, ExportFormat::Json, &path, |_| false).unwrap(), 205);
        let exported: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(exported[204]["value"], 205);
        assert_eq!(exported[204]["exact"], "123456789012345678901234567890.00100");
        let count = run(&store, session, "SELECT count(*) AS runs FROM transfer_fixture").await.result_id.unwrap();
        assert_eq!(store.read_page(session, count, 0, 1).unwrap().result.rows, vec![vec![Value::Integer(205)]]);
        store.close(session).await.unwrap();
    }

    #[tokio::test]
    async fn result_transfer_table_keeps_a_filtered_snapshot_across_pages() {
        use crate::{domain::{ConnectionConfig, ConnectionProfile, DatabaseKind}, preview::{collect_preview, PreviewRequest}};
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("table.db");
        let database = rusqlite::Connection::open(&db_path).unwrap();
        database.execute_batch("
            CREATE TABLE items(id INTEGER PRIMARY KEY, category TEXT);
            WITH RECURSIVE nums(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM nums WHERE n < 205)
            INSERT INTO items SELECT n, CASE WHEN n > 200 THEN 'hidden' ELSE 'visible' END FROM nums;
        ").unwrap();
        let profile = ConnectionProfile {
            id: Uuid::new_v4(), display_name: "Table transfer fixture".into(), kind: DatabaseKind::Sqlite,
            config: ConnectionConfig::Sqlite { path: db_path.to_str().unwrap().into() },
            secret_refs: vec![], last_used_at: None, ssh: None,
        };
        let capture = Arc::new(Operation::new());
        collect_preview(profile, None, PreviewRequest::SqliteSorted {
            table: "items".into(), sort_column: Some("id".into()), sort_direction: Some("DESC".into()),
            filters: vec![("category".into(), "eq".into(), "visible".into())], global_search: None,
        }, capture.clone()).await;
        let status = capture.status();
        assert_eq!(status.state, OperationState::Completed, "{:?}", status.message);
        assert_eq!(status.fetched_rows, 200);
        let result = status.result_id.unwrap();
        assert_eq!(capture.page(result, 0, 50).unwrap().result.rows[0][0], Value::Integer(200));
        database.execute("DELETE FROM items", []).unwrap();
        let path = directory.path().join("table.json");
        assert_eq!(write_result(&capture, result, ExportScope::Full, ExportFormat::Json, &path, |_| false).unwrap(), 200);
        let exported: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(exported[199]["id"], 1);
        assert_eq!(exported[50]["category"], "visible");
    }

    #[test]
    fn result_transfer_encodes_typed_rows_and_keeps_existing_file_on_cancel() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = operation_fixture(&["id", "id", "id_2", "data", "unset", "empty", "binary"]);
        let id = snapshot.status().result_id.unwrap();
        for i in 0..501 {
            snapshot.append(&[
                Value::Integer(i), Value::IntegerText("9007199254740993".into()),
                Value::Decimal("123456789012345678901234567890.00100".into()),
                Value::Json(serde_json::json!({"line":"comma, quote \" and \n break","nested":[true,null]})),
                Value::Null, Value::Text("".into()), Value::Binary(vec![0xff, 0]),
            ]).unwrap();
        }
        snapshot.finish(OperationState::Completed, None, None);
        let json = directory.path().join("test.json");
        write_result(
            &snapshot,
            id,
            ExportScope::Full,
            ExportFormat::Json,
            &json,
            |_| false,
        )
        .unwrap();
        let text = std::fs::read_to_string(json).unwrap();
        let value: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(value.len(), 501);
        assert_eq!(value[499]["id"], 499);
        assert_eq!(value[499]["id_3"], "9007199254740993");
        assert_eq!(value[499]["id_2"], "123456789012345678901234567890.00100");
        assert!(value[499]["unset"].is_null());
        assert_eq!(value[499]["empty"], "");
        assert_eq!(value[499]["binary"], "/wA=");
        assert_eq!(
            value[499]["data"]["nested"],
            serde_json::json!([true, null])
        );
        assert!(text.find("\"id\"").unwrap() < text.find("\"id_3\"").unwrap());

        let csv = directory.path().join("quoted.csv");
        write_result(
            &snapshot,
            id,
            ExportScope::Page {
                start: 499,
                length: 1,
            },
            ExportFormat::Csv,
            &csv,
            |_| false,
        )
        .unwrap();
        let mut reader = csv::Reader::from_path(&csv).unwrap();
        let record = reader.records().next().unwrap().unwrap();
        assert_eq!(&record[0], "499");
        assert_eq!(&record[4], "");
        assert_eq!(&record[5], "");
        assert!(record[3].contains("comma, quote"));
        drop(reader);
        std::fs::write(&csv, b"existing result").unwrap();
        let stopped = write_result(
            &snapshot,
            id,
            ExportScope::Full,
            ExportFormat::Csv,
            &csv,
            |rows| rows >= 101,
        );
        assert!(matches!(stopped, Err(ExportError::Cancelled)));
        assert_eq!(std::fs::read(csv).unwrap(), b"existing result");
    }

    fn operation_fixture(names: &[&str]) -> Operation {
        use crate::result_model::{ResultColumn, ValueType};
        let operation = Operation::new();
        operation
            .publish(
                names
                    .iter()
                    .map(|&name| ResultColumn {
                        name: name.into(),
                        value_type: ValueType::DatabaseSpecific,
                        database_type: None,
                    })
                    .collect(),
            )
            .unwrap();
        operation
    }
}
