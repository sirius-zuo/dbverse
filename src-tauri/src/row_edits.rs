use std::collections::BTreeMap;

use rusqlite::{params_from_iter, types::Value as SqliteValue};
use serde::Deserialize;
use tokio_postgres::types::ToSql;

use crate::{
    catalog::{
        describe_pg_object, describe_sqlite_table, pg_qualified, quote_identifier, sql_filter_text,
        CatalogError, ColumnDetail, ObjectDetail, ObjectKind, ObjectRef,
    },
    connectors::{postgres::postgres_row, sqlite::SqliteConnector},
    result_model::Value,
};

pub(crate) type Fields = BTreeMap<String, Option<String>>;
type Snapshot = BTreeMap<String, Value>;

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum RowChange {
    Insert { values: Fields },
    Update { original: Snapshot, values: Fields },
    Delete { original: Snapshot },
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RowEditError {
    #[error("The selected object is not a writable base table.")]
    Ineligible,
    #[error("Update and delete require a declared primary or non-null unique key.")]
    NoIdentity,
    #[error("The row changed or no longer exists. Refresh the table before applying its edits.")]
    Conflict,
    #[error("The row contains values that cannot be compared reliably.")]
    UnsupportedSnapshot,
    #[error("Column {0} is not writable.")]
    Column(String),
    #[error("Column {column} requires {expected}.")]
    InvalidValue {
        column: String,
        expected: &'static str,
    },
    #[error("Enter at least one field to update.")]
    EmptyUpdate,
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("{}", .0.as_db_error().map(|err| err.message()).unwrap_or("PostgreSQL request failed"))]
    Postgres(#[from] tokio_postgres::Error),
}

#[derive(Clone, Copy)]
pub(crate) enum WriteDialect {
    Pg,
    Sqlite,
}

impl WriteDialect {
    fn placeholder(self, position: usize, column: &ColumnDetail) -> String {
        match self {
            Self::Pg => format!("${position}::text::{}", column.binding_type),
            Self::Sqlite => format!("?{position}"),
        }
    }
}

pub(crate) fn writable_column<'a>(
    detail: &'a ObjectDetail,
    name: &str,
) -> Result<&'a ColumnDetail, RowEditError> {
    detail
        .columns
        .iter()
        .find(|column| column.writable && column.name == name)
        .ok_or_else(|| RowEditError::Column(name.into()))
}

pub(crate) fn insert_sql(table: &str, columns: &[&ColumnDetail], dialect: WriteDialect) -> String {
    let insert = match dialect {
        WriteDialect::Pg => "INSERT",
        WriteDialect::Sqlite => "INSERT OR ABORT",
    };
    if columns.is_empty() {
        return format!("{insert} INTO {table} DEFAULT VALUES");
    }
    let names = columns
        .iter()
        .map(|column| quote_identifier(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = columns
        .iter()
        .enumerate()
        .map(|(index, column)| dialect.placeholder(index + 1, column))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{insert} INTO {table} ({names}) VALUES ({placeholders})")
}

pub(crate) fn pg_params(values: &[Option<String>]) -> Vec<&(dyn ToSql + Sync)> {
    values.iter().map(|value| value as _).collect()
}

pub(crate) fn sqlite_value(
    column: &ColumnDetail,
    value: Option<&str>,
) -> Result<SqliteValue, RowEditError> {
    let invalid = |expected| RowEditError::InvalidValue {
        column: column.name.clone(),
        expected,
    };
    let Some(text) = value else {
        return if column.nullable {
            Ok(SqliteValue::Null)
        } else {
            Err(invalid("a non-NULL value"))
        };
    };
    let kind = column.binding_type.to_ascii_uppercase();
    if kind.contains("INT") {
        return text
            .parse()
            .map(SqliteValue::Integer)
            .map_err(|_| invalid("a 64-bit integer"));
    }
    if kind.contains("CHAR") || kind.contains("CLOB") || kind.contains("TEXT") || kind.is_empty() {
        return Ok(SqliteValue::Text(text.into()));
    }
    if kind.contains("BLOB") {
        let hex = text
            .strip_prefix("\\x")
            .ok_or_else(|| invalid("hexadecimal bytes prefixed with \\x"))?;
        if !hex.is_ascii() || hex.len() % 2 != 0 {
            return Err(invalid("hexadecimal bytes prefixed with \\x"));
        }
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid("hexadecimal bytes prefixed with \\x"))?;
        return Ok(SqliteValue::Blob(bytes));
    }
    if kind.contains("REAL")
        || kind.contains("FLOA")
        || kind.contains("DOUB")
        || kind.contains("DEC")
        || kind.contains("NUMERIC")
    {
        if !kind.contains("REAL") && !kind.contains("FLOA") && !kind.contains("DOUB") {
            if let Ok(integer) = text.parse() {
                return Ok(SqliteValue::Integer(integer));
            }
        }
        return text
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(SqliteValue::Real)
            .ok_or_else(|| invalid("a finite number"));
    }
    if kind == "BOOLEAN" || kind == "BOOL" {
        return match text.to_ascii_lowercase().as_str() {
            "true" | "1" => Ok(SqliteValue::Integer(1)),
            "false" | "0" => Ok(SqliteValue::Integer(0)),
            _ => Err(invalid("true, false, 1 or 0")),
        };
    }
    Ok(SqliteValue::Text(text.into()))
}

fn sqlite_original(value: &Value) -> Result<SqliteValue, RowEditError> {
    Ok(match value {
        Value::Integer(value) => SqliteValue::Integer(*value),
        Value::IntegerText(value) => SqliteValue::Integer(
            value
                .parse()
                .map_err(|_| RowEditError::UnsupportedSnapshot)?,
        ),
        Value::Float(value) if value.is_finite() => SqliteValue::Real(*value),
        Value::Text(value) => SqliteValue::Text(value.clone()),
        Value::Binary(value) => SqliteValue::Blob(value.clone()),
        _ => return Err(RowEditError::UnsupportedSnapshot),
    })
}

fn editable(detail: &ObjectDetail) -> Result<(), RowEditError> {
    if detail.editable {
        Ok(())
    } else {
        Err(RowEditError::Ineligible)
    }
}

pub(crate) fn sqlite_target(object: &ObjectRef) -> Result<String, RowEditError> {
    if object.catalog != "main" || object.schema.is_some() || object.kind != ObjectKind::Table {
        return Err(RowEditError::Ineligible);
    }
    Ok(format!("main.{}", quote_identifier(&object.name)))
}

fn values<'a>(
    detail: &'a ObjectDetail,
    fields: &Fields,
) -> Result<Vec<&'a ColumnDetail>, RowEditError> {
    fields
        .keys()
        .map(|name| writable_column(detail, name))
        .collect()
}

fn snapshot_key<'a>(
    detail: &'a ObjectDetail,
    original: &'a Snapshot,
) -> Result<Vec<(&'a ColumnDetail, &'a Value)>, RowEditError> {
    if detail.identity_columns.is_empty() {
        return Err(RowEditError::NoIdentity);
    }
    if original.len() != detail.columns.len()
        || detail.columns.iter().any(|column| {
            original.get(&column.name).is_none_or(|value| {
                matches!(
                    value,
                    Value::Unsupported(_)
                        | Value::Undecodable(_)
                        | Value::DatabaseSpecific(_)
                        | Value::Vector(_)
                )
            })
        })
    {
        return Err(RowEditError::UnsupportedSnapshot);
    }
    detail
        .identity_columns
        .iter()
        .map(|name| {
            let column = detail
                .columns
                .iter()
                .find(|column| column.name == *name)
                .ok_or(RowEditError::NoIdentity)?;
            let value = original
                .get(name)
                .filter(|value| !matches!(value, Value::Null))
                .ok_or(RowEditError::NoIdentity)?;
            Ok((column, value))
        })
        .collect()
}

fn same_snapshot(detail: &ObjectDetail, original: &Snapshot, current: Vec<Value>) -> bool {
    current.len() == detail.columns.len()
        && detail
            .columns
            .iter()
            .zip(current)
            .all(|(column, value)| original.get(&column.name) == Some(&value))
}

fn checked(count: u64) -> Result<u64, RowEditError> {
    if count == 1 {
        Ok(1)
    } else {
        Err(RowEditError::Conflict)
    }
}

fn update_sql(table: &str, columns: &[&ColumnDetail], key: &str, dialect: WriteDialect) -> String {
    let update = match dialect {
        WriteDialect::Pg => "UPDATE",
        WriteDialect::Sqlite => "UPDATE OR ABORT",
    };
    let assignments = columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            format!(
                "{} = {}",
                quote_identifier(&column.name),
                dialect.placeholder(index + 1, column)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{update} {table} SET {assignments} WHERE {key}")
}

fn change_snapshot(change: RowChange) -> (Snapshot, Option<Fields>) {
    match change {
        RowChange::Update { original, values } => (original, Some(values)),
        RowChange::Delete { original } => (original, None),
        RowChange::Insert { .. } => unreachable!("inserts are handled separately"),
    }
}

pub(crate) fn apply_sqlite(
    conn: &rusqlite::Connection,
    object: &ObjectRef,
    changes: Vec<RowChange>,
) -> Result<u64, RowEditError> {
    let table = sqlite_target(object)?;
    let detail = describe_sqlite_table(conn, &object.name)?;
    editable(&detail)?;
    let mut applied = 0;
    for change in changes {
        if let RowChange::Insert { values: fields } = change {
            let columns = values(&detail, &fields)?;
            let parameters = columns
                .iter()
                .zip(fields.values())
                .map(|(column, value)| sqlite_value(column, value.as_deref()))
                .collect::<Result<Vec<_>, _>>()?;
            applied += checked(conn.execute(
                &insert_sql(&table, &columns, WriteDialect::Sqlite),
                params_from_iter(parameters),
            )? as u64)?;
            continue;
        }
        let (original, fields) = change_snapshot(change);
        let keys = snapshot_key(&detail, &original)?;
        let where_key = |start| {
            keys.iter()
                .enumerate()
                .map(|(index, (column, _))| {
                    format!(
                        "{} = ?{}",
                        quote_identifier(&column.name),
                        start + index + 1
                    )
                })
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        let mut parameters = keys
            .iter()
            .map(|(_, value)| sqlite_original(value))
            .collect::<Result<Vec<_>, _>>()?;
        let mut statement =
            conn.prepare(&format!("SELECT * FROM {table} WHERE {}", where_key(0)))?;
        let column_count = statement.column_count();
        let mut rows = statement.query(params_from_iter(parameters.iter()))?;
        let row = rows.next()?.ok_or(RowEditError::Conflict)?;
        if !same_snapshot(
            &detail,
            &original,
            SqliteConnector::read_row(row, column_count)?,
        ) || rows.next()?.is_some()
        {
            return Err(RowEditError::Conflict);
        }
        drop(rows);
        let sql = if let Some(fields) = fields {
            if fields.is_empty() {
                return Err(RowEditError::EmptyUpdate);
            }
            let columns = values(&detail, &fields)?;
            let input = columns
                .iter()
                .zip(fields.values())
                .map(|(column, value)| sqlite_value(column, value.as_deref()))
                .collect::<Result<Vec<_>, _>>()?;
            let sql = update_sql(
                &table,
                &columns,
                &where_key(input.len()),
                WriteDialect::Sqlite,
            );
            parameters.splice(..0, input);
            sql
        } else {
            format!("DELETE FROM {table} WHERE {}", where_key(0))
        };
        applied += checked(conn.execute(&sql, params_from_iter(parameters))? as u64)?;
    }
    Ok(applied)
}

pub(crate) async fn apply_pg(
    client: &tokio_postgres::Client,
    object: &ObjectRef,
    changes: Vec<RowChange>,
) -> Result<u64, RowEditError> {
    if object.kind != ObjectKind::Table {
        return Err(RowEditError::Ineligible);
    }
    let table = pg_qualified(object)?;
    client
        .batch_execute(&format!("LOCK TABLE {table} IN ROW EXCLUSIVE MODE"))
        .await?;
    let detail = describe_pg_object(client, object).await?;
    editable(&detail)?;
    let mut applied = 0;
    for change in changes {
        if let RowChange::Insert { values: fields } = change {
            let columns = values(&detail, &fields)?;
            let input = fields.into_values().collect::<Vec<_>>();
            applied += checked(
                client
                    .execute(
                        &insert_sql(&table, &columns, WriteDialect::Pg),
                        &pg_params(&input),
                    )
                    .await?,
            )?;
            continue;
        }
        let (original, fields) = change_snapshot(change);
        let keys = snapshot_key(&detail, &original)?;
        let where_key = |start| {
            keys.iter()
                .enumerate()
                .map(|(index, (column, _))| {
                    format!(
                        "{} = {}",
                        quote_identifier(&column.name),
                        WriteDialect::Pg.placeholder(start + index + 1, column)
                    )
                })
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        let mut parameters = keys
            .iter()
            .map(|(_, value)| sql_filter_text(value))
            .collect::<Result<Vec<_>, _>>()?;
        let row = client
            .query_opt(
                &format!("SELECT * FROM {table} WHERE {} FOR UPDATE", where_key(0)),
                &pg_params(&parameters),
            )
            .await?
            .ok_or(RowEditError::Conflict)?;
        if !same_snapshot(&detail, &original, postgres_row(&row)) {
            return Err(RowEditError::Conflict);
        }
        let sql = if let Some(fields) = fields {
            if fields.is_empty() {
                return Err(RowEditError::EmptyUpdate);
            }
            let columns = values(&detail, &fields)?;
            let sql = update_sql(
                &table,
                &columns,
                &where_key(columns.len()),
                WriteDialect::Pg,
            );
            parameters.splice(..0, fields.into_values());
            sql
        } else {
            format!("DELETE FROM {table} WHERE {}", where_key(0))
        };
        applied += checked(client.execute(&sql, &pg_params(&parameters)).await?)?;
    }
    Ok(applied)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::{ConnectionConfig, ConnectionProfile, DatabaseKind, PostgresSslMode},
        session::{SessionStore, TransactionAction, TransactionMode},
        test_support::required_env,
    };
    use uuid::Uuid;

    fn object(catalog: &str, schema: Option<&str>, name: &str) -> ObjectRef {
        ObjectRef {
            catalog: catalog.into(),
            schema: schema.map(str::to_owned),
            name: name.into(),
            kind: ObjectKind::Table,
            identity: None,
        }
    }

    #[tokio::test]
    async fn row_edit_atomicity_sqlite() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rows.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE t (a TEXT NOT NULL, b INT NOT NULL, v TEXT,
            generated TEXT GENERATED ALWAYS AS (b || a) STORED, PRIMARY KEY(a,b));
            CREATE TABLE log (value TEXT); CREATE TABLE keyless (v TEXT);
            CREATE TABLE alternative (id TEXT NOT NULL UNIQUE, v TEXT);
            CREATE VIEW v AS SELECT * FROM t;
            INSERT INTO t (a,b,v) VALUES ('x',1,NULL), ('x',2,'old');",
        )
        .unwrap();
        let profile = ConnectionProfile {
            id: Uuid::new_v4(),
            display_name: "fixture".into(),
            kind: DatabaseKind::Sqlite,
            config: ConnectionConfig::Sqlite {
                path: path.to_string_lossy().into(),
            },
            secret_refs: vec![],
            last_used_at: None,
            ssh: None,
        };
        let store = SessionStore::default();
        let session = store.open(&profile, Uuid::new_v4(), None).await.unwrap();
        let table = object("main", None, "t");
        let first = || {
            BTreeMap::from([
                ("a".into(), Value::Text("x".into())),
                ("b".into(), Value::Integer(1)),
                ("v".into(), Value::Null),
                ("generated".into(), Value::Text("1x".into())),
            ])
        };
        let second = BTreeMap::from([
            ("a".into(), Value::Text("x".into())),
            ("b".into(), Value::Integer(2)),
            ("v".into(), Value::Text("old".into())),
            ("generated".into(), Value::Text("2x".into())),
        ]);
        let insert = || RowChange::Insert {
            values: BTreeMap::from([
                ("a".into(), Some("x".into())),
                ("b".into(), Some("3".into())),
            ]),
        };
        let update = RowChange::Update {
            original: first(),
            values: BTreeMap::from([("v".into(), Some("new".into()))]),
        };
        assert_eq!(
            store
                .apply_edits(
                    session,
                    table.clone(),
                    vec![insert(), update, RowChange::Delete { original: second }]
                )
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM t WHERE (b=1 AND v='new') OR (b=3 AND v IS NULL)",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
        assert!(!describe_sqlite_table(&conn, "t").unwrap().columns[3].writable);
        assert_eq!(
            describe_sqlite_table(&conn, "alternative")
                .unwrap()
                .identity_columns,
            ["id"]
        );
        assert!(describe_sqlite_table(&conn, "keyless")
            .unwrap()
            .identity_columns
            .is_empty());
        assert!(store
            .apply_edits(session, object("main", None, "v"), vec![insert()])
            .await
            .is_err());
        conn.execute("UPDATE t SET v='external' WHERE b=1", [])
            .unwrap();
        store
            .set_mode(session, TransactionMode::Manual)
            .await
            .unwrap();
        let pending = store
            .start(session, "INSERT INTO log VALUES ('keep')".into())
            .unwrap();
        wait_for_done(&store, session, pending).await;
        let fresh_insert = RowChange::Insert {
            values: BTreeMap::from([
                ("a".into(), Some("x".into())),
                ("b".into(), Some("4".into())),
            ]),
        };
        assert!(store
            .apply_edits(
                session,
                table,
                vec![fresh_insert, RowChange::Delete { original: first() }]
            )
            .await
            .is_err());
        store
            .finish_transaction(session, TransactionAction::Commit)
            .await
            .unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM log", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM t WHERE b=4", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL TLS fixture"]
    async fn row_edit_atomicity_pg() {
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
        let (other, _driver) = crate::connectors::postgres::open_postgres(&profile, password, None)
            .await
            .unwrap();
        let schema = format!("t_{}", Uuid::new_v4().simple());
        other.batch_execute(&format!("CREATE SCHEMA {schema};
            CREATE TABLE {schema}.t (a TEXT NOT NULL, id BIGINT GENERATED ALWAYS AS IDENTITY, n NUMERIC(38,4),
                PRIMARY KEY (a,id));
            CREATE TABLE {schema}.side (v TEXT);
            CREATE TABLE {schema}.unique_key (x TEXT NOT NULL UNIQUE, v TEXT);
            CREATE VIEW {schema}.v AS SELECT * FROM {schema}.t;
            INSERT INTO {schema}.t (a,n) VALUES ('α',NULL), ('β',NULL);")).await.unwrap();
        let store = SessionStore::default();
        let session = store
            .open(&profile, Uuid::new_v4(), password)
            .await
            .unwrap();
        let catalog = config.get_dbname().unwrap();
        let table = object(catalog, Some(&schema), "t");
        let original = |name: &str, id| {
            BTreeMap::from([
                ("a".into(), Value::Text(name.into())),
                ("id".into(), Value::Integer(id)),
                ("n".into(), Value::Null),
            ])
        };
        let new = RowChange::Insert {
            values: BTreeMap::from([
                ("a".into(), Some("γ".into())),
                (
                    "n".into(),
                    Some("12345678901234567890123456789.1234".into()),
                ),
            ]),
        };
        let change = RowChange::Update {
            original: original("α", 1),
            values: BTreeMap::from([("a".into(), Some("α".into()))]),
        };
        assert_eq!(
            store
                .apply_edits(
                    session,
                    table.clone(),
                    vec![
                        new,
                        change,
                        RowChange::Delete {
                            original: original("β", 2)
                        }
                    ]
                )
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            other
                .query_one(&format!("SELECT n::text FROM {schema}.t WHERE a='γ'"), &[])
                .await
                .unwrap()
                .get::<_, String>(0),
            "12345678901234567890123456789.1234"
        );
        let detail = describe_pg_object(&other, &table).await.unwrap();
        assert_eq!(detail.identity_columns, ["a", "id"]);
        assert!(!detail.columns[1].writable);
        assert_eq!(
            describe_pg_object(&other, &object(catalog, Some(&schema), "unique_key"))
                .await
                .unwrap()
                .identity_columns,
            ["x"]
        );
        assert!(store
            .apply_edits(
                session,
                object(catalog, Some(&schema), "v"),
                vec![RowChange::Delete {
                    original: original("α", 1)
                }]
            )
            .await
            .is_err());

        other
            .execute(&format!("UPDATE {schema}.t SET n=10 WHERE a='α'"), &[])
            .await
            .unwrap();
        store
            .set_mode(session, TransactionMode::Manual)
            .await
            .unwrap();
        let pending = store
            .start(
                session,
                format!("INSERT INTO {schema}.side VALUES ('keep')"),
            )
            .unwrap();
        wait_for_done(&store, session, pending).await;
        let insert = RowChange::Insert {
            values: BTreeMap::from([("a".into(), Some("rollback".into()))]),
        };
        let stale = RowChange::Delete {
            original: original("α", 1),
        };
        assert!(matches!(
            store.apply_edits(session, table, vec![insert, stale]).await,
            Err(crate::session::SessionError::RowEdit(
                RowEditError::Conflict
            ))
        ));
        store
            .finish_transaction(session, TransactionAction::Commit)
            .await
            .unwrap();
        assert_eq!(
            other
                .query_one(&format!("SELECT count(*) FROM {schema}.side"), &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            1
        );
        assert_eq!(
            other
                .query_one(
                    &format!("SELECT count(*) FROM {schema}.t WHERE a='rollback'"),
                    &[]
                )
                .await
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        other
            .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
            .await
            .unwrap();
    }

    async fn wait_for_done(store: &SessionStore, session: Uuid, job: Uuid) {
        for _ in 0..300 {
            let result = store.poll(session, job).unwrap();
            match result.state {
                crate::operation::OperationState::Completed => return,
                crate::operation::OperationState::Running => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await
                }
                state => panic!("unexpected state {state:?}"),
            }
        }
        panic!("SQL fixture did not complete");
    }
}
