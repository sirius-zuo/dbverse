use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::{
    catalog::ObjectRef,
    connectors::{
        postgres::{explain_read, open_postgres, postgres_columns, postgres_row, ExplainError, PlanNode, PostgresCancel, PostgresDriver},
        relational::{self, Client as RemoteClient, RemoteError},
        sqlite::SqliteConnector,
    },
    domain::{ConnectionConfig, ConnectionProfile},
    operation::{Operation, OperationState, OperationStatus, ResultPage, SpoolError},
    query_safety::{classify_sql, StatementSafety},
    result_model::{ResultColumn, ValueType},
    row_edits::{self, RowChange},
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
    #[error("Commit or roll back the open transaction first.")]
    TransactionPending,
    #[error("The transaction is aborted. Roll it back before continuing.")]
    TransactionFailed,
    #[error("The transaction outcome is unknown. The app will not retry it.")]
    TransactionUnknown,
    #[error("Transaction command failed: {0}")]
    Transaction(String),
    #[error(transparent)]
    RowEdit(#[from] row_edits::RowEditError),
    #[error(transparent)]
    Remote(#[from] RemoteError),
    #[error("Could not open the connection: {0}")]
    Open(String),
    #[error(transparent)]
    Spool(#[from] SpoolError),
}

#[derive(Clone, Default)]
pub(crate) struct SessionStore(Arc<Mutex<HashMap<Uuid, Arc<Session>>>>);

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TransactionMode {
    #[default]
    Auto,
    Manual,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TransactionPhase {
    #[default]
    Idle,
    Pending,
    Failed,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TransactionState {
    mode: TransactionMode,
    phase: TransactionPhase,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TransactionAction {
    Commit,
    Rollback,
}

impl TransactionAction {
    fn sql(self) -> &'static str {
        match self {
            Self::Commit => "COMMIT",
            Self::Rollback => "ROLLBACK",
        }
    }
}

type SharedTransaction = Arc<Mutex<TransactionState>>;

struct Session {
    tab_id: Uuid,
    queue: mpsc::Sender<Request>,
    current: Mutex<Option<Arc<Operation>>>,
    interrupt: Interrupt,
    transaction: SharedTransaction,
    controlling: AtomicBool,
}

struct Work {
    operation: Arc<Operation>,
    sql: String,
}

enum Request {
    Run(Work),
    Explain(String, oneshot::Sender<Result<PlanNode, SessionError>>),
    ApplyEdits(ObjectRef, Vec<RowChange>, oneshot::Sender<Result<u64, SessionError>>),
    Control(
        Control,
        oneshot::Sender<Result<TransactionState, SessionError>>,
    ),
}

enum Control {
    Mode(TransactionMode),
    Finish(TransactionAction),
}

struct ControlGuard<'a>(&'a AtomicBool);
impl Drop for ControlGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

enum Interrupt {
    Sqlite(rusqlite::InterruptHandle),
    Postgres(Box<PostgresCancel>),
    DriverOwned,
}

impl Interrupt {
    async fn send(&self) -> Option<String> {
        match self {
            Self::DriverOwned => None,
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
        let transaction = Arc::new(Mutex::new(TransactionState::default()));
        let worker_transaction = transaction.clone();
        let interrupt = match &profile.config {
            ConnectionConfig::Sqlite { path } => {
                let path = path.clone();
                let connection =
                    tokio::task::spawn_blocking(move || rusqlite::Connection::open(path))
                        .await
                        .map_err(|error| SessionError::Open(error.to_string()))?
                        .map_err(|error| SessionError::Open(error.to_string()))?;
                let cancel = connection.get_interrupt_handle();
                tokio::task::spawn_blocking(move || {
                    sqlite_worker(connection, inbox, worker_transaction)
                });
                Interrupt::Sqlite(cancel)
            }
            ConnectionConfig::Postgresql { .. } => {
                let (client, driver) = open_postgres(profile, password, None)
                    .await
                    .map_err(|error| SessionError::Open(error.to_string()))?;
                let cancel = driver.cancel_handle(&client);
                tokio::spawn(postgres_worker(client, driver, inbox, worker_transaction));
                Interrupt::Postgres(Box::new(cancel))
            }
            config if relational::supported(config) => {
                let client = RemoteClient::open(profile, password).await
                    .map_err(|error| SessionError::Open(error.to_string()))?;
                tokio::spawn(remote_worker(client, inbox, worker_transaction));
                Interrupt::DriverOwned
            }
            _ => return Err(SessionError::Unsupported),
        };
        let id = Uuid::new_v4();
        let session = Session {
            tab_id: tab,
            queue,
            current: Mutex::new(None),
            interrupt,
            transaction,
            controlling: AtomicBool::new(false),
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
        if session.controlling.load(Ordering::Acquire)
            || current.as_ref().is_some_and(|operation| operation.busy())
        {
            return Err(SessionError::Busy);
        }
        let operation = Arc::new(Operation::new());
        session
            .queue
            .try_send(Request::Run(Work {
                operation: operation.clone(),
                sql,
            }))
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

    pub(crate) fn captured_result(&self, id: Uuid, result: Uuid) -> Result<Arc<Operation>, SessionError> {
        let session = self.session(id)?;
        let current = session.current.lock().expect("current operation");
        current.as_ref().filter(|operation| operation.status().result_id == Some(result))
            .cloned().ok_or(SessionError::OperationMissing)
    }

    pub(crate) async fn stop(&self, session: Uuid, operation: Uuid) -> Result<(), SessionError> {
        let session = self.session(session)?;
        let operation = session.operation(operation)?;
        session.stop(&operation).await;
        Ok(())
    }

    pub(crate) fn transaction(&self, id: Uuid) -> Result<TransactionState, SessionError> {
        Ok(*self.session(id)?.transaction.lock().expect("transaction"))
    }

    pub(crate) fn transaction_of_tab(&self, tab: Uuid) -> Option<(Uuid, TransactionState)> {
        self.0
            .lock()
            .expect("session store")
            .iter()
            .find(|(_, session)| session.tab_id == tab)
            .map(|(&id, session)| (id, *session.transaction.lock().expect("transaction")))
    }

    pub(crate) async fn set_mode(
        &self,
        id: Uuid,
        mode: TransactionMode,
    ) -> Result<TransactionState, SessionError> {
        self.control(id, Control::Mode(mode)).await
    }

    pub(crate) async fn finish_transaction(
        &self,
        id: Uuid,
        action: TransactionAction,
    ) -> Result<TransactionState, SessionError> {
        self.control(id, Control::Finish(action)).await
    }

    pub(crate) async fn explain(&self, id: Uuid, sql: String) -> Result<PlanNode, SessionError> {
        let session = self.session(id)?;
        let (send, receive) = oneshot::channel();
        let _guard = session.enqueue_control(Request::Explain(sql, send))?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    pub(crate) async fn apply_edits(
        &self, id: Uuid, object: ObjectRef, changes: Vec<RowChange>,
    ) -> Result<u64, SessionError> {
        let session = self.session(id)?;
        let (send, receive) = oneshot::channel();
        let _guard = session.enqueue_control(Request::ApplyEdits(object, changes, send))?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    async fn control(&self, id: Uuid, control: Control) -> Result<TransactionState, SessionError> {
        let session = self.session(id)?;
        let (send, receive) = oneshot::channel();
        let _guard = session.enqueue_control(Request::Control(control, send))?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    pub(crate) async fn close(&self, id: Uuid) -> Result<(), SessionError> {
        let session = {
            let mut sessions = self.0.lock().expect("session store");
            let session = sessions.get(&id).ok_or(SessionError::Closed)?;
            if session.controlling.load(Ordering::Acquire) {
                return Err(SessionError::Busy);
            }
            let phase = session.transaction.lock().expect("transaction").phase;
            if matches!(phase, TransactionPhase::Pending | TransactionPhase::Failed) {
                return Err(SessionError::TransactionPending);
            }
            sessions.remove(&id).ok_or(SessionError::Closed)?
        };
        let operation = session.current.lock().expect("current operation").take();
        if let Some(operation) = operation {
            session.stop(&operation).await;
        }
        Ok(())
    }
}

impl Session {
    fn enqueue_control(&self, request: Request) -> Result<ControlGuard<'_>, SessionError> {
        let current = self.current.lock().expect("current operation");
        if current.as_ref().is_some_and(|operation| operation.busy())
            || self.controlling.swap(true, Ordering::AcqRel) {
            return Err(SessionError::Busy);
        }
        let guard = ControlGuard(&self.controlling);
        self.queue.try_send(request).map_err(|_| SessionError::Closed)?;
        Ok(guard)
    }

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
    #[error(transparent)]
    Transaction(#[from] SessionError),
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
                QueryError::Postgres(error) if may_write && pg_connection_lost(error) => {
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

pub(crate) fn pg_connection_lost(error: &tokio_postgres::Error) -> bool {
    error.is_closed()
        || error
            .code()
            .is_some_and(|code| code.code().starts_with("08"))
        || error
            .as_db_error()
            .is_some_and(|error| matches!(error.severity(), "FATAL" | "PANIC"))
}

fn sqlite_worker(
    connection: rusqlite::Connection,
    mut inbox: mpsc::Receiver<Request>,
    tx: SharedTransaction,
) {
    while let Some(message) = inbox.blocking_recv() {
        match message {
            Request::Run(work) => {
                let result = run_sqlite_transaction(&connection, &work, &tx);
                set_phase(&tx, sqlite_phase(&connection));
                finish(&work.operation, result, false);
            }
            Request::Explain(_, reply) => { let _ = reply.send(Err(SessionError::Unsupported)); }
            Request::ApplyEdits(object, changes, reply) => {
                let result = apply_sqlite_edits(&connection, &tx, &object, changes);
                set_phase(&tx, sqlite_phase(&connection));
                let _ = reply.send(result);
            }
            Request::Control(control, reply) => {
                let decision = transaction_command(&tx, control);
                let result = decision.and_then(|action| {
                    if let Some(action) = action {
                        let outcome = connection.execute_batch(action.sql());
                        set_phase(&tx, sqlite_phase(&connection));
                        outcome.map_err(|error| SessionError::Transaction(error.to_string()))?;
                    }
                    Ok(*tx.lock().expect("transaction"))
                });
                let _ = reply.send(result);
            }
        }
    }
}

fn apply_sqlite_edits(
    conn: &rusqlite::Connection, tx: &SharedTransaction, object: &ObjectRef, changes: Vec<RowChange>,
) -> Result<u64, SessionError> {
    if changes.is_empty() { return Ok(0); }
    let nested = !conn.is_autocommit();
    let manual = tx.lock().expect("transaction").mode == TransactionMode::Manual;
    let control = |sql| conn.execute_batch(sql).map_err(|error| SessionError::Transaction(error.to_string()));
    if nested { control("SAVEPOINT dbverse_row_edits")?; } else { control("BEGIN IMMEDIATE")?; }
    let result = row_edits::apply_sqlite(conn, object, changes);
    match result {
        Ok(applied) => {
            if nested {
                control("RELEASE dbverse_row_edits")?;
            } else if !manual {
                if let Err(error) = control("COMMIT") {
                    if !conn.is_autocommit() { control("ROLLBACK")?; }
                    return Err(error);
                }
            }
            Ok(applied)
        }
        Err(error) => {
            if nested && conn.is_autocommit() {
                return Err(SessionError::Transaction(format!("{error}. SQLite rolled back the entire transaction.")));
            }
            if nested {
                control("ROLLBACK TO dbverse_row_edits; RELEASE dbverse_row_edits")?;
            } else if !conn.is_autocommit() {
                control("ROLLBACK")?;
            }
            Err(error.into())
        }
    }
}

fn sqlite_phase(connection: &rusqlite::Connection) -> TransactionPhase {
    if connection.is_autocommit() {
        TransactionPhase::Idle
    } else {
        TransactionPhase::Pending
    }
}

fn set_phase(transaction: &SharedTransaction, phase: TransactionPhase) {
    transaction.lock().expect("transaction").phase = phase;
}

fn transaction_command(
    transaction: &SharedTransaction,
    control: Control,
) -> Result<Option<TransactionAction>, SessionError> {
    let mut tx = transaction.lock().expect("transaction");
    match control {
        Control::Mode(mode) => {
            if tx.mode != mode && tx.phase != TransactionPhase::Idle {
                return Err(SessionError::TransactionPending);
            }
            tx.mode = mode;
            Ok(None)
        }
        Control::Finish(action) => match tx.phase {
            TransactionPhase::Idle => Ok(None),
            TransactionPhase::Unknown => Err(SessionError::TransactionUnknown),
            TransactionPhase::Failed if action == TransactionAction::Commit => {
                Err(SessionError::TransactionFailed)
            }
            _ => Ok(Some(action)),
        },
    }
}

#[derive(Clone, Copy)]
enum ExplicitTransaction {
    Begin,
    Commit(bool),
    Rollback(Option<bool>),
}

fn explicit_transaction(sql: &str) -> Option<ExplicitTransaction> {
    use sqlparser::{ast::Statement, dialect::GenericDialect, parser::Parser};

    let statements = Parser::parse_sql(&GenericDialect, sql).ok()?;
    match statements.as_slice() {
        [Statement::StartTransaction { .. }] => Some(ExplicitTransaction::Begin),
        [Statement::Commit { chain, .. }] => Some(ExplicitTransaction::Commit(*chain)),
        [Statement::Rollback { chain, savepoint }] => Some(ExplicitTransaction::Rollback(
            savepoint.is_none().then_some(*chain),
        )),
        _ => None,
    }
}

fn run_sqlite_transaction(
    connection: &rusqlite::Connection,
    work: &Work,
    tx: &SharedTransaction,
) -> Result<Option<u64>, QueryError> {
    if work.operation.cancellation_requested() {
        return Err(QueryError::Cancelled);
    }
    if connection.is_autocommit()
        && tx.lock().expect("transaction").mode == TransactionMode::Manual
        && explicit_transaction(&work.sql).is_none()
    {
        connection.execute_batch("BEGIN")?;
        set_phase(tx, TransactionPhase::Pending);
    }
    run_sqlite(connection, work)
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
    mut inbox: mpsc::Receiver<Request>,
    tx: SharedTransaction,
) {
    while let Some(message) = inbox.recv().await {
        match message {
            Request::Run(work) => run_postgres_transaction(&client, work, &tx).await,
            Request::Explain(sql, reply) => {
                let result = explain_read(&client, &sql).await;
                if let Err(ExplainError::Query(error)) = &result {
                    let phase = tx.lock().expect("transaction").phase;
                    if phase == TransactionPhase::Pending {
                        set_phase(&tx, if pg_connection_lost(error) { TransactionPhase::Unknown } else { TransactionPhase::Failed });
                    }
                }
                let _ = reply.send(result.map_err(|error| SessionError::Transaction(error.to_string())));
            }
            Request::ApplyEdits(object, changes, reply) => {
                let _ = reply.send(apply_pg_edits(&client, &tx, &object, changes).await);
            }
            Request::Control(control, reply) => {
                let result = match transaction_command(&tx, control) {
                    Ok(Some(action)) => postgres_finish(&client, &tx, action).await,
                    Ok(None) => Ok(*tx.lock().expect("transaction")),
                    Err(error) => Err(error),
                };
                let _ = reply.send(result);
            }
        }
    }
}

async fn apply_pg_edits(
    client: &tokio_postgres::Client, tx: &SharedTransaction, object: &ObjectRef, changes: Vec<RowChange>,
) -> Result<u64, SessionError> {
    if changes.is_empty() { return Ok(0); }
    let state = *tx.lock().expect("transaction");
    let nested = match state.phase {
        TransactionPhase::Idle => false,
        TransactionPhase::Pending => true,
        TransactionPhase::Failed => return Err(SessionError::TransactionFailed),
        TransactionPhase::Unknown => return Err(SessionError::TransactionUnknown),
    };
    let start = if nested { "SAVEPOINT dbverse_row_edits" } else { "BEGIN" };
    if let Err(error) = client.batch_execute(start).await {
        return Err(pg_edit_control_error(tx, error, nested));
    }
    match row_edits::apply_pg(client, object, changes).await {
        Ok(applied) => {
            if nested {
                client.batch_execute("RELEASE dbverse_row_edits").await
                    .map_err(|error| pg_edit_control_error(tx, error, true))?;
            } else if state.mode == TransactionMode::Manual {
                set_phase(tx, TransactionPhase::Pending);
            } else {
                postgres_finish(client, tx, TransactionAction::Commit).await?;
            }
            Ok(applied)
        }
        Err(error) => {
            if nested {
                client.batch_execute("ROLLBACK TO dbverse_row_edits; RELEASE dbverse_row_edits").await
                    .map_err(|error| pg_edit_control_error(tx, error, true))?;
            } else {
                postgres_finish(client, tx, TransactionAction::Rollback).await?;
            }
            Err(error.into())
        }
    }
}

fn pg_edit_control_error(tx: &SharedTransaction, error: tokio_postgres::Error, nested: bool) -> SessionError {
    if pg_connection_lost(&error) {
        set_phase(tx, TransactionPhase::Unknown);
        SessionError::TransactionUnknown
    } else {
        if nested { set_phase(tx, TransactionPhase::Failed); }
        row_edits::RowEditError::Postgres(error).into()
    }
}

async fn remote_worker(
    mut client: RemoteClient, mut inbox: mpsc::Receiver<Request>, tx: SharedTransaction,
) {
    while let Some(message) = inbox.recv().await {
        match message {
            Request::Run(work) => {
                let state = *tx.lock().expect("transaction");
                let result = async {
                    if state.phase == TransactionPhase::Unknown {
                        return Err(RemoteError::Unknown("Reopen the connection before running more SQL.".into()));
                    }
                    if work.operation.cancellation_requested() { return Err(RemoteError::Cancelled); }
                    if state.mode == TransactionMode::Manual && state.phase == TransactionPhase::Idle
                        && explicit_transaction(&work.sql).is_none()
                    {
                        client.begin().await?;
                    }
                    client.run(&work.sql, &work.operation).await
                }.await;
                let result = reconcile_remote(&mut client, &tx, result).await;
                let operation = work.operation;
                match result {
                    Ok(affected) => operation.finish(OperationState::Completed, affected, None),
                    Err(error @ RemoteError::CompletedBeforeStop) => {
                        operation.discard_result();
                        operation.finish(OperationState::Completed, None, Some(error.to_string()));
                    }
                    Err(RemoteError::Cancelled) => operation.finish(OperationState::Cancelled, None, None),
                    Err(error @ RemoteError::Unknown(_)) =>
                        operation.finish(OperationState::Unknown, None, Some(error.to_string())),
                    Err(error) => operation.finish(OperationState::Failed, None, Some(error.to_string())),
                }
            }
            Request::Control(control, reply) => {
                let result = match transaction_command(&tx, control) {
                    Ok(Some(action)) => {
                        let result = client.command(action.sql()).await;
                        reconcile_remote(&mut client, &tx, result).await
                            .map(|_| *tx.lock().expect("transaction")).map_err(SessionError::from)
                    }
                    Ok(None) => Ok(*tx.lock().expect("transaction")),
                    Err(error) => Err(error),
                };
                let _ = reply.send(result);
            }
            Request::ApplyEdits(object, changes, reply) => {
                let result = apply_remote_edits(&mut client, &tx, &object, changes).await;
                let _ = reply.send(result);
            }
            Request::Explain(_, reply) => { let _ = reply.send(Err(SessionError::Unsupported)); }
        }
    }
}

async fn reconcile_remote<T>(
    client: &mut RemoteClient, tx: &SharedTransaction, result: Result<T, RemoteError>,
) -> Result<T, RemoteError> {
    if matches!(result, Err(RemoteError::Unknown(_))) {
        set_phase(tx, TransactionPhase::Unknown);
        return result;
    }
    match client.transaction_phase().await {
        Ok(phase) => {
            set_phase(tx, phase);
            result
        }
        Err(error) => {
            set_phase(tx, TransactionPhase::Unknown);
            Err(RemoteError::Unknown(error.to_string()))
        }
    }
}

async fn apply_remote_edits(
    client: &mut RemoteClient, tx: &SharedTransaction, object: &ObjectRef, changes: Vec<RowChange>,
) -> Result<u64, SessionError> {
    if changes.is_empty() { return Ok(0); }
    let state = *tx.lock().expect("transaction");
    let nested = match state.phase {
        TransactionPhase::Idle => false,
        TransactionPhase::Pending => true,
        TransactionPhase::Failed => return Err(SessionError::TransactionFailed),
        TransactionPhase::Unknown => return Err(SessionError::TransactionUnknown),
    };
    let result = async {
        if nested { client.savepoint().await?; } else { client.begin().await?; }
        match client.edit_rows(object, changes).await {
            Ok(count) => {
                if nested {
                    client.release_savepoint().await?;
                } else if state.mode == TransactionMode::Auto {
                    client.command("COMMIT").await?;
                }
                Ok(count)
            }
            Err(error @ RemoteError::Unknown(_)) => Err(error),
            Err(error) => {
                if nested {
                    client.rollback_savepoint().await?;
                } else {
                    client.command("ROLLBACK").await?;
                }
                Err(error)
            }
        }
    }.await;
    Ok(reconcile_remote(client, tx, result).await?)
}

async fn postgres_finish(
    client: &tokio_postgres::Client,
    tx: &SharedTransaction,
    action: TransactionAction,
) -> Result<TransactionState, SessionError> {
    match client.batch_execute(action.sql()).await {
        Ok(()) => {
            set_phase(tx, TransactionPhase::Idle);
            Ok(*tx.lock().expect("transaction"))
        }
        Err(error) if pg_connection_lost(&error) => {
            set_phase(tx, TransactionPhase::Unknown);
            Err(SessionError::TransactionUnknown)
        }
        Err(error) => {
            // A server error at COMMIT has a definitive outcome. PostgreSQL ends
            // that transaction, for example when a deferred constraint fails.
            if action == TransactionAction::Commit {
                set_phase(tx, TransactionPhase::Idle);
            }
            Err(SessionError::Transaction(
                error
                    .as_db_error()
                    .map(|error| error.message().into())
                    .unwrap_or_else(|| error.to_string()),
            ))
        }
    }
}

async fn run_postgres_transaction(
    client: &tokio_postgres::Client,
    work: Work,
    tx: &SharedTransaction,
) {
    let may_write = classify_sql(&work.sql).safety != StatementSafety::ReadOnly;
    let current = *tx.lock().expect("transaction");
    let explicit = explicit_transaction(&work.sql);
    if current.phase == TransactionPhase::Unknown
        || (current.phase == TransactionPhase::Failed
            && matches!(explicit, Some(ExplicitTransaction::Commit(_))))
    {
        let error = if current.phase == TransactionPhase::Unknown {
            SessionError::TransactionUnknown
        } else {
            SessionError::TransactionFailed
        };
        if current.phase == TransactionPhase::Unknown {
            work.operation
                .finish(OperationState::Unknown, None, Some(error.to_string()));
        } else {
            finish(&work.operation, Err(error.into()), may_write);
        }
        return;
    }
    if work.operation.cancellation_requested() {
        finish(&work.operation, Err(QueryError::Cancelled), may_write);
        return;
    }
    if current.mode == TransactionMode::Manual
        && current.phase == TransactionPhase::Idle
        && explicit.is_none()
    {
        if let Err(error) = client.batch_execute("BEGIN").await {
            finish(&work.operation, Err(error.into()), false);
            return;
        }
        set_phase(tx, TransactionPhase::Pending);
    }
    let result = run_postgres(client, &work, may_write).await;
    let current = tx.lock().expect("transaction").phase;
    match (&result, explicit) {
        (Ok(_), Some(ExplicitTransaction::Begin | ExplicitTransaction::Rollback(None))) => {
            set_phase(tx, TransactionPhase::Pending)
        }
        (
            Ok(_),
            Some(ExplicitTransaction::Commit(chain) | ExplicitTransaction::Rollback(Some(chain))),
        ) => set_phase(
            tx,
            if chain {
                TransactionPhase::Pending
            } else {
                TransactionPhase::Idle
            },
        ),
        (Err(QueryError::Postgres(error)), _)
            if pg_connection_lost(error) && current != TransactionPhase::Idle =>
        {
            set_phase(tx, TransactionPhase::Unknown)
        }
        (Err(QueryError::Postgres(_)), Some(ExplicitTransaction::Commit(_))) => {
            set_phase(tx, TransactionPhase::Idle)
        }
        (Err(QueryError::Postgres(_)), _) if current == TransactionPhase::Pending => {
            set_phase(tx, TransactionPhase::Failed)
        }
        _ => {}
    }
    finish(&work.operation, result, may_write);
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

    async fn exercise_transactions(profile: &ConnectionProfile, password: Option<&str>) {
        let store = SessionStore::default();
        let writer = store.open(profile, Uuid::new_v4(), password).await.unwrap();
        let reader = store.open(profile, Uuid::new_v4(), password).await.unwrap();
        let table = format!("txn_{}", Uuid::new_v4().simple());
        let run = |id, sql| store.start(id, sql).unwrap();
        let create = run(writer, format!("CREATE TABLE {table}(value integer)"));
        assert_eq!(
            terminal(&store, writer, create).await.state,
            OperationState::Completed
        );
        store
            .set_mode(writer, TransactionMode::Manual)
            .await
            .unwrap();
        let insert = run(writer, format!("INSERT INTO {table} VALUES (7)"));
        assert_eq!(
            terminal(&store, writer, insert).await.state,
            OperationState::Completed
        );
        assert_eq!(
            store.transaction(writer).unwrap().phase,
            TransactionPhase::Pending
        );
        assert!(store.set_mode(writer, TransactionMode::Auto).await.is_err());
        assert!(store.close(writer).await.is_err());

        async fn count(store: &SessionStore, id: Uuid, table: &str) -> crate::result_model::Value {
            let query = store
                .start(id, format!("SELECT count(*) FROM {table}"))
                .unwrap();
            let result = terminal(store, id, query).await.result_id.unwrap();
            store.read_page(id, result, 0, 1).unwrap().result.rows[0][0].clone()
        }
        use crate::result_model::Value;
        assert_eq!(count(&store, reader, &table).await, Value::Integer(0));
        assert_eq!(count(&store, writer, &table).await, Value::Integer(1));
        store
            .finish_transaction(writer, TransactionAction::Commit)
            .await
            .unwrap();
        assert_eq!(count(&store, reader, &table).await, Value::Integer(1));

        let insert = run(writer, format!("INSERT INTO {table} VALUES (8)"));
        terminal(&store, writer, insert).await;
        store
            .finish_transaction(writer, TransactionAction::Rollback)
            .await
            .unwrap();
        assert_eq!(count(&store, reader, &table).await, Value::Integer(1));
        let drop = run(reader, format!("DROP TABLE {table}"));
        terminal(&store, reader, drop).await;
        store.close(writer).await.unwrap();
        store.close(reader).await.unwrap();
    }

    #[tokio::test]
    async fn session_transaction_sqlite() {
        let directory = tempfile::tempdir().unwrap();
        let profile = fixture(
            DatabaseKind::Sqlite,
            ConnectionConfig::Sqlite {
                path: directory
                    .path()
                    .join("transaction.db")
                    .to_string_lossy()
                    .into_owned(),
            },
        );
        exercise_transactions(&profile, None).await;
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL fixture"]
    async fn session_transaction_pg() {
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
            .map(|bytes| std::str::from_utf8(bytes).unwrap());
        exercise_transactions(&profile, password).await;

        let store = SessionStore::default();
        let session = store
            .open(&profile, Uuid::new_v4(), password)
            .await
            .unwrap();
        for sql in [
            "CREATE TEMP TABLE deferred_fixture(x integer)",
            "CREATE FUNCTION pg_temp.defer_fixture() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_sleep(20); RETURN NEW; END $$",
            "CREATE CONSTRAINT TRIGGER deferred_fixture AFTER INSERT ON deferred_fixture
                DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION pg_temp.defer_fixture()",
        ] {
            let op = store.start(session, sql.into()).unwrap();
            assert_eq!(terminal(&store, session, op).await.state, OperationState::Completed);
        }
        let op = store
            .start(session, "SELECT pg_backend_pid()".into())
            .unwrap();
        let result = terminal(&store, session, op).await.result_id.unwrap();
        let page = store.read_page(session, result, 0, 1).unwrap();
        let crate::result_model::Value::Integer(pid) = page.result.rows[0][0] else {
            panic!("PostgreSQL backend pid expected");
        };
        let pid = i32::try_from(pid).unwrap();
        store
            .set_mode(session, TransactionMode::Manual)
            .await
            .unwrap();
        let op = store
            .start(session, "INSERT INTO deferred_fixture VALUES (1)".into())
            .unwrap();
        assert_eq!(
            terminal(&store, session, op).await.state,
            OperationState::Completed
        );
        let committing = store.clone();
        let commit = tokio::spawn(async move {
            committing
                .finish_transaction(session, TransactionAction::Commit)
                .await
        });
        let (control, _driver) = open_postgres(&profile, password, None).await.unwrap();
        timeout(Duration::from_secs(5), async {
            loop {
                let row = control.query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid=$1 AND query='COMMIT' AND wait_event='PgSleep')",
                    &[&pid],
                ).await.unwrap();
                if row.get::<_, bool>(0) { break; }
                sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("commit reached the deferred trigger");
        control
            .query_one("SELECT pg_terminate_backend($1)", &[&pid])
            .await
            .unwrap();
        let outcome = commit.await.unwrap();
        assert!(
            matches!(outcome, Err(SessionError::TransactionUnknown)),
            "{outcome:?}"
        );
        assert_eq!(
            store.transaction(session).unwrap().phase,
            TransactionPhase::Unknown
        );
        assert!(matches!(
            store
                .finish_transaction(session, TransactionAction::Commit)
                .await,
            Err(SessionError::TransactionUnknown)
        ));
        store.close(session).await.unwrap();
    }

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
