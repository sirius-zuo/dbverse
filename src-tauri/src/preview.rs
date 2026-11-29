use std::sync::Arc;

use futures::TryStreamExt;
use serde::Deserialize;
use tokio_postgres::types::ToSql;

use crate::{
    catalog::{pg_preview_sql, sqlite_preview_sql, BrowseSpec},
    connectors::{
        lancedb::{arrow_value_to_result_value, lance_filter_sql, LanceFilter},
        postgres::{open_postgres, postgres_columns, postgres_row},
        relational::{self, Client as RemoteClient},
        sqlite::SqliteConnector,
    },
    domain::{ConnectionConfig, ConnectionProfile},
    operation::{Operation, OperationState},
    result_model::{ResultColumn, ValueType},
    sqlite_schema::{sqlite_sorted_preview_sql, FilterOp},
};

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum PreviewRequest {
    Catalog {
        request: BrowseSpec,
    },
    SqliteSorted {
        table: String,
        sort_column: Option<String>,
        sort_direction: Option<String>,
        filters: Vec<(String, String, String)>,
        global_search: Option<String>,
    },
    Lance {
        table: String,
        #[serde(default)]
        filters: Vec<LanceFilter>,
    },
}

type PreviewError = Box<dyn std::error::Error + Send + Sync>;

pub(crate) async fn collect_preview(
    profile: ConnectionProfile,
    password: Option<String>,
    request: PreviewRequest,
    operation: Arc<Operation>,
) {
    let outcome = match (&profile.config, request) {
        (ConnectionConfig::Sqlite { path }, request) => {
            let path = path.clone();
            let sqlite_operation = operation.clone();
            tokio::task::spawn_blocking(move || sqlite_preview(&path, request, &sqlite_operation))
                .await
                .map_err(|error| -> PreviewError { Box::new(error) })
                .and_then(|result| result)
        }
        (ConnectionConfig::Postgresql { .. }, PreviewRequest::Catalog { request }) => {
            postgres_preview(&profile, password.as_deref(), &request, &operation).await
        }
        (config, PreviewRequest::Catalog { request }) if relational::supported(config) => {
            async {
                let mut client = RemoteClient::open(&profile, password.as_deref()).await?;
                client.preview(&request, &operation).await?;
                Ok(())
            }.await
        }
        (ConnectionConfig::Lancedb { path }, PreviewRequest::Lance { table, filters }) => {
            lance_preview(path, &table, &filters, &operation).await
        }
        _ => Err("This database does not support that preview.".into()),
    };
    if operation.cancellation_requested() {
        operation.finish(OperationState::Cancelled, None, None);
    } else {
        match outcome {
            Ok(()) => operation.finish(OperationState::Completed, None, None),
            Err(error) => operation.finish(OperationState::Failed, None, Some(error.to_string())),
        }
    }
}

fn sqlite_preview(
    path: &str,
    request: PreviewRequest,
    operation: &Operation,
) -> Result<(), PreviewError> {
    let connection =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let (sql, parameters) = match request {
        PreviewRequest::Catalog { request } => sqlite_preview_sql(&connection, &request)?,
        PreviewRequest::SqliteSorted {
            table,
            sort_column,
            sort_direction,
            filters,
            global_search,
        } => {
            let filters = filters
                .into_iter()
                .filter_map(|(column, operation, value)| {
                    operation
                        .parse::<FilterOp>()
                        .ok()
                        .map(|operation| (column, operation, value))
                })
                .collect::<Vec<_>>();
            let (sql, parameters, _columns) = sqlite_sorted_preview_sql(
                &connection,
                &table,
                sort_column.as_deref(),
                sort_direction.as_deref(),
                &filters,
                global_search.as_deref(),
            )?;
            (sql, parameters)
        }
        _ => return Err("This database does not support that preview.".into()),
    };
    let mut statement = connection.prepare(&sql)?;
    let columns = statement.column_count();
    operation.publish(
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
    let mut rows = statement.query(rusqlite::params_from_iter(&parameters))?;
    while let Some(row) = rows.next()? {
        if operation.cancellation_requested() {
            break;
        }
        operation.append(&SqliteConnector::read_row(row, columns)?)?;
    }
    Ok(())
}

async fn postgres_preview(
    profile: &ConnectionProfile,
    password: Option<&str>,
    request: &BrowseSpec,
    operation: &Operation,
) -> Result<(), PreviewError> {
    let (client, _driver) = open_postgres(profile, password, None).await?;
    let (sql, values) = pg_preview_sql(&client, request).await?;
    let statement = client.prepare(&sql).await?;
    operation.publish(postgres_columns(&statement))?;
    let parameters: Vec<&(dyn ToSql + Sync)> = values.iter().map(|value| value as _).collect();
    let rows = client.query_raw(&statement, parameters).await?;
    tokio::pin!(rows);
    while let Some(row) = rows.as_mut().try_next().await? {
        if operation.cancellation_requested() {
            break;
        }
        operation.append(&postgres_row(&row))?;
    }
    Ok(())
}

async fn lance_preview(path: &str, table: &str, filters: &[LanceFilter], operation: &Operation) -> Result<(), PreviewError> {
    use lancedb::query::{ExecutableQuery, QueryBase};
    let db = lancedb::connect(path).execute().await?;
    let table = db.open_table(table).execute().await?;
    let schema = table.schema().await?;
    let mut query = table.query();
    if let Some(filter) = lance_filter_sql(&schema, filters)? {
        query = query.only_if(filter);
    }
    let mut rows = query.execute().await?;
    operation.publish(
        rows.schema()
            .fields()
            .iter()
            .map(|field| ResultColumn {
                name: field.name().to_owned(),
                value_type: ValueType::DatabaseSpecific,
                database_type: Some(field.data_type().to_string()),
            })
            .collect(),
    )?;
    while let Some(batch) = rows.try_next().await? {
        for index in 0..batch.num_rows() {
            if operation.cancellation_requested() {
                return Ok(());
            }
            let row = batch
                .columns()
                .iter()
                .map(|array| arrow_value_to_result_value(array.as_ref(), index))
                .collect::<Vec<_>>();
            operation.append(&row)?;
        }
    }
    Ok(())
}
