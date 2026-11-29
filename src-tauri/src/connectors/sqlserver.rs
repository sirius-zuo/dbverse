use futures::TryStreamExt;
use tokio_util::compat::TokioAsyncWriteCompatExt;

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
    transport::{connect_stream, forward_route, ssh_route, RouteLease},
};

type Tds = tiberius::Client<tokio_util::compat::Compat<crate::transport::BoxedStream>>;

pub(crate) struct Client {
    client: Tds,
    _route: Option<RouteLease>,
    failed: bool,
}

fn fail(error: impl std::fmt::Display) -> RemoteError {
    RemoteError::Failed(error.to_string())
}
fn q(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}
fn qualified(object: &ObjectRef) -> Result<String, RemoteError> {
    let schema = object
        .schema
        .as_deref()
        .ok_or_else(|| RemoteError::Failed("The selected object is inaccessible.".into()))?;
    Ok(format!("{}.{}", q(schema), q(&object.name)))
}
fn sql_value(value: &Value) -> Result<Option<String>, RemoteError> {
    Ok(match value {
        Value::Null => None,
        Value::Text(v) | Value::Decimal(v) | Value::IntegerText(v) | Value::DateTime(v) => {
            Some(v.clone())
        }
        Value::Boolean(v) => Some(if *v { "1" } else { "0" }.into()),
        Value::Integer(v) => Some(v.to_string()),
        Value::Float(v) => Some(v.to_string()),
        Value::Json(v) => Some(v.to_string()),
        _ => {
            return Err(RemoteError::Failed(
                "This value cannot be used as a SQL Server row identity.".into(),
            ))
        }
    })
}
fn placeholders(count: usize) -> String {
    (1..=count)
        .map(|i| format!("@P{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}
fn snapshot_predicate(column: &ColumnDetail, index: usize) -> String {
    let ty = column.database_type.to_ascii_lowercase();
    let name = q(&column.name);
    if ["char", "varchar", "nchar", "nvarchar", "text", "ntext"]
        .iter()
        .any(|kind| ty.starts_with(kind))
    {
        format!(
            "CONVERT(varbinary(max),CONVERT(nvarchar(max),{name}))=CONVERT(varbinary(max),@P{index})"
        )
    } else {
        format!("{name}=@P{index}")
    }
}
fn db_error(error: tiberius::error::Error) -> RemoteError {
    match error {
        tiberius::error::Error::Io { message, .. } => RemoteError::Unknown(message),
        error => fail(error),
    }
}

pub(crate) async fn open(
    profile: &ConnectionProfile,
    password: Option<&str>,
) -> Result<Client, RemoteError> {
    let ConnectionConfig::Sqlserver {
        host,
        port,
        database,
        username,
        tls,
    } = &profile.config
    else {
        return Err(RemoteError::Failed("Invalid SQL Server profile.".into()));
    };
    // The dependency graph includes both ring and aws-lc through other drivers;
    // Tiberius' TLS setup uses rustls' process default provider.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let route = ssh_route(profile).await.map_err(fail)?;
    let lease = if let Some(route) = route {
        Some(
            forward_route(route, host, *port, None)
                .await
                .map_err(fail)?,
        )
    } else {
        None
    };
    let endpoint = lease.as_ref().map(|lease| &lease.endpoint);
    let mut config = tiberius::Config::new();
    config.host(endpoint.map_or(host.as_str(), |e| e.hostname.as_str()));
    config.port(endpoint.map_or(*port, |e| e.port));
    config.database(database);
    let password =
        password.ok_or_else(|| RemoteError::Failed("Enter the SQL Server password.".into()))?;
    config.authentication(tiberius::AuthMethod::sql_server(username, password));
    config.application_name("dbverse");
    let ca = tls.as_ref().and_then(|tls| tls.root_certificate.as_deref());
    // Tiberius performs TLS inside the TDS pre-login exchange. The original
    // profile host remains the certificate name even when routing uses loopback.
    config.hostname_in_certificate(host);
    if let Some(ca) = ca {
        config.trust_cert_ca(ca);
    }
    let stream = connect_stream(
        None,
        endpoint.map_or(host.as_str(), |e| e.hostname.as_str()),
        endpoint.map_or(*port, |e| e.port),
        None,
    )
    .await
    .map_err(fail)?;
    let client = tiberius::Client::connect(config, stream.compat_write())
        .await
        .map_err(fail)?;
    Ok(Client {
        client,
        _route: lease,
        failed: false,
    })
}

impl Client {
    async fn cancel(&mut self) -> RemoteError {
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.client.cancel_query(),
        )
        .await;
        let reason = match result {
            Ok(Ok(false)) => return RemoteError::Cancelled,
            Ok(Ok(true)) => return RemoteError::CompletedBeforeStop,
            Ok(Err(error)) => error.to_string(),
            Err(_) => "The acknowledgement timed out.".into(),
        };
        self.failed = true;
        RemoteError::Unknown(format!(
            "SQL Server did not acknowledge cancellation: {reason}"
        ))
    }

    pub(crate) async fn run(
        &mut self,
        sql: &str,
        operation: &Operation,
    ) -> Result<Option<u64>, RemoteError> {
        if self.failed {
            return Err(RemoteError::Unknown(
                "The SQL Server connection was discarded after cancellation.".into(),
            ));
        }
        if stream_sql(&mut self.client, sql, &[], operation).await? {
            return Err(self.cancel().await);
        }
        let result = self
            .client
            .simple_query("SELECT ROWCOUNT_BIG() AS affected")
            .await
            .map_err(db_error)?;
        let row = result.into_row().await.map_err(db_error)?;
        let affected = row
            .and_then(|r| r.get::<i64, _>(0))
            .filter(|n| *n >= 0)
            .map(|n| n as u64);
        Ok(if operation.status().result_id.is_some() {
            None
        } else {
            affected
        })
    }

    pub(crate) async fn command(&mut self, sql: &str) -> Result<(), RemoteError> {
        let transaction_command = matches!(
            sql.trim_start().to_ascii_uppercase().as_str(),
            "COMMIT" | "COMMIT TRANSACTION" | "ROLLBACK" | "ROLLBACK TRANSACTION"
        );
        let map_error = |error: tiberius::error::Error| {
            if transaction_command
                && matches!(
                    &error,
                    tiberius::error::Error::Io { .. } | tiberius::error::Error::Protocol(_)
                )
            {
                RemoteError::Unknown(error.to_string())
            } else {
                db_error(error)
            }
        };
        let result = self.client.simple_query(sql).await.map_err(map_error)?;
        result.into_results().await.map_err(map_error)?;
        Ok(())
    }

    pub(crate) async fn transaction_phase(&mut self) -> Result<TransactionPhase, RemoteError> {
        let result = self
            .client
            .simple_query("SELECT XACT_STATE() AS state")
            .await
            .map_err(db_error)?;
        let row = result
            .into_row()
            .await
            .map_err(db_error)?
            .ok_or_else(|| fail("SQL Server returned no transaction state."))?;
        Ok(match row.get::<i32, _>(0).unwrap_or(0) {
            -1 => TransactionPhase::Failed,
            0 => TransactionPhase::Idle,
            _ => TransactionPhase::Pending,
        })
    }

    pub(crate) async fn list_objects(&mut self) -> Result<Vec<ObjectRef>, RemoteError> {
        let sql = "SELECT DB_NAME(), s.name, o.name, o.type FROM sys.objects o JOIN sys.schemas s ON s.schema_id=o.schema_id WHERE o.type IN ('U','V','IF','TF','FN') AND o.is_ms_shipped=0 ORDER BY s.name,o.name";
        let result = self.client.simple_query(sql).await.map_err(db_error)?;
        let rows = result.into_first_result().await.map_err(db_error)?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some(ObjectRef {
                    catalog: r.get::<&str, _>(0)?.to_owned(),
                    schema: Some(r.get::<&str, _>(1)?.to_owned()),
                    name: r.get::<&str, _>(2)?.to_owned(),
                    kind: match r.get::<&str, _>(3)? {
                        "V" => ObjectKind::View,
                        "IF" | "TF" | "FN" => ObjectKind::Function,
                        _ => ObjectKind::Table,
                    },
                    identity: None,
                })
            })
            .collect())
    }

    pub(crate) async fn completions(&mut self) -> Result<Vec<CompletionTable>, RemoteError> {
        let sql = "SELECT s.name, o.name, c.name FROM sys.objects o JOIN sys.schemas s ON s.schema_id=o.schema_id JOIN sys.columns c ON c.object_id=o.object_id WHERE o.type IN ('U','V') AND o.is_ms_shipped=0 ORDER BY s.name,o.name,c.column_id";
        let result = self.client.simple_query(sql).await.map_err(db_error)?;
        let rows = result.into_first_result().await.map_err(db_error)?;
        let mut out: Vec<CompletionTable> = Vec::new();
        for row in rows {
            let (Some(schema), Some(name), Some(column)) = (
                row.get::<&str, _>(0),
                row.get::<&str, _>(1),
                row.get::<&str, _>(2),
            ) else {
                continue;
            };
            if out
                .last()
                .is_none_or(|t| t.schema.as_deref() != Some(schema) || t.name != name)
            {
                out.push(CompletionTable {
                    schema: Some(schema.into()),
                    name: name.into(),
                    columns: vec![],
                });
            }
            out.last_mut().unwrap().columns.push(column.into());
        }
        Ok(out)
    }

    pub(crate) async fn describe(
        &mut self,
        object: &ObjectRef,
    ) -> Result<ObjectDetail, RemoteError> {
        let schema = object
            .schema
            .as_deref()
            .ok_or_else(|| fail("The selected object is inaccessible."))?;
        let sql = "SELECT c.name,
            CASE WHEN t.name IN ('decimal','numeric') THEN t.name+'('+CONVERT(varchar(3),c.precision)+','+CONVERT(varchar(3),c.scale)+')'
                 WHEN t.name IN ('nvarchar','nchar') THEN t.name+'('+CASE WHEN c.max_length=-1 THEN 'max' ELSE CONVERT(varchar(10),c.max_length/2) END+')'
                 WHEN t.name IN ('varchar','char','varbinary','binary') THEN t.name+'('+CASE WHEN c.max_length=-1 THEN 'max' ELSE CONVERT(varchar(10),c.max_length) END+')'
                 ELSE t.name END,
            c.is_nullable, dc.definition, c.is_identity, c.is_computed, pk.key_ordinal,
            CONVERT(varchar(50),ic.seed_value), CONVERT(varchar(50),ic.increment_value),
            cc.definition, cc.is_persisted
            FROM sys.objects o
            JOIN sys.schemas s ON s.schema_id=o.schema_id
            JOIN sys.columns c ON c.object_id=o.object_id
            JOIN sys.types t ON t.user_type_id=c.user_type_id
            LEFT JOIN sys.default_constraints dc ON dc.parent_object_id=o.object_id AND dc.parent_column_id=c.column_id
            LEFT JOIN sys.identity_columns ic ON ic.object_id=c.object_id AND ic.column_id=c.column_id
            LEFT JOIN sys.computed_columns cc ON cc.object_id=c.object_id AND cc.column_id=c.column_id
            OUTER APPLY (
                SELECT k.key_ordinal FROM sys.index_columns k
                JOIN sys.indexes i ON i.object_id=k.object_id AND i.index_id=k.index_id AND i.is_primary_key=1
                WHERE k.object_id=c.object_id AND k.column_id=c.column_id AND k.key_ordinal>0
            ) pk
            WHERE s.name=@P1 AND o.name=@P2 AND o.type IN ('U','V') ORDER BY c.column_id";
        let rows = self
            .client
            .query(sql, &[&schema, &object.name])
            .await
            .map_err(db_error)?
            .into_first_result()
            .await
            .map_err(db_error)?;
        if rows.is_empty() {
            return Err(fail("The selected object is inaccessible."));
        }
        let mut columns = Vec::new();
        let mut identities = Vec::new();
        let mut defs = Vec::new();
        for row in rows {
            let name: String = row.get::<&str, _>(0).unwrap_or("").into();
            let ty: String = row.get::<&str, _>(1).unwrap_or("sql_variant").into();
            let nullable = row.get::<bool, _>(2).unwrap_or(true);
            let default = row.get::<&str, _>(3).map(str::to_owned);
            let identity = row.get::<bool, _>(4).unwrap_or(false);
            let generated = row.get::<bool, _>(5).unwrap_or(false);
            let pk = row.get::<u8, _>(6).filter(|v| *v > 0).map(i64::from);
            let definition = if let Some(expression) = row.get::<&str, _>(9) {
                let persisted = if row.get::<bool, _>(10) == Some(true) {
                    " PERSISTED"
                } else {
                    ""
                };
                format!("{} AS {expression}{persisted}", q(&name))
            } else {
                let identity = if identity {
                    format!(
                        " IDENTITY({},{})",
                        row.get::<&str, _>(7).unwrap_or("1"),
                        row.get::<&str, _>(8).unwrap_or("1")
                    )
                } else {
                    String::new()
                };
                let nullable = if nullable { " NULL" } else { " NOT NULL" };
                let default = default
                    .as_ref()
                    .map_or(String::new(), |d| format!(" DEFAULT {d}"));
                format!("{} {ty}{identity}{nullable}{default}", q(&name))
            };
            defs.push(definition);
            columns.push(ColumnDetail {
                name,
                database_type: ty.clone(),
                nullable,
                default_expression: default,
                primary_key_position: pk,
                writable: !identity && !generated,
                generated: identity || generated,
                binding_type: ty,
            });
        }
        let key_sql = "SELECT i.index_id, i.is_primary_key, c.name FROM sys.indexes i JOIN sys.index_columns ic ON ic.object_id=i.object_id AND ic.index_id=i.index_id JOIN sys.columns c ON c.object_id=ic.object_id AND c.column_id=ic.column_id WHERE i.object_id=OBJECT_ID(QUOTENAME(@P1)+'.'+QUOTENAME(@P2)) AND i.is_unique=1 AND i.is_disabled=0 AND i.has_filter=0 AND ic.key_ordinal>0 AND NOT EXISTS (SELECT 1 FROM sys.index_columns ix JOIN sys.columns cx ON cx.object_id=ix.object_id AND cx.column_id=ix.column_id WHERE ix.object_id=i.object_id AND ix.index_id=i.index_id AND ix.key_ordinal>0 AND cx.is_nullable=1) ORDER BY i.is_primary_key DESC, i.index_id, ic.key_ordinal";
        let key_rows = self
            .client
            .query(key_sql, &[&schema, &object.name])
            .await
            .map_err(db_error)?
            .into_first_result()
            .await
            .map_err(db_error)?;
        let mut chosen_index = None;
        for row in key_rows {
            let (Some(index), Some(name)) = (row.get::<i32, _>(0), row.get::<&str, _>(2)) else {
                continue;
            };
            if chosen_index.is_none() {
                chosen_index = Some(index);
            }
            if chosen_index == Some(index) {
                identities.push(name.to_owned());
            }
        }
        let is_table = object.kind == ObjectKind::Table;
        if is_table {
            let constraint_sql = "SELECT kc.name, kc.type, c.name
                FROM sys.key_constraints kc
                JOIN sys.index_columns ic ON ic.object_id=kc.parent_object_id AND ic.index_id=kc.unique_index_id
                JOIN sys.columns c ON c.object_id=ic.object_id AND c.column_id=ic.column_id
                WHERE kc.parent_object_id=OBJECT_ID(QUOTENAME(@P1)+'.'+QUOTENAME(@P2)) AND ic.key_ordinal>0
                ORDER BY kc.name, ic.key_ordinal";
            let rows = self
                .client
                .query(constraint_sql, &[&schema, &object.name])
                .await
                .map_err(db_error)?
                .into_first_result()
                .await
                .map_err(db_error)?;
            let mut constraints = std::collections::BTreeMap::<_, Vec<_>>::new();
            for row in &rows {
                if let (Some(name), Some(kind), Some(column)) = (
                    row.get::<&str, _>(0),
                    row.get::<&str, _>(1),
                    row.get::<&str, _>(2),
                ) {
                    constraints.entry((name, kind)).or_default().push(q(column));
                }
            }
            for ((name, kind), columns) in constraints {
                let kind = if kind == "PK" {
                    "PRIMARY KEY"
                } else {
                    "UNIQUE"
                };
                defs.push(format!(
                    "CONSTRAINT {} {kind} ({})",
                    q(name),
                    columns.join(", ")
                ));
            }
            let check_sql = "SELECT name, definition FROM sys.check_constraints
                WHERE parent_object_id=OBJECT_ID(QUOTENAME(@P1)+'.'+QUOTENAME(@P2)) ORDER BY name";
            let rows = self
                .client
                .query(check_sql, &[&schema, &object.name])
                .await
                .map_err(db_error)?
                .into_first_result()
                .await
                .map_err(db_error)?;
            for row in rows {
                if let (Some(name), Some(expression)) =
                    (row.get::<&str, _>(0), row.get::<&str, _>(1))
                {
                    defs.push(format!("CONSTRAINT {} CHECK {expression}", q(name)));
                }
            }
        }
        let fk_sql="SELECT fk.name, src.name, ts.name, tt.name, target.name, fkc.constraint_column_id FROM sys.foreign_keys fk JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id=fk.object_id JOIN sys.columns src ON src.object_id=fkc.parent_object_id AND src.column_id=fkc.parent_column_id JOIN sys.tables tt ON tt.object_id=fkc.referenced_object_id JOIN sys.schemas ts ON ts.schema_id=tt.schema_id JOIN sys.columns target ON target.object_id=fkc.referenced_object_id AND target.column_id=fkc.referenced_column_id WHERE fk.parent_object_id=OBJECT_ID(QUOTENAME(@P1)+'.'+QUOTENAME(@P2)) ORDER BY fk.name,fkc.constraint_column_id";
        let fk_rows = self
            .client
            .query(fk_sql, &[&schema, &object.name])
            .await
            .map_err(db_error)?
            .into_first_result()
            .await
            .map_err(db_error)?;
        let mut foreign_keys: Vec<ForeignKey> = Vec::new();
        for row in fk_rows {
            let (
                Some(fk_name),
                Some(source),
                Some(target_schema),
                Some(target_name),
                Some(target_column),
            ) = (
                row.get::<&str, _>(0),
                row.get::<&str, _>(1),
                row.get::<&str, _>(2),
                row.get::<&str, _>(3),
                row.get::<&str, _>(4),
            )
            else {
                continue;
            };
            if foreign_keys.last().is_none_or(|fk| fk.name != fk_name) {
                foreign_keys.push(ForeignKey {
                    name: fk_name.into(),
                    columns: vec![],
                    target: ObjectRef {
                        catalog: object.catalog.clone(),
                        schema: Some(target_schema.into()),
                        name: target_name.into(),
                        kind: ObjectKind::Table,
                        identity: None,
                    },
                    target_columns: vec![],
                });
            }
            let fk = foreign_keys.last_mut().unwrap();
            fk.columns.push(source.into());
            fk.target_columns.push(target_column.into());
        }
        let ddl = if is_table {
            for key in &foreign_keys {
                let columns = key.columns.iter().map(|name| q(name)).collect::<Vec<_>>();
                let target_columns = key
                    .target_columns
                    .iter()
                    .map(|name| q(name))
                    .collect::<Vec<_>>();
                defs.push(format!(
                    "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
                    q(&key.name),
                    columns.join(", "),
                    qualified(&key.target)?,
                    target_columns.join(", ")
                ));
            }
            Some(format!(
                "CREATE TABLE {} (\n  {}\n);",
                qualified(object)?,
                defs.join(",\n  ")
            ))
        } else {
            let module_sql = "SELECT m.definition FROM sys.sql_modules m JOIN sys.objects o ON o.object_id=m.object_id JOIN sys.schemas s ON s.schema_id=o.schema_id WHERE s.name=@P1 AND o.name=@P2";
            self.client
                .query(module_sql, &[&schema, &object.name])
                .await
                .map_err(db_error)?
                .into_row()
                .await
                .map_err(db_error)?
                .and_then(|row| row.get::<&str, _>(0).map(str::to_owned))
        };
        Ok(ObjectDetail {
            ddl,
            columns,
            indexes: Vec::<ObjectDefinition>::new(),
            triggers: vec![],
            foreign_keys,
            editable: is_table,
            identity_columns: identities,
        })
    }

    pub(crate) async fn preview(
        &mut self,
        spec: &BrowseSpec,
        operation: &Operation,
    ) -> Result<(), RemoteError> {
        let detail = self.describe(&spec.object).await?;
        let mut sql = format!("SELECT * FROM {}", qualified(&spec.object)?);
        let mut filter_values: Vec<Option<String>> = Vec::new();
        if !spec.filters.is_empty() {
            let mut conditions = Vec::new();
            for filter in &spec.filters {
                if !detail.columns.iter().any(|c| c.name == filter.column) {
                    return Err(fail("Invalid filter column."));
                }
                match sql_value(&filter.value)? {
                    None => conditions.push(format!("{} IS NULL", q(&filter.column))),
                    Some(value) => {
                        let p = filter_values.len() + 1;
                        conditions.push(format!("{} = @P{p}", q(&filter.column)));
                        filter_values.push(Some(value));
                    }
                }
            }
            if !conditions.is_empty() {
                sql.push_str(&format!(" WHERE {}", conditions.join(" AND ")));
            }
        }
        let mut order = Vec::new();
        for sort in &spec.sort {
            if !detail
                .columns
                .iter()
                .any(|column| column.name == sort.column)
            {
                return Err(fail("Invalid sort column."));
            }
            order.push(format!(
                "{} {}",
                q(&sort.column),
                if sort.descending { "DESC" } else { "ASC" }
            ));
        }
        order.extend(
            detail
                .identity_columns
                .iter()
                .filter(|column| !spec.sort.iter().any(|sort| &sort.column == *column))
                .map(|column| q(column)),
        );
        if !order.is_empty() {
            sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
        }
        if stream_sql(&mut self.client, &sql, &filter_values, operation).await? {
            return Err(self.cancel().await);
        }
        Ok(())
    }

    pub(crate) async fn edit_rows(
        &mut self,
        object: &ObjectRef,
        changes: Vec<RowChange>,
    ) -> Result<u64, RemoteError> {
        let detail = self.describe(object).await?;
        let table = qualified(object)?;
        let mut affected = 0;
        for change in changes {
            match change {
                RowChange::Insert { values } => {
                    let names: Vec<String> = values
                        .iter()
                        .filter_map(|(name, _)| {
                            detail
                                .columns
                                .iter()
                                .any(|c| c.name == *name && c.writable)
                                .then(|| name.clone())
                        })
                        .collect();
                    if names.is_empty() {
                        self.command(&format!("INSERT INTO {table} DEFAULT VALUES"))
                            .await?;
                    } else {
                        let sql = format!(
                            "INSERT INTO {table} ({}) VALUES ({})",
                            names.iter().map(|n| q(n)).collect::<Vec<_>>().join(","),
                            placeholders(names.len())
                        );
                        let mut query = tiberius::Query::new(sql);
                        for n in &names {
                            query.bind(values.get(n).and_then(|v| v.as_deref()));
                        }
                        let _ = query.execute(&mut self.client).await.map_err(db_error)?;
                    }
                    affected += 1;
                }
                RowChange::Update { original, values } => {
                    if values.is_empty() {
                        continue;
                    }
                    let names: Vec<_> = values.keys().collect();
                    let mut predicates = Vec::new();
                    let mut idx = names.len();
                    let sets = names
                        .iter()
                        .enumerate()
                        .map(|(i, n)| format!("{}=@P{}", q(n), i + 1))
                        .collect::<Vec<_>>();
                    let mut bindings: Vec<Option<String>> = names
                        .iter()
                        .map(|n| values.get(*n).cloned().unwrap_or(None))
                        .collect();
                    if detail.identity_columns.is_empty()
                        || original.len() != detail.columns.len()
                        || detail
                            .columns
                            .iter()
                            .any(|c| !original.contains_key(&c.name))
                    {
                        return Err(RemoteError::Conflict);
                    }
                    for (name, value) in original {
                        let Some(column) = detail.columns.iter().find(|c| c.name == name) else {
                            continue;
                        };
                        let v = sql_value(&value)?;
                        if let Some(v) = v {
                            idx += 1;
                            predicates.push(snapshot_predicate(column, idx));
                            bindings.push(Some(v));
                        } else {
                            predicates.push(format!("{} IS NULL", q(&name)));
                        }
                    }
                    let sql = format!(
                        "UPDATE {table} WITH (UPDLOCK, HOLDLOCK) SET {} WHERE {}",
                        sets.join(","),
                        predicates.join(" AND ")
                    );
                    let mut query = tiberius::Query::new(sql);
                    for binding in &bindings {
                        query.bind(binding.as_deref());
                    }
                    let res = query.execute(&mut self.client).await.map_err(db_error)?;
                    if res.rows_affected().first().copied().unwrap_or(0) != 1 {
                        return Err(RemoteError::Conflict);
                    }
                    affected += 1;
                }
                RowChange::Delete { original } => {
                    if detail.identity_columns.is_empty()
                        || original.len() != detail.columns.len()
                        || detail
                            .columns
                            .iter()
                            .any(|c| !original.contains_key(&c.name))
                    {
                        return Err(RemoteError::Conflict);
                    }
                    let mut predicates = Vec::new();
                    let mut bindings = Vec::new();
                    for (name, value) in original {
                        let Some(column) = detail.columns.iter().find(|c| c.name == name) else {
                            continue;
                        };
                        let v = sql_value(&value)?;
                        if let Some(v) = v {
                            let i = bindings.len() + 1;
                            predicates.push(snapshot_predicate(column, i));
                            bindings.push(Some(v));
                        } else {
                            predicates.push(format!("{} IS NULL", q(&name)));
                        }
                    }
                    if predicates.is_empty() {
                        return Err(fail("The row snapshot is empty."));
                    }
                    let sql = format!(
                        "DELETE FROM {table} WITH (UPDLOCK, HOLDLOCK) WHERE {}",
                        predicates.join(" AND ")
                    );
                    let mut query = tiberius::Query::new(sql);
                    for binding in &bindings {
                        query.bind(binding.as_deref());
                    }
                    let result = query.execute(&mut self.client).await.map_err(db_error)?;
                    if result.rows_affected().first().copied().unwrap_or(0) != 1 {
                        return Err(RemoteError::Conflict);
                    }
                    affected += 1;
                }
            }
        }
        Ok(affected)
    }

    pub(crate) async fn insert_csv_row(
        &mut self,
        object: &ObjectRef,
        columns: &[&ColumnDetail],
        values: &[Option<String>],
    ) -> Result<(), RemoteError> {
        let names = columns
            .iter()
            .zip(values)
            .filter(|(c, _)| c.writable)
            .map(|(c, _)| c.name.clone())
            .collect::<Vec<_>>();
        let values = columns
            .iter()
            .zip(values)
            .filter(|(c, _)| c.writable)
            .map(|(_, v)| v.clone())
            .collect::<Vec<_>>();
        let table = qualified(object)?;
        if names.is_empty() {
            self.command(&format!("INSERT INTO {table} DEFAULT VALUES"))
                .await?;
        } else {
            let sql = format!(
                "INSERT INTO {table} ({}) VALUES ({})",
                names.iter().map(|n| q(n)).collect::<Vec<_>>().join(","),
                placeholders(names.len())
            );
            let mut query = tiberius::Query::new(sql);
            for v in values {
                query.bind(v);
            }
            let _ = query.execute(&mut self.client).await.map_err(db_error)?;
        }
        Ok(())
    }
}

async fn stream_sql(
    client: &mut Tds,
    sql: &str,
    values: &[Option<String>],
    operation: &Operation,
) -> Result<bool, RemoteError> {
    let request = async {
        if values.is_empty() {
            client.simple_query(sql).await
        } else {
            let mut query = tiberius::Query::new(sql);
            for value in values {
                query.bind(value.as_deref());
            }
            query.query(client).await
        }
    };
    tokio::pin!(request);
    let stream = tokio::select! {
        result = &mut request => Some(result.map_err(db_error)?),
        _ = operation.wait_for_stop() => None,
    };
    let Some(mut stream) = stream else {
        return Ok(true);
    };
    let columns = stream
        .columns()
        .await
        .map_err(db_error)?
        .unwrap_or_default()
        .iter()
        .map(|column| {
            let ty = column.column_type();
            ResultColumn {
                name: column.name().to_owned(),
                value_type: value_type(ty),
                database_type: Some(format!("{ty:?}")),
            }
        })
        .collect();
    operation.publish(columns)?;
    loop {
        let item = tokio::select! {
            item = stream.try_next() => item.map_err(db_error)?,
            _ = operation.wait_for_stop() => return Ok(true),
        };
        let Some(item) = item else { break };
        if let tiberius::QueryItem::Row(row) = item {
            operation.append(&decode_row(&row)?)?;
        }
    }
    Ok(false)
}

fn value_type(t: tiberius::ColumnType) -> ValueType {
    use tiberius::ColumnType::*;
    match t {
        Bit | Bitn => ValueType::Boolean,
        Int1 | Int2 | Int4 | Int8 | Intn => ValueType::Integer,
        Float4 | Float8 | Floatn => ValueType::Float,
        Decimaln | Numericn | Money | Money4 => ValueType::Decimal,
        Datetime | Datetime4 | Datetimen | Daten | Timen | Datetime2 | DatetimeOffsetn => {
            ValueType::DateTime
        }
        BigVarBin | BigBinary | Image => ValueType::Binary,
        Null => ValueType::Null,
        _ => ValueType::Text,
    }
}
fn decode_row(row: &tiberius::Row) -> Result<Vec<Value>, RemoteError> {
    use tiberius::ColumnData as D;
    row.cells()
        .map(|(c, v)| {
            Ok(match v {
                D::U8(v) => v.map_or(Value::Null, |v| Value::Integer(i64::from(v))),
                D::I16(v) => v.map_or(Value::Null, |v| Value::Integer(i64::from(v))),
                D::I32(v) => v.map_or(Value::Null, |v| Value::Integer(i64::from(v))),
                D::I64(v) => v.map_or(Value::Null, Value::integer),
                D::F32(v) => v.map_or(Value::Null, |v| Value::Float(f64::from(v))),
                D::F64(v) => v.map_or(Value::Null, Value::Float),
                D::Bit(v) => v.map_or(Value::Null, Value::Boolean),
                D::String(v) => v
                    .as_ref()
                    .map_or(Value::Null, |v| Value::Text(v.to_string())),
                D::Binary(v) => v
                    .as_ref()
                    .map_or(Value::Null, |v| Value::Binary(v.to_vec())),
                D::Guid(v) => v.map_or(Value::Null, |v| Value::Text(v.to_string())),
                D::Numeric(v) => v.map_or(Value::Null, |v| Value::Decimal(v.to_string())),
                D::Xml(v) => v
                    .as_ref()
                    .map_or(Value::Null, |v| Value::Text(format!("{v:?}"))),
                _ => Value::Unsupported(format!("SQL Server {:?} value", c.column_type())),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_values_bind_as_sql_server_bit_literals() {
        assert_eq!(sql_value(&Value::Boolean(true)).unwrap(), Some("1".into()));
        assert_eq!(sql_value(&Value::Boolean(false)).unwrap(), Some("0".into()));
    }

    #[test]
    fn text_snapshot_predicates_compare_binary_values() {
        let column = ColumnDetail {
            name: "label".into(),
            database_type: "nvarchar(80)".into(),
            nullable: false,
            default_expression: None,
            primary_key_position: None,
            writable: true,
            generated: false,
            binding_type: "nvarchar(80)".into(),
        };
        assert_eq!(
            snapshot_predicate(&column, 3),
            "CONVERT(varbinary(max),CONVERT(nvarchar(max),[label]))=CONVERT(varbinary(max),@P3)"
        );
    }

    #[tokio::test]
    #[ignore = "requires a disposable SQL Server TLS fixture"]
    async fn late_stop_distinguishes_completed_request_and_preserves_connection() {
        let (profile, password) =
            crate::relational_workflow_tests::profile(crate::domain::DatabaseKind::Sqlserver);
        let mut client = open(&profile, Some(&password)).await.unwrap();
        client
            .command("CREATE TABLE #late_stop (id int NOT NULL)")
            .await
            .unwrap();
        {
            let mut stream = client
                .client
                .simple_query("INSERT INTO #late_stop VALUES (1); SELECT id FROM #late_stop;")
                .await
                .unwrap();
            assert!(matches!(
                stream.try_next().await.unwrap(),
                Some(tiberius::QueryItem::Metadata(_))
            ));
            let Some(tiberius::QueryItem::Row(row)) = stream.try_next().await.unwrap() else {
                panic!("The server did not finish the pending batch.");
            };
            assert_eq!(row.get::<i32, _>(0), Some(1));
        }
        assert!(matches!(
            client.cancel().await,
            RemoteError::CompletedBeforeStop
        ));
        assert_eq!(
            client.transaction_phase().await.unwrap(),
            TransactionPhase::Idle
        );
        let operation = Operation::new();
        client
            .run("SELECT id FROM #late_stop", &operation)
            .await
            .unwrap();
        let result_id = operation.status().result_id.unwrap();
        assert_eq!(
            operation.page(result_id, 0, 1).unwrap().result.rows,
            [vec![Value::Integer(1)]]
        );
    }
}
