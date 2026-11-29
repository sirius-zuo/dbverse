use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::TryStreamExt;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::{
    connectors::{
        postgres::{open_postgres, postgres_columns, postgres_row, PostgresCancel, PostgresDriver},
        sqlite::SqliteConnector,
    },
    domain::{ConnectionConfig, ConnectionProfile},
    operation::{Operation, OperationState, OperationStatus, ResultPage, SpoolError},
    query_safety::{classify_sql, StatementSafety},
    result_model::{ResultColumn, ValueType},
};

#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionError {
    #[error("This connection is no longer open.")]
    Closed,
    #[error("This session already has an active operation.")]
    Busy,
    #[error("The operation is no longer active in this session.")]
    OperationMissing,
    #[error("This database does not have a SQL session.")]
    Unsupported,
    #[error("Could not open the connection: {0}")]
    Open(String),
    #[error(transparent)]
    Spool(#[from] SpoolError),
}

#[derive(Clone, Default)]
pub(crate) struct SessionStore(Arc<Mutex<HashMap<Uuid, Arc<Session>>>>);

struct Session {
    _tab_id: Uuid,
    queue: mpsc::Sender<Work>,
    current: Mutex<Option<Arc<Operation>>>,
    interrupt: Interrupt,
}

struct Work {
    operation: Arc<Operation>,
    sql: String,
}

enum Interrupt {
    Sqlite(rusqlite::InterruptHandle),
    Postgres(Box<PostgresCancel>),
}

impl Interrupt {
    async fn send(&self) -> Option<String> {
        match self {
            Self::Sqlite(handle) => {
                handle.interrupt();
                None
            }
            Self::Postgres(handle) => {
                match tokio::time::timeout(Duration::from_secs(5), handle.send()).await {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => {
                        Some(format!("Stop request could not reach the server: {error}"))
                    }
                    Err(_) => Some("The server did not acknowledge the stop request.".into()),
                }
            }
        }
    }
}

impl SessionStore {
    pub(crate) async fn open(
        &self,
        profile: &ConnectionProfile,
        tab: Uuid,
        password: Option<&str>,
    ) -> Result<Uuid, SessionError> {
        let (queue, inbox) = mpsc::channel(1);
        let interrupt = match &profile.config {
            ConnectionConfig::Sqlite { path } => {
                let path = path.clone();
                let connection =
                    tokio::task::spawn_blocking(move || rusqlite::Connection::open(path))
                        .await
                        .map_err(|error| SessionError::Open(error.to_string()))?
                        .map_err(|error| SessionError::Open(error.to_string()))?;
                let cancel = connection.get_interrupt_handle();
                tokio::task::spawn_blocking(move || sqlite_worker(connection, inbox));
                Interrupt::Sqlite(cancel)
            }
            ConnectionConfig::Postgresql { .. } => {
                let (client, driver) = open_postgres(profile, password, None)
                    .await
                    .map_err(|error| SessionError::Open(error.to_string()))?;
                let cancel = driver.cancel_handle(&client);
                tokio::spawn(postgres_worker(client, driver, inbox));
                Interrupt::Postgres(Box::new(cancel))
            }
            _ => return Err(SessionError::Unsupported),
        };
        let id = Uuid::new_v4();
        let session = Session {
            _tab_id: tab,
            queue,
            current: Mutex::new(None),
            interrupt,
        };
        self.0
            .lock()
            .expect("session store")
            .insert(id, Arc::new(session));
        Ok(id)
    }

    fn session(&self, id: Uuid) -> Result<Arc<Session>, SessionError> {
        self.0
            .lock()
            .expect("session store")
            .get(&id)
            .cloned()
            .ok_or(SessionError::Closed)
    }

    pub(crate) fn start(&self, session: Uuid, sql: String) -> Result<Uuid, SessionError> {
        let session = self.session(session)?;
        let mut current = session.current.lock().expect("current operation");
        if current.as_ref().is_some_and(|operation| operation.busy()) {
            return Err(SessionError::Busy);
        }
        let operation = Arc::new(Operation::new());
        session
            .queue
            .try_send(Work {
                operation: operation.clone(),
                sql,
            })
            .map_err(|_| SessionError::Closed)?;
        let id = operation.id();
        *current = Some(operation);
        Ok(id)
    }

    pub(crate) fn poll(
        &self,
        session: Uuid,
        operation: Uuid,
    ) -> Result<OperationStatus, SessionError> {
        Ok(self.session(session)?.operation(operation)?.status())
    }

    pub(crate) fn read_page(
        &self,
        session: Uuid,
        result: Uuid,
        start: usize,
        limit: usize,
    ) -> Result<ResultPage, SessionError> {
        let session = self.session(session)?;
        let operation = session
            .current
            .lock()
            .expect("current operation")
            .as_ref()
            .cloned()
            .ok_or(SessionError::OperationMissing)?;
        Ok(operation.page(result, start, limit)?)
    }

    pub(crate) async fn stop(&self, session: Uuid, operation: Uuid) -> Result<(), SessionError> {
        let session = self.session(session)?;
        let operation = session.operation(operation)?;
        session.stop(&operation).await;
        Ok(())
    }

    pub(crate) async fn close(&self, id: Uuid) -> Result<(), SessionError> {
        let session = self
            .0
            .lock()
            .expect("session store")
            .remove(&id)
            .ok_or(SessionError::Closed)?;
        let operation = session.current.lock().expect("current operation").take();
        if let Some(operation) = operation {
            session.stop(&operation).await;
        }
        Ok(())
    }
}

impl Session {
    fn operation(&self, id: Uuid) -> Result<Arc<Operation>, SessionError> {
        self.current
            .lock()
            .expect("current operation")
            .as_ref()
            .filter(|operation| operation.id() == id)
            .cloned()
            .ok_or(SessionError::OperationMissing)
    }

    async fn stop(&self, operation: &Operation) {
        if operation.request_stop() {
            let error = self.interrupt.send().await;
            operation.stop_sent(error);
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum QueryError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Spool(#[from] SpoolError),
    #[error("The query was cancelled.")]
    Cancelled,
    #[error("Enter one SQL statement to run.")]
    ExpectedStatement,
}

fn finish(operation: &Operation, result: Result<Option<u64>, QueryError>, may_write: bool) {
    match result {
        Ok(affected) => operation.finish(OperationState::Completed, affected, None),
        Err(error) => {
            let state = match &error {
                QueryError::Cancelled => OperationState::Cancelled,
                QueryError::Sqlite(rusqlite::Error::SqliteFailure(code, _))
                    if code.code == rusqlite::ErrorCode::OperationInterrupted
                        && operation.cancellation_requested() =>
                {
                    OperationState::Cancelled
                }
                QueryError::Postgres(error)
                    if error.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED)
                        && operation.cancellation_requested() =>
                {
                    OperationState::Cancelled
                }
                QueryError::Postgres(error) if may_write && error.is_closed() => {
                    OperationState::Unknown
                }
                _ => OperationState::Failed,
            };
            let message = match &error {
                QueryError::Postgres(error) => error
                    .as_db_error()
                    .map(|db| db.message().to_owned())
                    .unwrap_or_else(|| error.to_string()),
                _ => error.to_string(),
            };
            operation.finish(state, None, Some(message));
        }
    }
}

fn sqlite_worker(connection: rusqlite::Connection, mut inbox: mpsc::Receiver<Work>) {
    while let Some(work) = inbox.blocking_recv() {
        let result = run_sqlite(&connection, &work);
        finish(&work.operation, result, false);
    }
}

fn run_sqlite(connection: &rusqlite::Connection, work: &Work) -> Result<Option<u64>, QueryError> {
    if work.operation.cancellation_requested() {
        return Err(QueryError::Cancelled);
    }
    let mut batch = rusqlite::Batch::new(connection, &work.sql);
    let mut statement = batch.next()?.ok_or(QueryError::ExpectedStatement)?;
    if batch.next()?.is_some() {
        return Err(QueryError::ExpectedStatement);
    }
    let column_count = statement.column_count();
    let read_only = statement.readonly();
    let previous_changes = connection.total_changes();
    if column_count == 0 {
        statement.execute([])?;
    } else {
        work.operation.publish(
            statement
                .column_names()
                .into_iter()
                .map(|name| ResultColumn {
                    name: name.to_owned(),
                    value_type: ValueType::DatabaseSpecific,
                    database_type: None,
                })
                .collect(),
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if work.operation.cancellation_requested() {
                return Err(QueryError::Cancelled);
            }
            work.operation
                .append(&SqliteConnector::read_row(row, column_count)?)?;
        }
    }
    Ok((!read_only).then(|| {
        if connection.total_changes() > previous_changes {
            connection.changes()
        } else {
            0
        }
    }))
}

async fn postgres_worker(
    client: tokio_postgres::Client,
    _driver: PostgresDriver,
    mut inbox: mpsc::Receiver<Work>,
) {
    while let Some(work) = inbox.recv().await {
        let may_write = classify_sql(&work.sql).safety != StatementSafety::ReadOnly;
        let result = run_postgres(&client, &work, may_write).await;
        finish(&work.operation, result, may_write);
    }
}

async fn run_postgres(
    client: &tokio_postgres::Client,
    work: &Work,
    may_write: bool,
) -> Result<Option<u64>, QueryError> {
    if work.operation.cancellation_requested() {
        return Err(QueryError::Cancelled);
    }
    let statement = client.prepare(&work.sql).await?;
    work.operation.publish(postgres_columns(&statement))?;
    if work.operation.cancellation_requested() {
        return Err(QueryError::Cancelled);
    }
    let rows = client
        .query_raw(
            &statement,
            std::iter::empty::<&(dyn tokio_postgres::types::ToSql + Sync)>(),
        )
        .await?;
    tokio::pin!(rows);
    while let Some(row) = rows.as_mut().try_next().await? {
        work.operation.append(&postgres_row(&row))?;
    }
    Ok(if may_write || statement.columns().is_empty() {
        rows.rows_affected()
    } else {
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DatabaseKind, PostgresSslMode};
    use crate::operation::OperationState;
    use crate::test_support::required_env;
    use tokio::time::{sleep, timeout, Duration};

    const SQLITE_ROWS: &str = "WITH RECURSIVE n(x) AS (
        VALUES (1) UNION ALL SELECT x+1 FROM n WHERE x<10000
    ) SELECT x FROM n";
    const SQLITE_SLOW: &str = "WITH RECURSIVE n(x) AS (
        VALUES (1) UNION ALL SELECT x+1 FROM n WHERE x<1000000000
    ) SELECT sum(x) FROM n";

    fn fixture(kind: DatabaseKind, config: ConnectionConfig) -> ConnectionProfile {
        ConnectionProfile {
            id: Uuid::new_v4(),
            display_name: "Lifecycle fixture".into(),
            kind,
            config,
            secret_refs: vec![],
            last_used_at: None,
            ssh: None,
        }
    }

    async fn terminal(store: &SessionStore, session: Uuid, operation: Uuid) -> OperationStatus {
        timeout(Duration::from_secs(15), async {
            loop {
                let status = store.poll(session, operation).unwrap();
                if status.state.is_terminal() {
                    return status;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("operation did not finish")
    }

    async fn exercise(
        store: &SessionStore,
        profile: &ConnectionProfile,
        password: Option<String>,
        rows: &str,
        slow: &str,
    ) {
        let tab = Uuid::new_v4();
        let id = store.open(profile, tab, password.as_deref()).await.unwrap();
        let operation = store.start(id, rows.into()).unwrap();
        let report = terminal(store, id, operation).await;
        assert_eq!(
            report.state,
            OperationState::Completed,
            "{:?}",
            report.message
        );
        assert_eq!(report.fetched_rows, 10_000);
        let result = report.result_id.unwrap();
        let page1 = store.read_page(id, result, 0, 100).unwrap();
        let page2 = store.read_page(id, result, 100, 100).unwrap();
        assert_eq!(page1.result.rows.len(), 100);
        assert_eq!(
            page2.result.rows[0][0],
            crate::result_model::Value::Integer(101)
        );
        assert_eq!(page2.next_offset, Some(200));

        let create = store
            .start(id, "CREATE TEMP TABLE lifecycle(value integer)".into())
            .unwrap();
        assert_eq!(
            terminal(store, id, create).await.state,
            OperationState::Completed
        );
        assert!(store.read_page(id, result, 0, 100).is_err());
        let write = store
            .start(id, "INSERT INTO lifecycle VALUES (1),(2)".into())
            .unwrap();
        assert_eq!(terminal(store, id, write).await.affected_rows, Some(2));
        let failure = store
            .start(id, "SELECT missing FROM lifecycle".into())
            .unwrap();
        assert_eq!(
            terminal(store, id, failure).await.state,
            OperationState::Failed
        );

        let old = store.start(id, slow.into()).unwrap();
        sleep(Duration::from_millis(150)).await;
        assert_eq!(store.poll(id, old).unwrap().state, OperationState::Running);
        store.stop(id, old).await.unwrap();
        assert_eq!(
            terminal(store, id, old).await.state,
            OperationState::Cancelled
        );
        let new = store
            .start(id, "SELECT count(*) FROM lifecycle".into())
            .unwrap();
        assert!(store.stop(id, old).await.is_err());
        assert_eq!(
            terminal(store, id, new).await.state,
            OperationState::Completed
        );
        store.close(id).await.unwrap();
        let replacement = store.open(profile, tab, password.as_deref()).await.unwrap();
        assert_ne!(id, replacement);
        assert!(store.poll(id, new).is_err());
        assert!(store.poll(replacement, new).is_err());
        store.close(replacement).await.unwrap();
    }

    #[tokio::test]
    async fn operation_lifecycle_sqlite() {
        let directory = tempfile::tempdir().unwrap();
        let profile = fixture(
            DatabaseKind::Sqlite,
            ConnectionConfig::Sqlite {
                path: directory
                    .path()
                    .join("test.db")
                    .to_string_lossy()
                    .into_owned(),
            },
        );
        exercise(
            &SessionStore::default(),
            &profile,
            None,
            SQLITE_ROWS,
            SQLITE_SLOW,
        )
        .await;
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL fixture"]
    async fn operation_lifecycle_pg() {
        let config = required_env("DBVERSE_TEST_PG_URL")
            .parse::<tokio_postgres::Config>()
            .unwrap();
        let tokio_postgres::config::Host::Tcp(host) = &config.get_hosts()[0] else {
            panic!("TCP fixture required");
        };
        let profile = fixture(
            DatabaseKind::Postgresql,
            ConnectionConfig::Postgresql {
                host: host.clone(),
                port: config.get_ports()[0],
                database: config.get_dbname().unwrap().into(),
                username: config.get_user().unwrap().into(),
                ssl_mode: PostgresSslMode::Require,
                tls_root_certificate: None,
            },
        );
        let password = config
            .get_password()
            .map(|bytes| std::str::from_utf8(bytes).unwrap().to_owned());
        exercise(
            &SessionStore::default(),
            &profile,
            password,
            "SELECT generate_series(1,10000)",
            "SELECT pg_sleep(30)",
        )
        .await;
    }
}
