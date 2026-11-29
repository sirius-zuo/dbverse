use mysql_async::{prelude::Queryable, Conn, Opts, OptsBuilder, Row, Value as MyValue};

use super::relational::RemoteError;
use crate::{
    catalog::{
        BrowseSpec, ColumnDetail, CompletionTable, ForeignKey, ObjectDefinition, ObjectDetail,
        ObjectKind, ObjectRef,
    },
    domain::{ConnectionConfig, ConnectionProfile},
    operation::Operation,
    result_model::{ResultColumn, Value, ValueType},
    row_edits::RowChange,
    session::TransactionPhase,
    transport::{forward_route, ssh_route, RouteLease},
};

fn fail(error: impl std::fmt::Display) -> RemoteError {
    RemoteError::Failed(error.to_string())
}
fn is_query_interrupted(error: &mysql_async::Error) -> bool {
    matches!(error, mysql_async::Error::Server(server) if server.code == 1317)
}

fn view_definition(rows: mysql_async::Result<Vec<Row>>) -> Result<Option<String>, RemoteError> {
    match rows {
        Ok(rows) => Ok(rows.first().and_then(|row| row.get(1))),
        // SELECT permits browsing a view without granting access to its definition.
        Err(mysql_async::Error::Server(error)) if error.code == 1142 => Ok(None),
        Err(error) => Err(fail(error)),
    }
}
fn qi(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}
fn target(object: &ObjectRef) -> Result<String, RemoteError> {
    if object.kind != ObjectKind::Table && object.kind != ObjectKind::View {
        return Err(RemoteError::Failed("Select a table or view.".into()));
    }
    Ok(format!(
        "{}.{}",
        qi(object.schema.as_deref().unwrap_or(&object.catalog)),
        qi(&object.name)
    ))
}
fn db_value(value: &MyValue) -> Value {
    match value {
        MyValue::NULL => Value::Null,
        MyValue::Int(v) => Value::integer(*v),
        MyValue::UInt(v) => {
            if *v <= i64::MAX as u64 {
                Value::integer(*v as i64)
            } else {
                Value::IntegerText(v.to_string())
            }
        }
        MyValue::Float(v) => Value::Float(*v as f64),
        MyValue::Double(v) => Value::Float(*v),
        MyValue::Bytes(v) => match std::str::from_utf8(v) {
            Ok(s) => Value::Text(s.into()),
            Err(_) => Value::Binary(v.clone()),
        },
        MyValue::Date(y, m, d, h, mi, s, us) => Value::DateTime(format!(
            "{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02}.{us:06}"
        )),
        MyValue::Time(neg, days, h, m, s, us) => Value::DateTime(format!(
            "{}{days} {h:02}:{m:02}:{s:02}.{us:06}",
            if *neg { "-" } else { "" }
        )),
    }
}
fn db_cell(value: &MyValue, column: &mysql_async::Column) -> Value {
    let MyValue::Bytes(bytes) = value else {
        return db_value(value);
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Value::Binary(bytes.clone());
    };
    match format!("{:?}", column.column_type()).as_str() {
        "MYSQL_TYPE_DECIMAL" | "MYSQL_TYPE_NEWDECIMAL" => Value::Decimal(text.to_owned()),
        "MYSQL_TYPE_TINY"
        | "MYSQL_TYPE_SHORT"
        | "MYSQL_TYPE_LONG"
        | "MYSQL_TYPE_LONGLONG"
        | "MYSQL_TYPE_INT24"
        | "MYSQL_TYPE_YEAR" => text
            .parse::<i64>()
            .map(Value::integer)
            .unwrap_or_else(|_| Value::Undecodable("integer".into())),
        "MYSQL_TYPE_FLOAT" | "MYSQL_TYPE_DOUBLE" => text
            .parse::<f64>()
            .map(Value::Float)
            .unwrap_or_else(|_| Value::Undecodable("float".into())),
        "MYSQL_TYPE_DATE" | "MYSQL_TYPE_DATETIME" | "MYSQL_TYPE_TIMESTAMP" | "MYSQL_TYPE_TIME" => {
            Value::DateTime(text.to_owned())
        }
        "MYSQL_TYPE_JSON" => serde_json::from_str(text)
            .map(Value::Json)
            .unwrap_or_else(|_| Value::Undecodable("json".into())),
        _ if column.character_set() == 63 => Value::Binary(bytes.clone()),
        _ => Value::Text(text.to_owned()),
    }
}
fn columns(cols: &[mysql_async::Column]) -> Vec<ResultColumn> {
    cols.iter()
        .map(|c| {
            let ty = format!("{:?}", c.column_type());
            let value_type = match ty.as_str() {
                "MYSQL_TYPE_TINY"
                | "MYSQL_TYPE_SHORT"
                | "MYSQL_TYPE_LONG"
                | "MYSQL_TYPE_LONGLONG"
                | "MYSQL_TYPE_INT24" => ValueType::Integer,
                "MYSQL_TYPE_FLOAT" | "MYSQL_TYPE_DOUBLE" => ValueType::Float,
                "MYSQL_TYPE_DECIMAL" | "MYSQL_TYPE_NEWDECIMAL" => ValueType::Decimal,
                "MYSQL_TYPE_DATE"
                | "MYSQL_TYPE_DATETIME"
                | "MYSQL_TYPE_TIMESTAMP"
                | "MYSQL_TYPE_TIME"
                | "MYSQL_TYPE_YEAR" => ValueType::DateTime,
                "MYSQL_TYPE_BLOB"
                | "MYSQL_TYPE_TINY_BLOB"
                | "MYSQL_TYPE_MEDIUM_BLOB"
                | "MYSQL_TYPE_LONG_BLOB" => ValueType::Binary,
                _ => ValueType::Text,
            };
            ResultColumn {
                name: c.name_str().into_owned(),
                value_type,
                database_type: Some(ty),
            }
        })
        .collect()
}
fn mysql_param(value: &Option<String>) -> MyValue {
    value
        .as_ref()
        .map(|s| MyValue::Bytes(s.as_bytes().to_vec()))
        .unwrap_or(MyValue::NULL)
}

pub(crate) struct Client {
    conn: Conn,
    control_opts: Opts,
    _route: Option<RouteLease>,
}

pub(crate) async fn open(
    profile: &ConnectionProfile,
    password: Option<&str>,
) -> Result<Client, RemoteError> {
    crate::transport::ensure_crypto_provider();
    let (host, port, database, username, tls) = match &profile.config {
        ConnectionConfig::Mysql {
            host,
            port,
            database,
            username,
            tls,
        } => (host, *port, database, username, tls),
        ConnectionConfig::Mariadb {
            host,
            port,
            database,
            username,
            tls,
        } => (host, *port, database, username, tls),
        _ => {
            return Err(RemoteError::Failed(
                "Invalid MySQL or MariaDB profile.".into(),
            ))
        }
    };
    let route = match ssh_route(profile).await.map_err(fail)? {
        Some(route) => Some(forward_route(route, host, port, None).await.map_err(fail)?),
        None => None,
    };
    let dial_host = route
        .as_ref()
        .map_or(host.as_str(), |r| r.endpoint.hostname.as_str());
    let dial_port = route.as_ref().map_or(port, |r| r.endpoint.port);
    let mut builder = OptsBuilder::default()
        .ip_or_hostname(dial_host)
        .tcp_port(dial_port)
        .prefer_socket(false)
        .client_found_rows(true)
        .db_name(Some(database))
        .user(Some(username));
    if let Some(password) = password {
        builder = builder.pass(Some(password));
    }
    if let Some(tls) = tls {
        let mut ssl =
            mysql_async::SslOpts::default().with_danger_tls_hostname_override(Some(host.clone()));
        if let Some(ca) = &tls.root_certificate {
            ssl = ssl.with_root_certs(vec![std::path::PathBuf::from(ca).into()]);
        }
        builder = builder.ssl_opts(Some(ssl));
    }
    let opts = Opts::from(builder);
    let conn = Conn::new(opts.clone()).await.map_err(fail)?;
    Ok(Client {
        conn,
        control_opts: opts,
        _route: route,
    })
}

async fn stop_query(options: Opts, connection_id: u32, operation: &Operation) {
    let request = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut control = Conn::new(options).await?;
        control
            .query_drop(format!("KILL QUERY {connection_id}"))
            .await
    })
    .await;
    let message = match request {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error.to_string()),
        Err(_) => Some("The Stop request timed out.".into()),
    };
    operation.stop_sent(message);
}

fn query_error(error: mysql_async::Error) -> RemoteError {
    if is_query_interrupted(&error) {
        RemoteError::Cancelled
    } else if error.is_fatal() {
        RemoteError::Unknown(error.to_string())
    } else {
        fail(error)
    }
}
impl Client {
    pub(crate) async fn command(&mut self, sql: &str) -> Result<(), RemoteError> {
        let result = self.conn.query_iter(sql).await.map_err(query_error)?;
        result.drop_result().await.map_err(query_error)
    }
    pub(crate) async fn transaction_phase(&mut self) -> Result<TransactionPhase, RemoteError> {
        let point = format!("dbverse_probe_{}", uuid::Uuid::new_v4().simple());
        self.conn
            .query_drop(format!("SAVEPOINT {point}"))
            .await
            .map_err(fail)?;
        match self
            .conn
            .query_drop(format!("RELEASE SAVEPOINT {point}"))
            .await
        {
            Ok(()) => Ok(TransactionPhase::Pending),
            Err(mysql_async::Error::Server(error)) if error.code == 1305 => {
                Ok(TransactionPhase::Idle)
            }
            Err(error) => Err(fail(error)),
        }
    }
    pub(crate) async fn run(
        &mut self,
        sql: &str,
        operation: &Operation,
    ) -> Result<Option<u64>, RemoteError> {
        if operation.cancellation_requested() {
            return Err(RemoteError::Cancelled);
        }
        let connection_id = self.conn.id();
        let control_opts = self.control_opts.clone();
        let query = self.conn.query_iter(sql);
        tokio::pin!(query);
        let mut sent_stop = false;
        let mut result = tokio::select! {
            response = &mut query => response.map_err(query_error)?,
            _ = operation.wait_for_stop() => {
                stop_query(control_opts.clone(), connection_id, operation).await;
                sent_stop = true;
                query.await.map_err(query_error)?
            }
        };
        let cols = result.columns_ref().to_vec();
        let has_rows = !cols.is_empty();
        operation.publish(columns(&cols))?;
        loop {
            tokio::select! {
                response = result.next() => {
                    let Some(row) = response.map_err(query_error)? else { break; };
                    let values = row.unwrap_raw().into_iter().zip(&cols).map(|(value, column)|
                        value.as_ref().map(|value| db_cell(value, column)).unwrap_or(Value::Null)
                    ).collect::<Vec<_>>();
                    operation.append(&values)?;
                },
                _ = operation.wait_for_stop(), if !sent_stop => {
                    stop_query(control_opts.clone(), connection_id, operation).await;
                    sent_stop = true;
                },
            }
        }
        let affected = result.affected_rows();
        result.drop_result().await.map_err(query_error)?;
        Ok((!has_rows).then_some(affected))
    }
    pub(crate) async fn list_objects(&mut self) -> Result<Vec<ObjectRef>, RemoteError> {
        let schemas: Vec<Row> = self.conn.query("SELECT SCHEMA_NAME FROM information_schema.schemata WHERE SCHEMA_NAME NOT IN ('information_schema','mysql','performance_schema','sys') ORDER BY SCHEMA_NAME").await.map_err(fail)?;
        let rows: Vec<Row> = self.conn.exec("SELECT TABLE_SCHEMA,TABLE_NAME,TABLE_TYPE FROM information_schema.tables WHERE TABLE_SCHEMA NOT IN ('information_schema','mysql','performance_schema','sys') ORDER BY TABLE_SCHEMA,TABLE_NAME", ()).await.map_err(fail)?;
        let mut objects: Vec<ObjectRef> = schemas
            .into_iter()
            .map(|r| {
                let schema: String = r.get(0).unwrap_or_default();
                ObjectRef {
                    catalog: schema.clone(),
                    schema: Some(schema.clone()),
                    name: schema,
                    kind: ObjectKind::Schema,
                    identity: None,
                }
            })
            .collect();
        objects.extend(
            rows.into_iter()
                .map(|r| {
                    let schema: String = r.get(0).unwrap_or_default();
                    let name: String = r.get(1).unwrap_or_default();
                    let kind: String = r.get(2).unwrap_or_default();
                    ObjectRef {
                        catalog: schema.clone(),
                        schema: Some(schema),
                        name,
                        kind: if kind == "VIEW" {
                            ObjectKind::View
                        } else {
                            ObjectKind::Table
                        },
                        identity: None,
                    }
                })
                .collect::<Vec<_>>(),
        );
        Ok(objects)
    }
    pub(crate) async fn completions(&mut self) -> Result<Vec<CompletionTable>, RemoteError> {
        let rows: Vec<Row> = self.conn.query("SELECT TABLE_SCHEMA,TABLE_NAME,COLUMN_NAME FROM information_schema.columns WHERE TABLE_SCHEMA NOT IN ('information_schema','mysql','performance_schema','sys') ORDER BY TABLE_SCHEMA,TABLE_NAME,ORDINAL_POSITION").await.map_err(fail)?;
        let mut result: Vec<CompletionTable> = Vec::new();
        for row in rows {
            let schema: String = row.get(0).unwrap_or_default();
            let name: String = row.get(1).unwrap_or_default();
            let column: String = row.get(2).unwrap_or_default();
            if result
                .last()
                .is_none_or(|t| t.schema.as_deref() != Some(&schema) || t.name != name)
            {
                result.push(CompletionTable {
                    schema: Some(schema),
                    name,
                    columns: Vec::new(),
                });
            }
            result.last_mut().unwrap().columns.push(column);
        }
        Ok(result)
    }
    pub(crate) async fn describe(
        &mut self,
        object: &ObjectRef,
    ) -> Result<ObjectDetail, RemoteError> {
        let schema = object.schema.as_deref().unwrap_or(&object.catalog);
        let rows: Vec<Row> = self.conn.exec("SELECT c.COLUMN_NAME,c.COLUMN_TYPE,c.IS_NULLABLE,c.COLUMN_DEFAULT,c.EXTRA,c.GENERATION_EXPRESSION,c.ORDINAL_POSITION,c.COLUMN_KEY,(SELECT k.ORDINAL_POSITION FROM information_schema.key_column_usage k WHERE k.TABLE_SCHEMA=c.TABLE_SCHEMA AND k.TABLE_NAME=c.TABLE_NAME AND k.COLUMN_NAME=c.COLUMN_NAME AND k.CONSTRAINT_NAME='PRIMARY') FROM information_schema.columns c WHERE c.TABLE_SCHEMA=? AND c.TABLE_NAME=? ORDER BY c.ORDINAL_POSITION", (schema, &object.name)).await.map_err(fail)?;
        let columns: Vec<ColumnDetail> = rows
            .into_iter()
            .map(|r| {
                let name: String = r.get(0).unwrap_or_default();
                let database_type: String = r.get(1).unwrap_or_default();
                let nullable: String = r.get(2).unwrap_or_default();
                let default_expression = r.get::<Option<String>, _>(3).flatten();
                let extra: String = r.get(4).unwrap_or_default();
                let generation_expression = r.get::<Option<String>, _>(5).flatten();
                let generated = extra.contains("auto_increment")
                    || extra.contains("VIRTUAL GENERATED")
                    || extra.contains("STORED GENERATED")
                    || generation_expression.is_some_and(|expression| !expression.is_empty());
                let primary_position = r.get::<Option<i64>, _>(8).flatten();
                ColumnDetail {
                    name,
                    database_type,
                    nullable: nullable == "YES",
                    default_expression,
                    primary_key_position: primary_position,
                    writable: !generated,
                    generated,
                    binding_type: String::new(),
                }
            })
            .collect();
        let ddl = if object.kind == ObjectKind::Table {
            let rows: Vec<Row> = self
                .conn
                .exec(format!("SHOW CREATE TABLE {}", target(object)?), ())
                .await
                .map_err(fail)?;
            rows.first().and_then(|r| r.get::<String, _>(1))
        } else {
            view_definition(
                self.conn
                    .exec(format!("SHOW CREATE VIEW {}", target(object)?), ())
                    .await,
            )?
        };
        let idx:Vec<Row>=self.conn.exec("SELECT INDEX_NAME, GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX) FROM information_schema.statistics WHERE TABLE_SCHEMA=? AND TABLE_NAME=? AND INDEX_NAME<>'PRIMARY' GROUP BY INDEX_NAME ORDER BY INDEX_NAME",(schema,&object.name)).await.map_err(fail)?;
        let indexes = idx
            .into_iter()
            .map(|r| ObjectDefinition {
                name: r.get(0).unwrap_or_default(),
                ddl: format!(
                    "INDEX {} ({})",
                    r.get::<String, _>(0).unwrap_or_default(),
                    r.get::<String, _>(1).unwrap_or_default()
                ),
            })
            .collect();
        let fk_rows:Vec<Row>=self.conn.exec("SELECT k.CONSTRAINT_NAME,k.COLUMN_NAME,k.REFERENCED_TABLE_SCHEMA,k.REFERENCED_TABLE_NAME,k.REFERENCED_COLUMN_NAME FROM information_schema.key_column_usage k WHERE k.TABLE_SCHEMA=? AND k.TABLE_NAME=? AND k.REFERENCED_TABLE_NAME IS NOT NULL ORDER BY k.CONSTRAINT_NAME,k.ORDINAL_POSITION",(schema,&object.name)).await.map_err(fail)?;
        let mut foreign_keys: Vec<ForeignKey> = Vec::new();
        for r in fk_rows {
            let name: String = r.get(0).unwrap_or_default();
            let col: String = r.get(1).unwrap_or_default();
            let ts: String = r.get(2).unwrap_or_default();
            let tn: String = r.get(3).unwrap_or_default();
            let tc: String = r.get(4).unwrap_or_default();
            if foreign_keys.last().is_none_or(|f| f.name != name) {
                foreign_keys.push(ForeignKey {
                    name: name.clone(),
                    columns: Vec::new(),
                    target: ObjectRef {
                        catalog: ts.clone(),
                        schema: Some(ts),
                        name: tn,
                        kind: ObjectKind::Table,
                        identity: None,
                    },
                    target_columns: Vec::new(),
                });
            }
            let f = foreign_keys.last_mut().unwrap();
            f.columns.push(col);
            f.target_columns.push(tc);
        }
        Ok(ObjectDetail {
            ddl,
            editable: object.kind == ObjectKind::Table,
            identity_columns: columns
                .iter()
                .filter(|c| c.primary_key_position.is_some())
                .map(|c| c.name.clone())
                .collect(),
            columns,
            indexes,
            triggers: Vec::new(),
            foreign_keys,
        })
    }
    pub(crate) async fn preview(
        &mut self,
        spec: &BrowseSpec,
        operation: &Operation,
    ) -> Result<(), RemoteError> {
        let table = target(&spec.object)?;
        let detail = self.describe(&spec.object).await?;
        let mut sql = format!("SELECT * FROM {table}");
        let mut params: Vec<MyValue> = Vec::new();
        if !spec.filters.is_empty() {
            let mut clauses = Vec::new();
            for f in &spec.filters {
                if !detail.columns.iter().any(|c| c.name == f.column) {
                    return Err(RemoteError::Failed("Unknown filter column.".into()));
                }
                clauses.push(format!("{} <=> ?", qi(&f.column)));
                params.push(match &f.value {
                    Value::Null => MyValue::NULL,
                    Value::Text(v)
                    | Value::Decimal(v)
                    | Value::IntegerText(v)
                    | Value::DateTime(v) => MyValue::Bytes(v.as_bytes().to_vec()),
                    Value::Integer(v) => MyValue::Int(*v),
                    Value::Boolean(v) => MyValue::Int(i64::from(*v)),
                    Value::Float(v) => MyValue::Double(*v),
                    other => MyValue::Bytes(format!("{other:?}").into_bytes()),
                });
            }
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        let mut keys = Vec::new();
        for s in &spec.sort {
            if !detail.columns.iter().any(|c| c.name == s.column) {
                return Err(RemoteError::Failed("Unknown sort column.".into()));
            }
            keys.push(format!(
                "{} {}",
                qi(&s.column),
                if s.descending { "DESC" } else { "ASC" }
            ));
        }
        keys.extend(
            detail
                .identity_columns
                .iter()
                .filter(|key| !spec.sort.iter().any(|sort| &sort.column == *key))
                .map(|key| qi(key)),
        );
        if !keys.is_empty() {
            sql.push_str(" ORDER BY ");
            sql.push_str(&keys.join(", "));
        }
        let connection_id = self.conn.id();
        let control_opts = self.control_opts.clone();
        let query = self.conn.exec_iter(sql, params);
        tokio::pin!(query);
        let mut result = tokio::select! {
            response = &mut query => response.map_err(fail)?,
            _ = operation.wait_for_stop() => {
                let mut control = Conn::new(control_opts.clone()).await.map_err(fail)?;
                control.query_drop(format!("KILL QUERY {connection_id}")).await.map_err(fail)?;
                match query.await {
                    Err(error) if is_query_interrupted(&error) => { operation.stop_sent(None); return Err(RemoteError::Cancelled); }
                    Err(error) => return Err(fail(error)),
                    Ok(result) => match result.drop_result().await {
                        Ok(()) => { operation.stop_sent(None); return Err(RemoteError::Cancelled); }
                        Err(error) if is_query_interrupted(&error) => { operation.stop_sent(None); return Err(RemoteError::Cancelled); }
                        Err(error) => return Err(fail(error)),
                    }
                }
            }
        };
        let meta = columns(result.columns_ref());
        operation.publish(meta).map_err(RemoteError::from)?;
        loop {
            tokio::select! { row=result.next()=>match row {Ok(Some(r))=>{let cols=result.columns_ref().to_vec();let values:Vec<Value>=r.unwrap_raw().into_iter().enumerate().map(|(i,v)|v.as_ref().map(|value|db_cell(value,&cols[i])).unwrap_or(Value::Null)).collect();operation.append(&values).map_err(RemoteError::from)?},Ok(None)=>break,Err(error) if is_query_interrupted(&error)=>{operation.stop_sent(None);return Err(RemoteError::Cancelled)},Err(error)=>return Err(fail(error))}, _=operation.wait_for_stop()=>{if let Ok(mut control)=Conn::new(control_opts.clone()).await {let _=control.query_drop(format!("KILL QUERY {connection_id}")).await;} match result.drop_result().await {Ok(())=>{},Err(error) if is_query_interrupted(&error)=>{},Err(error)=>return Err(fail(error))}; operation.stop_sent(None); return Err(RemoteError::Cancelled);} }
        }
        result.drop_result().await.map_err(fail)
    }
    pub(crate) async fn lock_import_target(
        &mut self,
        object: &ObjectRef,
    ) -> Result<(), RemoteError> {
        let result = self
            .conn
            .query_iter(format!("SELECT 1 FROM {} LIMIT 0", target(object)?))
            .await
            .map_err(fail)?;
        result.drop_result().await.map_err(fail)
    }
    pub(crate) async fn edit_rows(
        &mut self,
        object: &ObjectRef,
        changes: Vec<RowChange>,
    ) -> Result<u64, RemoteError> {
        self.lock_import_target(object).await?;
        let engine:Option<String>=self.conn.exec_first("SELECT ENGINE FROM information_schema.tables WHERE TABLE_SCHEMA=? AND TABLE_NAME=?",(object.schema.as_deref().unwrap_or(&object.catalog),&object.name)).await.map_err(fail)?;
        if engine
            .as_deref()
            .is_none_or(|e| !e.eq_ignore_ascii_case("InnoDB"))
        {
            return Err(RemoteError::Failed(
                "Atomic row edits require an InnoDB table.".into(),
            ));
        }
        let detail = self.describe(object).await?;
        let table = target(object)?;
        let mut total = 0;
        for change in changes {
            match change {
                RowChange::Insert { values } => {
                    let (names, params): (Vec<_>, Vec<_>) =
                        values.iter().map(|(n, v)| (qi(n), mysql_param(v))).unzip();
                    let sql = if names.is_empty() {
                        format!("INSERT INTO {table} () VALUES ()")
                    } else {
                        format!(
                            "INSERT INTO {table} ({}) VALUES ({})",
                            names.join(","),
                            vec!["?"; names.len()].join(",")
                        )
                    };
                    self.conn.exec_drop(sql, params).await.map_err(fail)?;
                    total += self.conn.affected_rows();
                }
                RowChange::Update { original, values } => {
                    if values.is_empty() {
                        return Err(RemoteError::Failed(
                            "Enter at least one field to update.".into(),
                        ));
                    }
                    let (set, mut params): (Vec<_>, Vec<_>) = values
                        .iter()
                        .map(|(n, v)| (format!("{}=?", qi(n)), mysql_param(v)))
                        .unzip();
                    let keys: Vec<_> = detail
                        .columns
                        .iter()
                        .filter(|c| c.primary_key_position.is_some())
                        .collect();
                    if keys.is_empty() {
                        return Err(RemoteError::Failed("Update requires a primary key.".into()));
                    }
                    if values.keys().any(|name| {
                        !detail
                            .columns
                            .iter()
                            .any(|column| column.writable && column.name == *name)
                    }) {
                        return Err(RemoteError::Failed(
                            "An edited column is no longer writable.".into(),
                        ));
                    }
                    let (snapshot_where, snapshot_params) = snapshot_predicate(&original, &detail)?;
                    let exists: Option<u8> = self
                        .conn
                        .exec_first(
                            format!("SELECT 1 FROM {table} WHERE {snapshot_where} FOR UPDATE"),
                            snapshot_params,
                        )
                        .await
                        .map_err(fail)?;
                    if exists.is_none() {
                        return Err(RemoteError::Conflict);
                    }
                    let mut where_sql = Vec::new();
                    for k in keys {
                        let Some(v) = original.get(&k.name) else {
                            return Err(RemoteError::Conflict);
                        };
                        where_sql.push(if matches!(v, Value::Null) {
                            format!("{} IS NULL", qi(&k.name))
                        } else {
                            params.push(mysql_value(v));
                            format!("{} <=> ?", qi(&k.name))
                        });
                    }
                    let sql = format!(
                        "UPDATE {table} SET {} WHERE {}",
                        set.join(","),
                        where_sql.join(" AND ")
                    );
                    self.conn.exec_drop(sql, params).await.map_err(fail)?;
                    let affected = self.conn.affected_rows();
                    if affected == 0 {
                        return Err(RemoteError::Conflict);
                    }
                    total += affected;
                }
                RowChange::Delete { original } => {
                    let keys: Vec<_> = detail
                        .columns
                        .iter()
                        .filter(|c| c.primary_key_position.is_some())
                        .collect();
                    if keys.is_empty() {
                        return Err(RemoteError::Failed("Delete requires a primary key.".into()));
                    }
                    let mut clauses = Vec::new();
                    let mut params = Vec::new();
                    for k in keys {
                        let Some(v) = original.get(&k.name) else {
                            return Err(RemoteError::Conflict);
                        };
                        if matches!(v, Value::Null) {
                            clauses.push(format!("{} IS NULL", qi(&k.name)))
                        } else {
                            clauses.push(format!("{} <=> ?", qi(&k.name)));
                            params.push(mysql_value(v));
                        }
                    }
                    let (snapshot_where, snapshot_params) = snapshot_predicate(&original, &detail)?;
                    let exists: Option<u8> = self
                        .conn
                        .exec_first(
                            format!("SELECT 1 FROM {table} WHERE {snapshot_where} FOR UPDATE"),
                            snapshot_params,
                        )
                        .await
                        .map_err(fail)?;
                    if exists.is_none() {
                        return Err(RemoteError::Conflict);
                    }
                    self.conn
                        .exec_drop(
                            format!("DELETE FROM {table} WHERE {}", clauses.join(" AND ")),
                            params,
                        )
                        .await
                        .map_err(fail)?;
                    let affected = self.conn.affected_rows();
                    if affected == 0 {
                        return Err(RemoteError::Conflict);
                    }
                    total += affected;
                }
            }
        }
        Ok(total)
    }
    pub(crate) async fn insert_csv_row(
        &mut self,
        object: &ObjectRef,
        columns: &[&ColumnDetail],
        values: &[Option<String>],
    ) -> Result<(), RemoteError> {
        self.lock_import_target(object).await?;
        let engine:Option<String>=self.conn.exec_first("SELECT ENGINE FROM information_schema.tables WHERE TABLE_SCHEMA=? AND TABLE_NAME=?",(object.schema.as_deref().unwrap_or(&object.catalog),&object.name)).await.map_err(fail)?;
        if engine
            .as_deref()
            .is_none_or(|e| !e.eq_ignore_ascii_case("InnoDB"))
        {
            return Err(RemoteError::Failed(
                "Atomic CSV import requires an InnoDB table.".into(),
            ));
        }
        if columns.len() != values.len() {
            return Err(RemoteError::Failed(
                "CSV row does not match destination columns.".into(),
            ));
        }
        let table = target(object)?;
        let names = columns.iter().map(|c| qi(&c.name)).collect::<Vec<_>>();
        let params = values.iter().map(mysql_param).collect::<Vec<_>>();
        let sql = if names.is_empty() {
            format!("INSERT INTO {table} () VALUES ()")
        } else {
            format!(
                "INSERT INTO {table} ({}) VALUES ({})",
                names.join(","),
                vec!["?"; names.len()].join(",")
            )
        };
        self.conn.exec_drop(sql, params).await.map_err(fail)
    }
}

fn mysql_value(value: &Value) -> MyValue {
    match value {
        Value::Null => MyValue::NULL,
        Value::Integer(v) => MyValue::Int(*v),
        Value::IntegerText(v) | Value::Decimal(v) | Value::Text(v) | Value::DateTime(v) => {
            MyValue::Bytes(v.as_bytes().to_vec())
        }
        Value::Boolean(v) => MyValue::Int(i64::from(*v)),
        Value::Float(v) => MyValue::Double(*v),
        _ => MyValue::Bytes(format!("{value:?}").into_bytes()),
    }
}

fn snapshot_predicate(
    snapshot: &std::collections::BTreeMap<String, Value>,
    detail: &ObjectDetail,
) -> Result<(String, Vec<MyValue>), RemoteError> {
    if snapshot.is_empty() {
        return Err(RemoteError::Conflict);
    }
    let mut clauses = Vec::with_capacity(snapshot.len());
    let mut params = Vec::with_capacity(snapshot.len());
    for (name, value) in snapshot {
        if matches!(value, Value::Unsupported(_) | Value::Undecodable(_)) {
            return Err(RemoteError::Failed(
                "The row contains a value that cannot be compared reliably.".into(),
            ));
        }
        if matches!(value, Value::Null) {
            clauses.push(format!("{} IS NULL", qi(name)));
        } else {
            let database_type = detail
                .columns
                .iter()
                .find(|column| column.name == *name)
                .map(|column| column.database_type.to_ascii_lowercase())
                .ok_or(RemoteError::Conflict)?;
            let collation_sensitive_text = [
                "char",
                "varchar",
                "tinytext",
                "text",
                "mediumtext",
                "longtext",
                "enum",
                "set",
            ]
            .iter()
            .any(|prefix| database_type.starts_with(prefix));
            if collation_sensitive_text {
                clauses.push(format!(
                    "CAST(CONVERT({} USING utf8mb4) AS BINARY) <=> CAST(? AS BINARY)",
                    qi(name)
                ));
            } else {
                clauses.push(format!("{} <=> ?", qi(name)));
            }
            params.push(mysql_value(value));
        }
    }
    Ok((clauses.join(" AND "), params))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_definition_is_optional_when_show_view_is_denied() {
        let server_error = |code| {
            mysql_async::Error::Server(mysql_async::ServerError {
                code,
                message: "SHOW CREATE VIEW failed".into(),
                state: "42000".into(),
            })
        };
        assert_eq!(view_definition(Err(server_error(1142))).unwrap(), None);
        assert!(matches!(
            view_definition(Err(server_error(1146))),
            Err(RemoteError::Failed(_))
        ));
    }
    use crate::domain::{DatabaseKind, TlsConfig};
    fn env(name: &str) -> String {
        std::env::var(name).unwrap_or_else(|_| panic!("missing {name}"))
    }
    async fn fixture(maria: bool) -> Client {
        let key = if maria {
            "DBVERSE_TEST_MARIADB_URL"
        } else {
            "DBVERSE_TEST_MYSQL_URL"
        };
        let opts = mysql_async::Opts::from_url(&env(key)).unwrap();
        let host = opts.ip_or_hostname().to_owned();
        let port = opts.tcp_port();
        let database = opts.db_name().unwrap_or_default().to_owned();
        let username = opts.user().unwrap_or_default().to_owned();
        let password = opts.pass().map(str::to_owned);
        let config = if maria {
            ConnectionConfig::Mariadb {
                host,
                port,
                database,
                username,
                tls: Some(TlsConfig {
                    root_certificate: Some(env("DBVERSE_TEST_PG_CA")),
                }),
            }
        } else {
            ConnectionConfig::Mysql {
                host,
                port,
                database,
                username,
                tls: Some(TlsConfig {
                    root_certificate: Some(env("DBVERSE_TEST_PG_CA")),
                }),
            }
        };
        let profile = ConnectionProfile {
            id: uuid::Uuid::new_v4(),
            display_name: "fixture".into(),
            kind: if maria {
                DatabaseKind::Mariadb
            } else {
                DatabaseKind::Mysql
            },
            config,
            secret_refs: Vec::new(),
            last_used_at: None,
            ssh: None,
        };
        open(&profile, password.as_deref()).await.unwrap()
    }
    async fn assert_view_definition_and_case_conflict(client: &mut Client) {
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let table_name = format!("dbverse_case_{suffix}");
        let view_name = format!("dbverse_view_{suffix}");
        let schema = client
            .conn
            .opts()
            .db_name()
            .expect("fixture database")
            .to_owned();
        let table = format!("{}.{}", qi(&schema), qi(&table_name));
        let view = ObjectRef {
            catalog: schema.clone(),
            schema: Some(schema),
            name: view_name.clone(),
            kind: ObjectKind::View,
            identity: None,
        };
        client
            .conn
            .query_drop(format!(
                "CREATE TABLE {table} (id INT PRIMARY KEY, label VARCHAR(40) CHARACTER SET latin1 COLLATE latin1_swedish_ci NOT NULL) ENGINE=InnoDB"
            ))
            .await
            .unwrap();
        let view_sql = format!(
            "CREATE VIEW {} AS SELECT id,label FROM {table}",
            qi(&view_name)
        );
        client.conn.query_drop(view_sql).await.unwrap();
        let view_detail = client.describe(&view).await.unwrap();
        assert!(view_detail
            .ddl
            .as_deref()
            .is_some_and(|ddl| ddl.to_ascii_uppercase().contains("SELECT")));

        client
            .conn
            .exec_drop(format!("INSERT INTO {table} VALUES (1, ?)"), ("ÉBefore",))
            .await
            .unwrap();
        let object = ObjectRef {
            catalog: view.schema.clone().unwrap(),
            schema: view.schema.clone(),
            name: table_name,
            kind: ObjectKind::Table,
            identity: None,
        };
        let label: String = client
            .conn
            .query_first(format!("SELECT label FROM {table} WHERE id=1"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(label, "ÉBefore");
        let snapshot = |label| {
            std::collections::BTreeMap::from([
                ("id".into(), Value::integer(1)),
                ("label".into(), Value::Text(label)),
            ])
        };
        let initial = RowChange::Update {
            original: snapshot(label),
            values: std::collections::BTreeMap::from([("label".into(), Some("ÉAfter".into()))]),
        };
        assert_eq!(client.edit_rows(&object, vec![initial]).await.unwrap(), 1);
        client
            .conn
            .exec_drop(
                format!("UPDATE {table} SET label=? WHERE id=1"),
                ("éafter",),
            )
            .await
            .unwrap();
        let mut values = std::collections::BTreeMap::new();
        values.insert("label".to_owned(), Some("After".to_owned()));
        assert!(matches!(
            client
                .edit_rows(
                    &object,
                    vec![RowChange::Update {
                        original: snapshot("ÉAfter".into()),
                        values
                    }]
                )
                .await,
            Err(RemoteError::Conflict)
        ));
        client
            .conn
            .query_drop(format!("DROP VIEW {}", qi(&view_name)))
            .await
            .unwrap();
        client
            .conn
            .query_drop(format!("DROP TABLE {table}"))
            .await
            .unwrap();
    }
    #[tokio::test]
    #[ignore = "requires DBVERSE_TEST_MYSQL_URL, DBVERSE_TEST_PG_CA and disposable MySQL fixture"]
    async fn relational_contract_mysql() {
        let mut client = fixture(false).await;
        let objects = client.list_objects().await.unwrap();
        assert!(!objects.is_empty());
        assert_eq!(
            client.transaction_phase().await.unwrap(),
            TransactionPhase::Idle
        );
        client.command("START TRANSACTION").await.unwrap();
        assert_eq!(
            client.transaction_phase().await.unwrap(),
            TransactionPhase::Pending
        );
        client.command("ROLLBACK").await.unwrap();
        assert_eq!(
            client.transaction_phase().await.unwrap(),
            TransactionPhase::Idle
        );
        let op = Operation::new();
        assert!(client
            .run(
                "SELECT CAST('12345678901234567890.1234567890' AS DECIMAL(30,10)) AS exact_decimal",
                &op
            )
            .await
            .unwrap()
            .is_none());
        let status = op.status();
        let page = op.page(status.result_id.unwrap(), 0, 10).unwrap();
        assert_eq!(
            page.result.rows[0][0],
            Value::Decimal("12345678901234567890.1234567890".into())
        );
        assert_view_definition_and_case_conflict(&mut client).await;
    }
    #[tokio::test]
    #[ignore = "requires DBVERSE_TEST_MARIADB_URL, DBVERSE_TEST_PG_CA and disposable MariaDB fixture"]
    async fn relational_contract_mariadb() {
        let mut client = fixture(true).await;
        let objects = client.list_objects().await.unwrap();
        assert!(!objects.is_empty());
        assert_eq!(
            client.transaction_phase().await.unwrap(),
            TransactionPhase::Idle
        );
        client.command("START TRANSACTION").await.unwrap();
        assert_eq!(
            client.transaction_phase().await.unwrap(),
            TransactionPhase::Pending
        );
        client.command("ROLLBACK").await.unwrap();
        assert_eq!(
            client.transaction_phase().await.unwrap(),
            TransactionPhase::Idle
        );
        let op = Operation::new();
        assert!(client
            .run(
                "SELECT CAST('12345678901234567890.1234567890' AS DECIMAL(30,10)) AS exact_decimal",
                &op
            )
            .await
            .unwrap()
            .is_none());
        let status = op.status();
        let page = op.page(status.result_id.unwrap(), 0, 10).unwrap();
        assert_eq!(
            page.result.rows[0][0],
            Value::Decimal("12345678901234567890.1234567890".into())
        );
        assert_view_definition_and_case_conflict(&mut client).await;
    }
}
