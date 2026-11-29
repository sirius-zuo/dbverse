pub mod connectors;
mod catalog;
pub mod domain;
pub mod embeddings;
pub mod errors;
pub mod neo4j_model;
pub mod profiles;
mod query_library;
mod operation;
mod export;
mod preview;
mod session;
pub mod query_safety;
pub mod redis_model;
pub mod result_model;
mod row_edits;
#[cfg(test)]
mod relational_workflow_tests;
mod csv_import;
pub mod sqlite_schema;
mod transport;
#[cfg(test)]
mod test_support;

use connectors::sqlite::SqliteConnector;

use std::path::PathBuf;

use connectors::ConnectorRegistry;
use domain::{ConnectionProfile, ConnectorCapabilities, DatabaseKind};
use errors::{AppError, AppErrorCategory, AppRuntimeError};
use profiles::{load_profiles, save_profiles, validate_profile};
use query_safety::{classify_cypher, classify_sql, StatementClassification};
use neo4j_model::Neo4jQueryResult;
use sqlite_schema::{get_table_page, get_table_schema, list_indexes, list_tables, list_views};
use sqlite_schema::{FilterOp, ColumnFilter};
use sqlite_schema::{sqlite_get_table_page_sorted as sqlite_schema_get_table_page_sorted, sqlite_get_total_rows as sqlite_schema_get_total_rows};
use redis_model::{RedisScanResult, RedisKeyInfo, RedisResponse};

#[tauri::command]
fn select_file() -> Result<Option<String>, AppRuntimeError> {
    use rfd::FileDialog;
    
    let result = FileDialog::new()
        .set_title("Select SQLite Database")
        .add_filter("SQLite Database", &["db", "sqlite", "sqlite3"])
        .add_filter("Any File", &["*"])
        .pick_file();
    
    match result {
        Some(path) => Ok(Some(path.to_string_lossy().to_string())),
        None => Ok(None),
    }
}

#[tauri::command]
fn select_directory() -> Result<Option<String>, AppRuntimeError> {
    use rfd::FileDialog;
    
    let result = FileDialog::new()
        .set_title("Select LanceDB Database Directory")
        .pick_folder();
    
    match result {
        Some(path) => Ok(Some(path.to_string_lossy().to_string())),
        None => Ok(None),
    }
}

#[tauri::command]
fn classify_statement(sql: String) -> StatementClassification {
    classify_sql(&sql)
}

#[tauri::command]
fn get_capabilities_for_kind(kind: DatabaseKind) -> ConnectorCapabilities {
    ConnectorRegistry::capabilities_for(kind)
}

#[tauri::command]
fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn profile_catalog_path(app: &tauri::AppHandle) -> Result<PathBuf, AppRuntimeError> {
    use tauri::Manager;
    let data_dir = app.path().app_data_dir().map_err(|error| {
        AppRuntimeError::User(AppError::query_failed(
            "Could not locate the app data directory.",
            error,
        ))
    })?;
    Ok(profiles::catalog_path(
        &data_dir,
        std::env::current_dir().ok().as_deref(),
    ))
}

#[tauri::command]
fn list_connections(app: tauri::AppHandle) -> Result<Vec<ConnectionProfile>, AppRuntimeError> {
    load_profiles(&profile_catalog_path(&app)?)
}

#[tauri::command]
fn save_connection(
    app: tauri::AppHandle,
    profile: ConnectionProfile,
) -> Result<Vec<ConnectionProfile>, AppRuntimeError> {
    validate_profile(&profile)?;
    let path = profile_catalog_path(&app)?;
    let mut profiles = load_profiles(&path)?;
    profiles.retain(|existing| existing.id != profile.id);
    profiles.push(profile);
    save_profiles(&path, &profiles)?;
    Ok(profiles)
}

#[tauri::command]
fn delete_connection(
    app: tauri::AppHandle,
    profile_id: uuid::Uuid,
) -> Result<Vec<ConnectionProfile>, AppRuntimeError> {
    let path = profile_catalog_path(&app)?;
    let mut profiles = load_profiles(&path)?;
    profiles.retain(|existing| existing.id != profile_id);
    save_profiles(&path, &profiles)?;
    Ok(profiles)
}

#[tauri::command]
fn sqlite_execute_file_query(
    path: String,
    sql: String,
) -> Result<result_model::ResultSet, AppRuntimeError> {
    let connection = rusqlite::Connection::open(path).map_err(|error| {
        AppRuntimeError::User(errors::AppError {
            category: errors::AppErrorCategory::ConnectionFailed,
            message: "Could not open SQLite database.".to_string(),
            recovery_hint: Some("Check that the file exists and is readable.".to_string()),
            technical_details: Some(error.to_string()),
            operation_id: None,
        })
    })?;

    SqliteConnector::execute_sqlite_query(&connection, &sql).map_err(|error| {
        AppRuntimeError::User(errors::AppError {
            category: errors::AppErrorCategory::QueryError,
            message: "SQLite query failed.".to_string(),
            recovery_hint: None,
            technical_details: Some(error.to_string()),
            operation_id: None,
        })
    })
}

#[tauri::command]
async fn postgres_execute_query(
    profile: domain::ConnectionProfile,
    password: Option<String>,
    sql: String,
) -> Result<result_model::ResultSet, AppRuntimeError> {
    let (client, _driver) = connectors::postgres::open_postgres(&profile, password.as_deref(), None)
        .await
        .map_err(|error| AppRuntimeError::User(errors::AppError {
            category: errors::AppErrorCategory::ConnectionFailed,
            message: error.to_string(),
            recovery_hint: Some("Check the connection settings and TLS mode.".to_string()),
            technical_details: std::error::Error::source(&error).map(ToString::to_string),
            operation_id: None,
        }))?;

    connectors::postgres::execute_postgres_query(&client, &sql).await.map_err(|error| {
        AppRuntimeError::User(errors::AppError {
            category: errors::AppErrorCategory::QueryError,
            message: "PostgreSQL query failed.".to_string(),
            recovery_hint: None,
            technical_details: Some(error.to_string()),
            operation_id: None,
        })
    })
}

fn catalog_error(error: impl std::fmt::Display) -> AppRuntimeError {
    AppRuntimeError::User(AppError {
        category: errors::AppErrorCategory::QueryError,
        message: "Could not read database objects.".into(),
        recovery_hint: None,
        technical_details: Some(error.to_string()),
        operation_id: None,
    })
}

#[tauri::command]
fn configure_ssh_session(profile_id: uuid::Uuid, password: Option<String>) {
    transport::update_ssh_secret(profile_id, password);
}

fn session_error(error: impl std::fmt::Display) -> AppRuntimeError {
    AppRuntimeError::User(AppError::query_failed("SQL session operation failed.", error))
}

#[tauri::command]
async fn open_session(
    store: tauri::State<'_, session::SessionStore>,
    profile: domain::ConnectionProfile,
    tab_id: uuid::Uuid,
    password: Option<String>,
) -> Result<uuid::Uuid, AppRuntimeError> {
    store.open(&profile, tab_id, password.as_deref()).await.map_err(session_error)
}

#[tauri::command]
fn start_sql(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
    sql: String,
) -> Result<uuid::Uuid, AppRuntimeError> {
    store.start(session, sql).map_err(session_error)
}

#[tauri::command]
fn poll_operation(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
    operation: uuid::Uuid,
) -> Result<operation::OperationStatus, AppRuntimeError> {
    store.poll(session, operation).map_err(session_error)
}

#[tauri::command]
async fn read_page(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
    result: uuid::Uuid,
    start: usize,
    limit: usize,
) -> Result<operation::ResultPage, AppRuntimeError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || store.read_page(session, result, start, limit))
        .await.map_err(session_error)?.map_err(session_error)
}

#[tauri::command]
async fn stop_operation(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
    operation: uuid::Uuid,
) -> Result<(), AppRuntimeError> {
    store.stop(session, operation).await.map_err(session_error)
}

#[tauri::command]
async fn close_session(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
) -> Result<(), AppRuntimeError> {
    store.close(session).await.map_err(session_error)
}

#[tauri::command]
fn session_transaction(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
) -> Result<session::TransactionState, AppRuntimeError> {
    store.transaction(session).map_err(session_error)
}

#[tauri::command]
fn tab_transaction(
    store: tauri::State<'_, session::SessionStore>,
    tab_id: uuid::Uuid,
) -> Option<(uuid::Uuid, session::TransactionState)> {
    store.transaction_of_tab(tab_id)
}

#[tauri::command]
async fn set_transaction_mode(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
    mode: session::TransactionMode,
) -> Result<session::TransactionState, AppRuntimeError> {
    store.set_mode(session, mode).await.map_err(session_error)
}

#[tauri::command]
async fn finish_transaction(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
    action: session::TransactionAction,
) -> Result<session::TransactionState, AppRuntimeError> {
    store.finish_transaction(session, action).await.map_err(session_error)
}

#[tauri::command]
async fn apply_row_edits(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
    object: catalog::ObjectRef,
    changes: Vec<row_edits::RowChange>,
) -> Result<u64, AppRuntimeError> {
    store.apply_edits(session, object, changes).await.map_err(session_error)
}

#[tauri::command]
async fn explain_read(
    store: tauri::State<'_, session::SessionStore>,
    session: uuid::Uuid,
    sql: String,
) -> Result<connectors::postgres::PlanNode, AppRuntimeError> {
    store.explain(session, sql).await.map_err(session_error)
}

async fn with_query_library<T: Send + 'static>(
    app: tauri::AppHandle,
    query: impl FnOnce(query_library::Library) -> Result<T, query_library::LibraryError> + Send + 'static,
) -> Result<T, AppRuntimeError> {
    use tauri::Manager;
    let path = app.path().app_data_dir().map_err(catalog_error)?;
    tauri::async_runtime::spawn_blocking(move || query(query_library::Library::open(&path)?))
        .await.map_err(catalog_error)?
        .map_err(|error| AppRuntimeError::User(AppError::query_failed("Could not update the query library.", error)))
}

#[tauri::command]
async fn query_library(
    app: tauri::AppHandle,
    profile_id: uuid::Uuid,
    search: String,
) -> Result<query_library::QueryLibrary, AppRuntimeError> {
    with_query_library(app, move |library| library.search(profile_id, &search)).await
}

#[tauri::command]
async fn record_executed_query(
    app: tauri::AppHandle,
    profile_id: uuid::Uuid,
    text: String,
    succeeded: bool,
) -> Result<(), AppRuntimeError> {
    with_query_library(app, move |library| library.record(profile_id, &text, succeeded)).await
}

#[tauri::command]
async fn save_named_query(
    app: tauri::AppHandle,
    profile_id: uuid::Uuid,
    id: uuid::Uuid,
    name: String,
    text: String,
) -> Result<(), AppRuntimeError> {
    with_query_library(app, move |library| library.save(profile_id, id, &name, &text)).await
}

#[tauri::command]
async fn delete_named_query(
    app: tauri::AppHandle,
    profile_id: uuid::Uuid,
    id: uuid::Uuid,
) -> Result<(), AppRuntimeError> {
    with_query_library(app, move |library| library.delete_saved(profile_id, id)).await
}

#[tauri::command]
async fn list_catalog(
    profile: domain::ConnectionProfile,
    password: Option<String>,
) -> Result<Vec<catalog::ObjectRef>, AppRuntimeError> {
    if connectors::relational::supported(&profile.config) {
        let mut client = connectors::relational::Client::open(&profile, password.as_deref()).await.map_err(catalog_error)?;
        return client.list_objects().await.map_err(catalog_error);
    }
    let (client, _driver) = connectors::postgres::open_postgres(&profile, password.as_deref(), None)
        .await.map_err(catalog_error)?;
    catalog::list_pg_objects(&client).await.map_err(catalog_error)
}

#[tauri::command]
async fn catalog_completions(
    profile: domain::ConnectionProfile,
    password: Option<String>,
) -> Result<Vec<catalog::CompletionTable>, AppRuntimeError> {
    if connectors::relational::supported(&profile.config) {
        let mut client = connectors::relational::Client::open(&profile, password.as_deref()).await.map_err(catalog_error)?;
        return client.completions().await.map_err(catalog_error);
    }
    if let domain::ConnectionConfig::Sqlite { path } = &profile.config {
        let connection = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(catalog_error)?;
        return catalog::list_sqlite_completions(&connection).map_err(catalog_error);
    }
    let (client, _driver) = connectors::postgres::open_postgres(&profile, password.as_deref(), None)
        .await.map_err(catalog_error)?;
    catalog::list_pg_completions(&client).await.map_err(catalog_error)
}

#[tauri::command]
async fn describe_catalog_object(
    profile: domain::ConnectionProfile,
    password: Option<String>,
    object: catalog::ObjectRef,
) -> Result<catalog::ObjectDetail, AppRuntimeError> {
    if connectors::relational::supported(&profile.config) {
        let mut client = connectors::relational::Client::open(&profile, password.as_deref()).await.map_err(catalog_error)?;
        return client.describe(&object).await.map_err(catalog_error);
    }
    if let domain::ConnectionConfig::Sqlite { path } = &profile.config {
        let connection = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(catalog_error)?;
        return catalog::describe_sqlite_table(&connection, &object.name).map_err(catalog_error);
    }
    let (client, _driver) = connectors::postgres::open_postgres(&profile, password.as_deref(), None)
        .await.map_err(catalog_error)?;
    catalog::describe_pg_object(&client, &object).await.map_err(catalog_error)
}

#[tauri::command]
async fn browse_catalog_rows(
    profile: domain::ConnectionProfile,
    password: Option<String>,
    request: catalog::BrowseSpec,
    start: usize,
    limit: usize,
) -> Result<catalog::BrowsePage, AppRuntimeError> {
    if connectors::relational::supported(&profile.config) {
        let mut client = connectors::relational::Client::open(&profile, password.as_deref()).await.map_err(catalog_error)?;
        let operation = operation::Operation::new();
        client.preview(&request, &operation).await.map_err(catalog_error)?;
        let id = operation.status().result_id.ok_or_else(|| catalog_error("No columns are available."))?;
        let page = operation.page(id, start, limit).map_err(catalog_error)?;
        return Ok(catalog::BrowsePage { result: page.result, start, next_offset: page.next_offset });
    }
    if let domain::ConnectionConfig::Sqlite { path } = &profile.config {
        let connection = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(catalog_error)?;
        return catalog::browse_sqlite_rows(&connection, &request, start, limit).map_err(catalog_error);
    }
    let (client, _driver) = connectors::postgres::open_postgres(&profile, password.as_deref(), None)
        .await.map_err(catalog_error)?;
    catalog::browse_pg_rows(&client, &request, start, limit).await.map_err(catalog_error)
}

fn export_error(error: impl std::fmt::Display) -> AppRuntimeError {
    AppRuntimeError::User(AppError::query_failed("Result transfer failed.", error))
}

#[tauri::command]
async fn start_captured_preview(
    captures: tauri::State<'_, export::CaptureStore>,
    owner: uuid::Uuid,
    profile: domain::ConnectionProfile,
    password: Option<String>,
    request: preview::PreviewRequest,
) -> Result<(), AppRuntimeError> {
    let operation = captures.reserve(owner);
    tauri::async_runtime::spawn(preview::collect_preview(profile, password, request, operation));
    Ok(())
}

#[tauri::command]
fn captured_preview_status(
    captures: tauri::State<'_, export::CaptureStore>,
    owner: uuid::Uuid,
) -> Result<operation::OperationStatus, AppRuntimeError> {
    Ok(captures.get(owner).map_err(export_error)?.status())
}

#[tauri::command]
async fn captured_preview_page(
    captures: tauri::State<'_, export::CaptureStore>,
    owner: uuid::Uuid,
    result: uuid::Uuid,
    start: usize,
    limit: usize,
) -> Result<operation::ResultPage, AppRuntimeError> {
    let capture = captures.get(owner).map_err(export_error)?;
    tauri::async_runtime::spawn_blocking(move || capture.page(result, start, limit))
        .await.map_err(export_error)?.map_err(export_error)
}

#[tauri::command]
fn release_capture(captures: tauri::State<'_, export::CaptureStore>, owner: uuid::Uuid) {
    captures.release(owner);
}

#[tauri::command]
async fn choose_csv_source() -> Option<std::path::PathBuf> {
    rfd::AsyncFileDialog::new().set_title("Import CSV").add_filter("CSV", &["csv"])
        .pick_file().await.map(|file| file.path().to_path_buf())
}

#[tauri::command]
async fn preview_csv(
    path: std::path::PathBuf, options: csv_import::CsvOptions,
) -> Result<csv_import::CsvPreview, AppRuntimeError> {
    tauri::async_runtime::spawn_blocking(move || csv_import::preview_csv(&path, &options))
        .await.map_err(export_error)?.map_err(export_error)
}

#[tauri::command]
fn start_csv_import(
    jobs: tauri::State<'_, csv_import::ImportJobs>, profile: ConnectionProfile, password: Option<String>,
    object: catalog::ObjectRef, path: std::path::PathBuf, options: csv_import::CsvOptions,
    mapping: Vec<csv_import::CsvMapping>,
) -> uuid::Uuid {
    jobs.start(profile, password, object, path, options, mapping)
}

#[tauri::command]
fn poll_csv_import(
    jobs: tauri::State<'_, csv_import::ImportJobs>, operation: uuid::Uuid,
) -> Result<operation::OperationStatus, AppRuntimeError> {
    jobs.status(operation).map_err(export_error)
}

#[tauri::command]
fn stop_csv_import(
    jobs: tauri::State<'_, csv_import::ImportJobs>, operation: uuid::Uuid,
) -> Result<(), AppRuntimeError> {
    jobs.stop(operation).map_err(export_error)
}

#[tauri::command]
fn release_csv_import(jobs: tauri::State<'_, csv_import::ImportJobs>, operation: uuid::Uuid) {
    jobs.release(operation);
}

#[tauri::command]
async fn choose_export_destination(format: export::ExportFormat) -> Option<std::path::PathBuf> {
    let extension = format.extension();
    rfd::AsyncFileDialog::new().set_title("Export query results")
        .add_filter(extension, &[extension])
        .set_file_name(format!("results.{extension}"))
        .save_file().await.map(|file| file.path().to_path_buf())
}

#[tauri::command]
async fn export_result(
    sessions: tauri::State<'_, session::SessionStore>,
    captures: tauri::State<'_, export::CaptureStore>,
    exports: tauri::State<'_, export::ExportJobs>,
    source: export::ResultSource,
    scope: export::ExportScope,
    format: export::ExportFormat,
    destination: std::path::PathBuf,
) -> Result<uuid::Uuid, AppRuntimeError> {
    let (capture, result) = match source {
        export::ResultSource::Session { owner, result } =>
            (sessions.captured_result(owner, result).map_err(export_error)?, result),
        export::ResultSource::Capture { owner, result } =>
            (captures.get(owner).map_err(export_error)?, result),
    };
    exports.start(capture, result, scope, format, destination).map_err(export_error)
}

#[tauri::command]
fn poll_export(exports: tauri::State<'_, export::ExportJobs>, job: uuid::Uuid) -> Result<export::ExportStatus, AppRuntimeError> {
    exports.poll(job).map_err(export_error)
}

#[tauri::command]
fn cancel_export(exports: tauri::State<'_, export::ExportJobs>, job: uuid::Uuid) {
    exports.cancel(job);
}

#[tauri::command]
fn release_export(exports: tauri::State<'_, export::ExportJobs>, job: uuid::Uuid) {
    exports.release(job);
}

async fn capture_result(
    captures: &export::CaptureStore,
    owner: uuid::Uuid,
    result: result_model::ResultSet,
) -> Result<result_model::ResultSet, AppRuntimeError> {
    let captures = captures.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut result = result;
        if !result.columns.is_empty() {
            let id = captures.complete(owner, &result).map_err(export_error)?;
            result.metadata.operation_id = Some(id.to_string());
        }
        Ok(result)
    }).await.map_err(export_error)?
}

#[tauri::command]
async fn search_lancedb(
    captures: tauri::State<'_, export::CaptureStore>,
    owner: Option<uuid::Uuid>,
    request: connectors::lancedb::LanceSearchRequest,
) -> Result<result_model::ResultSet, AppRuntimeError> {
    let result = connectors::lancedb::search_lancedb(request)
        .await
        .map_err(|error| {
            AppRuntimeError::User(errors::AppError {
                category: errors::AppErrorCategory::QueryError,
                message: "LanceDB search failed.".to_string(),
                recovery_hint: Some(
                    "Check the database path, table name, vector field, and embedding dimensions."
                        .to_string(),
                ),
                technical_details: Some(error.to_string()),
                operation_id: None,
            })
        })?;
    if let Some(owner) = owner { capture_result(captures.inner(), owner, result).await } else { Ok(result) }
}

#[tauri::command]
async fn lancedb_list_datasets(path: String) -> Result<Vec<String>, AppRuntimeError> {
    connectors::lancedb::list_lancedb_datasets(&path)
        .await
        .map_err(|error| {
            AppRuntimeError::User(errors::AppError {
                category: errors::AppErrorCategory::QueryError,
                message: "LanceDB list datasets failed.".to_string(),
                recovery_hint: Some("Check that the path points to a valid LanceDB database.".to_string()),
                technical_details: Some(error.to_string()),
                operation_id: None,
            })
        })
}

#[tauri::command]
async fn lancedb_describe_vectors(
    path: String,
    table: String,
) -> Result<Vec<connectors::lancedb::LanceVectorInfo>, AppRuntimeError> {
    connectors::lancedb::describe_vectors(&path, &table).await.map_err(|error| {
        AppRuntimeError::User(errors::AppError {
            category: errors::AppErrorCategory::QueryError,
            message: "Could not read vector fields.".into(),
            recovery_hint: Some("Check the database path and table name.".into()),
            technical_details: Some(error.to_string()),
            operation_id: None,
        })
    })
}

#[tauri::command]
async fn lancedb_describe_dataset(
    path: String,
    table: String,
) -> Result<connectors::lancedb::LanceDatasetDetails, AppRuntimeError> {
    connectors::lancedb::describe_lance_dataset(&path, &table).await.map_err(catalog_error)
}

#[tauri::command]
async fn lancedb_query_dataset(
    request: connectors::lancedb::LanceDbQueryRequest,
) -> Result<(connectors::lancedb::LanceDbDatasetInfo, result_model::ResultSet), AppRuntimeError> {
    connectors::lancedb::query_lancedb_dataset(request)
        .await
        .map_err(|error| {
            AppRuntimeError::User(errors::AppError {
                category: errors::AppErrorCategory::QueryError,
                message: "LanceDB query failed.".to_string(),
                recovery_hint: Some("Check the database path and dataset name.".to_string()),
                technical_details: Some(error.to_string()),
                operation_id: None,
            })
        })
}

#[tauri::command]
async fn embed_text_openai(
    base_url: String,
    api_key: String,
    model: String,
    input: String,
) -> Result<embeddings::EmbeddingResponse, AppRuntimeError> {
    embeddings::embed_with_openai_compatible(base_url, api_key, model, input).await
}

#[tauri::command]
fn sqlite_list_tables(path: String) -> Result<Vec<String>, AppRuntimeError> {
    let connection = rusqlite::Connection::open(&path).map_err(|_| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::ConnectionFailed,
            message: "Could not open SQLite database.".into(),
            recovery_hint: Some("Check that the file exists and is readable.".into()),
            technical_details: None,
            operation_id: None,
        })
    })?;
    Ok(list_tables(&connection).map_err(|e| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::QueryError,
            message: "Failed to list tables.".into(),
            recovery_hint: None,
            technical_details: Some(e.to_string()),
            operation_id: None,
        })
    })?)
}

#[tauri::command]
fn sqlite_list_views(path: String) -> Result<Vec<String>, AppRuntimeError> {
    let connection = rusqlite::Connection::open(&path).map_err(|_| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::ConnectionFailed,
            message: "Could not open SQLite database.".into(),
            recovery_hint: Some("Check that the file exists and is readable.".into()),
            technical_details: None,
            operation_id: None,
        })
    })?;
    Ok(list_views(&connection).map_err(|e| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::QueryError,
            message: "Failed to list views.".into(),
            recovery_hint: None,
            technical_details: Some(e.to_string()),
            operation_id: None,
        })
    })?)
}

#[tauri::command]
fn sqlite_list_indexes(path: String) -> Result<Vec<(String, String)>, AppRuntimeError> {
    let connection = rusqlite::Connection::open(&path).map_err(|_| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::ConnectionFailed,
            message: "Could not open SQLite database.".into(),
            recovery_hint: Some("Check that the file exists and is readable.".into()),
            technical_details: None,
            operation_id: None,
        })
    })?;
    Ok(list_indexes(&connection).map_err(|e| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::QueryError,
            message: "Failed to list indexes.".into(),
            recovery_hint: None,
            technical_details: Some(e.to_string()),
            operation_id: None,
        })
    })?)
}

#[tauri::command]
fn sqlite_get_table_schema(path: String, table: String) -> Result<domain::TableSchema, AppRuntimeError> {
    let connection = rusqlite::Connection::open(&path).map_err(|_| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::ConnectionFailed,
            message: "Could not open SQLite database.".into(),
            recovery_hint: Some("Check that the file exists and is readable.".into()),
            technical_details: None,
            operation_id: None,
        })
    })?;
    get_table_schema(&connection, &table).map_err(|e| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::QueryError,
            message: "Failed to get table schema.".into(),
            recovery_hint: None,
            technical_details: Some(e.to_string()),
            operation_id: None,
        })
    })
}

#[tauri::command]
fn sqlite_get_table_page(path: String, table: String, offset: usize, limit: usize) -> Result<result_model::ResultSet, AppRuntimeError> {
    let connection = rusqlite::Connection::open(&path).map_err(|_| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::ConnectionFailed,
            message: "Could not open SQLite database.".into(),
            recovery_hint: Some("Check that the file exists and is readable.".into()),
            technical_details: None,
            operation_id: None,
        })
    })?;
    get_table_page(&connection, &table, offset, limit).map_err(|e| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::QueryError,
            message: "Failed to get table page.".into(),
            recovery_hint: None,
            technical_details: Some(e.to_string()),
            operation_id: None,
        })
    })
}

#[tauri::command]
fn sqlite_get_table_page_sorted(
    path: String,
    table: String,
    offset: u64,
    limit: u64,
    sort_column: Option<String>,
    sort_direction: Option<String>,
    filters: Vec<(String, String, String)>,
    global_search: Option<String>,
) -> Result<result_model::ResultSet, AppRuntimeError> {
    let connection = rusqlite::Connection::open(&path).map_err(|_| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::ConnectionFailed,
            message: "Could not open SQLite database.".into(),
            recovery_hint: Some("Check that the file exists and is readable.".into()),
            technical_details: None,
            operation_id: None,
        })
    })?;
    let parsed_filters: Vec<ColumnFilter> = filters
        .into_iter()
        .filter_map(|(col, op, val)| {
            op.parse::<FilterOp>().ok().map(|op| (col, op, val))
        })
        .collect();
    sqlite_schema_get_table_page_sorted(
        &connection,
        &table,
        offset,
        limit,
        sort_column.as_deref(),
        sort_direction.as_deref(),
        &parsed_filters,
        global_search.as_deref(),
    ).map_err(|e| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::QueryError,
            message: "Failed to get table page.".into(),
            recovery_hint: None,
            technical_details: Some(e.to_string()),
            operation_id: None,
        })
    })
}

#[tauri::command]
fn sqlite_get_total_rows(path: String, table: String) -> Result<i64, AppRuntimeError> {
    let connection = rusqlite::Connection::open(&path).map_err(|_| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::ConnectionFailed,
            message: "Could not open SQLite database.".into(),
            recovery_hint: Some("Check that the file exists and is readable.".into()),
            technical_details: None,
            operation_id: None,
        })
    })?;
    sqlite_schema_get_total_rows(&connection, &table).map_err(|e| {
        AppRuntimeError::User(AppError {
            category: AppErrorCategory::QueryError,
            message: "Failed to get row count.".into(),
            recovery_hint: None,
            technical_details: Some(e.to_string()),
            operation_id: None,
        })
    })
}

#[tauri::command]
async fn redis_execute_command(
    profile: domain::ConnectionProfile,
    password: Option<String>,
    command: String,
) -> Result<RedisResponse, AppRuntimeError> {
    connectors::redis_connector::execute_redis_command(&profile, password.as_deref(), &command)
        .await
}

#[tauri::command]
async fn redis_scan_keys(
    profile: domain::ConnectionProfile,
    password: Option<String>,
    pattern: String,
    cursor: u64,
    count: u32,
    key_type: Option<redis_model::RedisKeyType>,
) -> Result<RedisScanResult, AppRuntimeError> {
    connectors::redis_connector::scan_redis_keys(
        &profile,
        password.as_deref(),
        &pattern,
        cursor,
        count,
        key_type,
    )
    .await
}

#[tauri::command]
async fn redis_get_key(
    profile: domain::ConnectionProfile,
    password: Option<String>,
    key: String,
) -> Result<RedisKeyInfo, AppRuntimeError> {
    connectors::redis_connector::get_redis_key(&profile, password.as_deref(), &key).await
}

#[tauri::command]
async fn redis_edit_key(
    profile: ConnectionProfile,
    password: Option<String>,
    key: String,
    expected: redis_model::RedisKeyType,
    edit: redis_model::RedisEdit,
) -> Result<redis_model::RedisEditResult, AppRuntimeError> {
    connectors::redis_connector::edit_redis_key(&profile, password.as_deref(), &key, expected, edit)
        .await
}

#[tauri::command]
fn classify_cypher_statement(cypher: String) -> StatementClassification {
    classify_cypher(&cypher)
}

#[tauri::command]
async fn neo4j_execute_query(
    captures: tauri::State<'_, export::CaptureStore>,
    owner: Option<uuid::Uuid>,
    profile: domain::ConnectionProfile,
    password: Option<String>,
    cypher: String,
) -> Result<Neo4jQueryResult, AppRuntimeError> {
    if let Some(owner) = owner {
        let capture = captures.reserve(owner);
        return connectors::neo4j_connector::execute_neo4j_query_captured(
            &profile, password.as_deref(), &cypher, capture,
        ).await;
    }
    connectors::neo4j_connector::execute_neo4j_query(&profile, password.as_deref(), &cypher).await
}

#[tauri::command]
async fn neo4j_expand_neighbors(
    profile: ConnectionProfile,
    password: Option<String>,
    node_id: String,
    cursor: Option<String>,
    limit: u32,
) -> Result<neo4j_model::Neo4jNeighborPage, AppRuntimeError> {
    connectors::neo4j_connector::expand_neo4j_neighbors(
        &profile, password.as_deref(), &node_id, cursor.as_deref(), limit,
    ).await
}

#[tauri::command]
async fn neo4j_list_labels(
    profile: domain::ConnectionProfile,
    password: Option<String>,
) -> Result<Vec<String>, AppRuntimeError> {
    connectors::neo4j_connector::list_neo4j_labels(&profile, password.as_deref()).await
}

#[tauri::command]
async fn neo4j_list_relationship_types(
    profile: domain::ConnectionProfile,
    password: Option<String>,
) -> Result<Vec<String>, AppRuntimeError> {
    connectors::neo4j_connector::list_neo4j_relationship_types(&profile, password.as_deref()).await
}

pub fn run() {
    transport::ensure_crypto_provider();
    tauri::Builder::default()
        .manage(session::SessionStore::default())
        .manage(export::CaptureStore::default())
        .manage(export::ExportJobs::default())
        .manage(csv_import::ImportJobs::default())
        .invoke_handler(tauri::generate_handler![
            app_version,
            classify_statement,
            get_capabilities_for_kind,
            list_connections,
            save_connection,
            delete_connection,
            select_file,
            select_directory,
            sqlite_execute_file_query,
            sqlite_list_tables,
            sqlite_list_views,
            sqlite_list_indexes,
            sqlite_get_table_schema,
            sqlite_get_table_page,
            sqlite_get_table_page_sorted,
            sqlite_get_total_rows,
            postgres_execute_query,
            configure_ssh_session,
            open_session,
            start_sql,
            poll_operation,
            read_page,
            stop_operation,
            close_session,
            start_captured_preview,
            captured_preview_status,
            captured_preview_page,
            release_capture,
            choose_export_destination,
            choose_csv_source,
            preview_csv,
            start_csv_import,
            poll_csv_import,
            stop_csv_import,
            release_csv_import,
            export_result,
            poll_export,
            cancel_export,
            release_export,
            session_transaction,
            tab_transaction,
            set_transaction_mode,
            finish_transaction,
            explain_read,
            apply_row_edits,
            query_library,
            record_executed_query,
            save_named_query,
            delete_named_query,
            list_catalog,
            catalog_completions,
            describe_catalog_object,
            browse_catalog_rows,
            embed_text_openai,
            search_lancedb,
            lancedb_list_datasets,
            lancedb_describe_vectors,
            lancedb_describe_dataset,
            lancedb_query_dataset,
            redis_execute_command,
            redis_scan_keys,
            redis_get_key,
            redis_edit_key,
            classify_cypher_statement,
            neo4j_execute_query,
            neo4j_expand_neighbors,
            neo4j_list_labels,
            neo4j_list_relationship_types
        ])
        .run(tauri::generate_context!())
        .expect("failed to run dbverse");
}
