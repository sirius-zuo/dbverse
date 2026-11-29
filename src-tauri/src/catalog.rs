use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio_postgres::{types::ToSql, GenericClient};

use crate::{
    connectors::postgres::execute_postgres_query_with_params,
    result_model::{ResultSet, Value},
};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ObjectKind {
    Schema,
    Table,
    View,
    MaterializedView,
    Function,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ObjectRef {
    pub catalog: String,
    pub schema: Option<String>,
    pub name: String,
    pub kind: ObjectKind,
    pub identity: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ObjectDetail {
    pub ddl: Option<String>,
    pub columns: Vec<ColumnDetail>,
    pub indexes: Vec<ObjectDefinition>,
    pub triggers: Vec<ObjectDefinition>,
    pub foreign_keys: Vec<ForeignKey>,
    pub editable: bool,
    pub identity_columns: Vec<String>,
}

impl ObjectDetail {
    pub(crate) fn definition(ddl: Option<String>) -> Self {
        Self {
            ddl,
            columns: Vec::new(),
            indexes: Vec::new(),
            triggers: Vec::new(),
            foreign_keys: Vec::new(),
            editable: false,
            identity_columns: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ColumnDetail {
    pub name: String,
    pub database_type: String,
    pub nullable: bool,
    pub default_expression: Option<String>,
    pub primary_key_position: Option<i64>,
    pub writable: bool,
    pub generated: bool,
    #[serde(skip)]
    pub binding_type: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct ObjectDefinition {
    pub name: String,
    pub ddl: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub target: ObjectRef,
    pub target_columns: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BrowseSpec {
    pub object: ObjectRef,
    pub sort: Vec<SortKey>,
    pub filters: Vec<Filter>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SortKey {
    pub column: String,
    pub descending: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Filter {
    pub column: String,
    pub value: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BrowsePage {
    pub result: ResultSet,
    pub start: usize,
    pub next_offset: Option<usize>,
}

#[derive(Debug, Serialize)]
pub(crate) struct CompletionTable {
    pub schema: Option<String>,
    pub name: String,
    pub columns: Vec<String>,
}

pub(crate) async fn list_pg_completions(
    client: &impl GenericClient,
) -> Result<Vec<CompletionTable>, CatalogError> {
    let rows = client
        .query(
            r#"
        SELECT n.nspname::text, c.relname::text,
               ARRAY(SELECT a.attname::text FROM pg_attribute a
                     WHERE a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attnum)
        FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        WHERE has_schema_privilege(n.oid,'USAGE') AND has_table_privilege(c.oid,'SELECT')
            AND NOT pg_is_other_temp_schema(n.oid) AND c.relkind IN ('r','p','v','m','f')
        ORDER BY n.nspname, c.relname
    "#,
            &[],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| CompletionTable {
            schema: Some(row.get(0)),
            name: row.get(1),
            columns: row.get(2),
        })
        .collect())
}

pub(crate) fn list_sqlite_completions(
    connection: &rusqlite::Connection,
) -> rusqlite::Result<Vec<CompletionTable>> {
    let mut statement = connection.prepare(
        "
        SELECT m.name, a.name FROM sqlite_schema m JOIN pragma_table_xinfo(m.name) a
        WHERE m.type IN ('table','view') AND substr(m.name,1,7) <> 'sqlite_' ORDER BY m.name, a.cid
    ",
    )?;
    let mut tables = BTreeMap::<String, Vec<String>>::new();
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    for row in rows {
        let (name, column) = row?;
        tables.entry(name).or_default().push(column);
    }
    Ok(tables
        .into_iter()
        .map(|(name, columns)| CompletionTable {
            schema: None,
            name,
            columns,
        })
        .collect())
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CatalogError {
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error("The database object is no longer accessible.")]
    Inaccessible,
    #[error("Unsupported preview column or value.")]
    InvalidFilter,
    #[error("The selected object does not contain rows.")]
    NotRelation,
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}

pub(crate) fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

pub(crate) fn pg_qualified(object: &ObjectRef) -> Result<String, CatalogError> {
    let schema = object.schema.as_deref().ok_or(CatalogError::Inaccessible)?;
    Ok(format!(
        "{}.{}",
        quote_identifier(schema),
        quote_identifier(&object.name)
    ))
}

pub(crate) async fn list_pg_objects(
    client: &impl GenericClient,
) -> Result<Vec<ObjectRef>, CatalogError> {
    let rows = client.query(r#"
        WITH namespaces AS (
            SELECT oid, nspname::text AS name FROM pg_namespace
            WHERE has_schema_privilege(oid, 'USAGE') AND NOT pg_is_other_temp_schema(oid)
        )
        SELECT current_database()::text, NULL::text AS schema, n.name, 'schema' AS kind,
               NULL::text AS identity FROM namespaces n
        UNION ALL
        SELECT current_database()::text, n.name, c.relname::text,
               CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materializedView' ELSE 'table' END,
               NULL::text
        FROM namespaces n JOIN pg_class c ON c.relnamespace = n.oid
        WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
            AND has_table_privilege(c.oid, 'SELECT')
        UNION ALL
        SELECT current_database()::text, n.name, p.proname::text, 'function',
               pg_get_function_identity_arguments(p.oid)
        FROM namespaces n JOIN pg_proc p ON p.pronamespace = n.oid
        WHERE p.prokind IN ('f','p','w') AND has_function_privilege(p.oid, 'EXECUTE')
        ORDER BY schema NULLS FIRST, name, kind, identity
    "#, &[]).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let kind = match row.get::<_, &str>(3) {
                "schema" => ObjectKind::Schema,
                "view" => ObjectKind::View,
                "materializedView" => ObjectKind::MaterializedView,
                "function" => ObjectKind::Function,
                _ => ObjectKind::Table,
            };
            ObjectRef {
                catalog: row.get(0),
                schema: row.get(1),
                name: row.get(2),
                kind,
                identity: row.get(4),
            }
        })
        .collect())
}

async fn pg_relation(
    client: &impl GenericClient,
    object: &ObjectRef,
) -> Result<(u32, i8), CatalogError> {
    let schema = object.schema.as_deref().ok_or(CatalogError::Inaccessible)?;
    let row = client
        .query_opt(
            r#"
        SELECT c.oid, c.relkind FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE current_database()::text = $1 AND n.nspname::text = $2 AND c.relname::text = $3
            AND has_schema_privilege(n.oid,'USAGE') AND has_table_privilege(c.oid,'SELECT')
            AND c.relkind IN ('r','p','v','m','f')
    "#,
            &[&object.catalog, &schema, &object.name],
        )
        .await?
        .ok_or(CatalogError::Inaccessible)?;
    Ok((row.get(0), row.get(1)))
}

pub(crate) async fn describe_pg_object(
    client: &impl GenericClient,
    object: &ObjectRef,
) -> Result<ObjectDetail, CatalogError> {
    match object.kind {
        ObjectKind::Schema => {
            return Ok(ObjectDetail::definition(Some(format!(
                "CREATE SCHEMA {};",
                quote_identifier(&object.name)
            ))))
        }
        ObjectKind::Function => {
            let row = client.query_opt(r#"
                SELECT pg_get_functiondef(p.oid) FROM pg_proc p
                JOIN pg_namespace n ON n.oid = p.pronamespace
                WHERE current_database()::text = $1 AND n.nspname::text = $2 AND p.proname::text = $3
                    AND pg_get_function_identity_arguments(p.oid) = $4
                    AND p.prokind IN ('f','p','w') AND has_schema_privilege(n.oid, 'USAGE')
                    AND has_function_privilege(p.oid, 'EXECUTE')
            "#, &[&object.catalog, &object.schema, &object.name, &object.identity]).await?
                .ok_or(CatalogError::Inaccessible)?;
            return Ok(ObjectDetail::definition(Some(row.get(0))));
        }
        _ => {}
    }
    let (oid, kind) = pg_relation(client, object).await?;
    let editable = object.kind == ObjectKind::Table && matches!(kind as u8, b'r' | b'p');
    let rows = client
        .query(
            r#"
        SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull,
               pg_get_expr(d.adbin, d.adrelid), p.position, a.attidentity, a.attgenerated,
               format_type(a.atttypid, NULL)
        FROM pg_attribute a
        LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
        LEFT JOIN LATERAL (
            SELECT k.position FROM pg_index i, unnest(i.indkey) WITH ORDINALITY AS k(num, position)
            WHERE i.indrelid = a.attrelid AND i.indisprimary AND k.num = a.attnum
        ) p ON true
        WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped
        ORDER BY a.attnum
    "#,
            &[&oid],
        )
        .await?;
    let mut columns = Vec::with_capacity(rows.len());
    let mut definitions = Vec::with_capacity(rows.len());
    for row in rows {
        let identity: i8 = row.get(5);
        let generated: i8 = row.get(6);
        let column = ColumnDetail {
            name: row.get(0),
            database_type: row.get(1),
            nullable: row.get(2),
            default_expression: row.get(3),
            primary_key_position: row.get(4),
            writable: editable && identity == 0 && generated == 0,
            generated: identity != 0 || generated != 0,
            binding_type: row.get(7),
        };
        let mut ddl = format!(
            "{} {}",
            quote_identifier(&column.name),
            column.database_type
        );
        if identity != 0 {
            let mode = if identity == b'a' as i8 {
                "ALWAYS"
            } else {
                "BY DEFAULT"
            };
            ddl.push_str(&format!(" GENERATED {mode} AS IDENTITY"));
        } else if let Some(default) = &column.default_expression {
            if generated != 0 {
                let storage = if generated == b'v' as i8 {
                    "VIRTUAL"
                } else {
                    "STORED"
                };
                ddl.push_str(&format!(" GENERATED ALWAYS AS ({default}) {storage}"));
            } else {
                ddl.push_str(&format!(" DEFAULT {default}"));
            }
        }
        if !column.nullable {
            ddl.push_str(" NOT NULL");
        }
        definitions.push(ddl);
        columns.push(column);
    }
    let identity_columns = if editable {
        client.query_opt(
            r#"
            SELECT array_agg(a.attname::text ORDER BY k.pos)
            FROM pg_index i CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(num,pos)
            LEFT JOIN pg_attribute a ON a.attrelid=i.indrelid AND a.attnum=k.num
            WHERE i.indrelid=$1 AND i.indisunique AND i.indisvalid AND i.indimmediate
              AND i.indpred IS NULL AND i.indexprs IS NULL AND k.pos <= i.indnkeyatts
            GROUP BY i.indexrelid, i.indisprimary HAVING bool_and(coalesce(a.attnotnull,false))
            ORDER BY i.indisprimary DESC, count(*), i.indexrelid LIMIT 1
            "#, &[&oid],
        ).await?.map(|row| row.get(0)).unwrap_or_default()
    } else { Vec::new() };
    let indexes = client
        .query(
            r#"
        SELECT c.relname::text, pg_get_indexdef(i.indexrelid)
        FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
        WHERE i.indrelid = $1 ORDER BY c.relname
    "#,
            &[&oid],
        )
        .await?
        .into_iter()
        .map(|row| ObjectDefinition {
            name: row.get(0),
            ddl: row.get(1),
        })
        .collect();
    let constraints = client
        .query(
            r#"
        SELECT c.conname::text, pg_get_constraintdef(c.oid), n.nspname::text, p.relname::text,
               ARRAY(SELECT a.attname::text FROM unnest(c.conkey) WITH ORDINALITY AS k(num, pos)
                    JOIN pg_attribute a ON a.attrelid=c.conrelid AND a.attnum=k.num ORDER BY k.pos),
               ARRAY(SELECT a.attname::text FROM unnest(c.confkey) WITH ORDINALITY AS k(num, pos)
                    JOIN pg_attribute a ON a.attrelid=c.confrelid AND a.attnum=k.num ORDER BY k.pos)
        FROM pg_constraint c LEFT JOIN pg_class p ON p.oid=c.confrelid
        LEFT JOIN pg_namespace n ON n.oid=p.relnamespace
        WHERE c.conrelid=$1 ORDER BY c.conname
    "#,
            &[&oid],
        )
        .await?;
    let mut foreign_keys = Vec::new();
    for row in constraints {
        let name: String = row.get(0);
        definitions.push(format!(
            "CONSTRAINT {} {}",
            quote_identifier(&name),
            row.get::<_, String>(1)
        ));
        if let Some(target_name) = row.get::<_, Option<String>>(3) {
            foreign_keys.push(ForeignKey {
                name,
                columns: row.get(4),
                target: ObjectRef {
                    catalog: object.catalog.clone(),
                    schema: row.get(2),
                    name: target_name,
                    kind: ObjectKind::Table,
                    identity: None,
                },
                target_columns: row.get(5),
            });
        }
    }
    let qualified = pg_qualified(object)?;
    let ddl = if kind == b'v' as i8 || kind == b'm' as i8 {
        let view: String = client
            .query_one("SELECT pg_get_viewdef($1::oid)", &[&oid])
            .await?
            .get(0);
        let keyword = if kind == b'v' as i8 {
            "VIEW"
        } else {
            "MATERIALIZED VIEW"
        };
        format!("CREATE {keyword} {qualified} AS {}", view.trim_end())
    } else {
        format!(
            "CREATE TABLE {qualified} (\n  {}\n);",
            definitions.join(",\n  ")
        )
    };
    Ok(ObjectDetail {
        ddl: Some(ddl),
        columns,
        indexes,
        triggers: Vec::new(),
        foreign_keys,
        editable,
        identity_columns,
    })
}

pub(crate) fn sql_filter_text(value: &Value) -> Result<Option<String>, CatalogError> {
    Ok(match value {
        Value::Null => None,
        Value::Text(value)
        | Value::Decimal(value)
        | Value::IntegerText(value)
        | Value::DateTime(value) => Some(value.clone()),
        Value::Boolean(value) => Some(value.to_string()),
        Value::Integer(value) => Some(value.to_string()),
        Value::Float(value) => Some(value.to_string()),
        Value::Json(value) => Some(value.to_string()),
        Value::Binary(value) => Some(format!(
            "\\x{}",
            value
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        )),
        _ => return Err(CatalogError::InvalidFilter),
    })
}

pub(crate) async fn pg_preview_sql(
    client: &impl GenericClient,
    request: &BrowseSpec,
) -> Result<(String, Vec<Option<String>>), CatalogError> {
    let object = &request.object;
    if !matches!(
        object.kind,
        ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
    ) {
        return Err(CatalogError::NotRelation);
    }
    let detail = describe_pg_object(client, object).await?;
    let mut clauses = Vec::with_capacity(request.filters.len());
    let mut values = Vec::with_capacity(request.filters.len());
    for filter in &request.filters {
        let column = detail
            .columns
            .iter()
            .find(|column| column.name == filter.column)
            .ok_or(CatalogError::InvalidFilter)?;
        let column_name = quote_identifier(&column.name);
        values.push(sql_filter_text(&filter.value)?);
        clauses.push(format!(
            "{column_name} IS NOT DISTINCT FROM (${}::text::{})",
            values.len(),
            column.database_type
        ));
    }

    let mut sorts = Vec::new();
    for sort in &request.sort {
        let column = detail
            .columns
            .iter()
            .find(|column| column.name == sort.column)
            .ok_or(CatalogError::InvalidFilter)?;
        sorts.push(format!(
            "{} {}",
            quote_identifier(&column.name),
            if sort.descending { "DESC" } else { "ASC" }
        ));
    }
    let mut primary_key: Vec<_> = detail
        .columns
        .iter()
        .filter(|column| column.primary_key_position.is_some())
        .collect();
    primary_key.sort_by_key(|column| column.primary_key_position);
    for column in primary_key {
        if !request.sort.iter().any(|sort| sort.column == column.name) {
            sorts.push(quote_identifier(&column.name));
        }
    }
    let mut sql = format!("SELECT * FROM {}", pg_qualified(object)?);
    if !clauses.is_empty() {
        sql.push_str(&format!(" WHERE {}", clauses.join(" AND ")));
    }
    if !sorts.is_empty() {
        sql.push_str(&format!(" ORDER BY {}", sorts.join(", ")));
    }
    Ok((sql, values))
}

pub(crate) async fn browse_pg_rows(
    client: &impl GenericClient,
    request: &BrowseSpec,
    start: usize,
    limit: usize,
) -> Result<BrowsePage, CatalogError> {
    let limit = limit.clamp(1, 1_000);
    let (mut sql, values) = pg_preview_sql(client, request).await?;
    sql.push_str(&format!(" LIMIT {} OFFSET {start}", limit + 1));
    let params: Vec<&(dyn ToSql + Sync)> = values.iter().map(|value| value as _).collect();
    let mut result = execute_postgres_query_with_params(client, &sql, &params).await?;
    let has_next = result.rows.len() > limit;
    result.rows.truncate(limit);
    result.metadata.row_count = result.rows.len();
    Ok(BrowsePage {
        result,
        start,
        next_offset: has_next.then(|| start + limit),
    })
}

pub(crate) fn describe_sqlite_table(
    connection: &rusqlite::Connection,
    name: &str,
) -> rusqlite::Result<ObjectDetail> {
    use rusqlite::OptionalExtension;

    let ddl = connection
        .query_row(
            "SELECT sql FROM main.sqlite_schema WHERE name=?1 AND type IN ('table','view')",
            [name],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let editable = connection.query_row(
        "SELECT type='table' AND substr(name,1,7)<>'sqlite_' FROM pragma_table_list WHERE schema='main' AND name=?1",
        [name], |row| row.get::<_, bool>(0),
    ).optional()?.unwrap_or(false);
    let mut trigger_statement = connection.prepare(
        "SELECT name, sql FROM main.sqlite_schema WHERE tbl_name=?1 AND type='trigger' ORDER BY name",
    )?;
    let triggers = trigger_statement
        .query_map([name], |row| {
            Ok(ObjectDefinition {
                name: row.get(0)?,
                ddl: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut column_statement = connection.prepare(
        "SELECT name, type, [notnull], dflt_value, pk, hidden FROM pragma_table_xinfo(?1,'main') ORDER BY cid",
    )?;
    let mut columns = column_statement
        .query_map([name], |row| {
            let pk: i64 = row.get(4)?;
            let database_type: String = row.get(1)?;
            let hidden: i64 = row.get(5)?;
            Ok(ColumnDetail {
                name: row.get(0)?,
                database_type: database_type.clone(),
                nullable: !row.get::<_, bool>(2)?,
                default_expression: row.get(3)?,
                primary_key_position: (pk > 0).then_some(pk),
                writable: editable && hidden == 0,
                generated: hidden != 0,
                binding_type: database_type,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut identity_columns = Vec::new();
    if editable {
        let mut indexes = connection.prepare(
            "SELECT name, origin FROM pragma_index_list(?1,'main')
             WHERE [unique]=1 AND partial=0 ORDER BY origin='pk' DESC, seq",
        )?;
        let indexes = indexes.query_map([name], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_primary_index = indexes.iter().any(|(_, origin)| origin == "pk");
        if !has_primary_index {
            if let Some(rowid) = columns.iter_mut().find(|column|
                column.primary_key_position == Some(1) && column.database_type.eq_ignore_ascii_case("INTEGER")) {
                rowid.nullable = false;
                rowid.writable = false;
                rowid.generated = true;
                identity_columns.push(rowid.name.clone());
            }
        }
        if identity_columns.is_empty() {
            let mut statement = connection.prepare(
                "SELECT name FROM pragma_index_xinfo(?1,'main') WHERE key=1 ORDER BY seqno",
            )?;
            for (index, _) in indexes {
                let key = statement.query_map([index], |row| row.get::<_, Option<String>>(0))?
                    .collect::<rusqlite::Result<Option<Vec<_>>>>()?;
                if let Some(key) = key.filter(|key| !key.is_empty() && key.iter().all(|name|
                    columns.iter().any(|column| column.name == *name && !column.nullable))) {
                    identity_columns = key;
                    break;
                }
            }
        }
    }
    let mut fk_statement = connection.prepare(
        "SELECT id, seq, [table], [from], [to] FROM pragma_foreign_key_list(?1,'main') ORDER BY id, seq",
    )?;
    let mut keys = BTreeMap::new();
    let rows = fk_statement.query_map([name], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
        ))
    })?;
    for row in rows {
        let (id, position, target_name, column, referenced) = row?;
        let referenced = match referenced {
            Some(referenced) => referenced,
            None => connection.query_row(
                "SELECT name FROM pragma_table_info(?1) WHERE pk=?2",
                (&target_name, position + 1),
                |row| row.get(0),
            )?,
        };
        let key = keys.entry(id).or_insert_with(|| ForeignKey {
            name: format!("Foreign key {}", id + 1),
            target: ObjectRef {
                catalog: "main".into(),
                schema: None,
                name: target_name,
                kind: ObjectKind::Table,
                identity: None,
            },
            columns: Vec::new(),
            target_columns: Vec::new(),
        });
        key.columns.push(column);
        key.target_columns.push(referenced);
    }
    Ok(ObjectDetail {
        ddl,
        columns,
        indexes: Vec::new(),
        triggers,
        foreign_keys: keys.into_values().collect(),
        editable,
        identity_columns,
    })
}

pub(crate) fn sqlite_preview_sql(
    connection: &rusqlite::Connection,
    request: &BrowseSpec,
) -> Result<(String, Vec<rusqlite::types::Value>), CatalogError> {
    use rusqlite::types::Value as SqliteValue;

    let object = &request.object;
    if object.catalog != "main" || !matches!(object.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(CatalogError::NotRelation);
    }
    let detail = describe_sqlite_table(connection, &object.name)?;
    if detail.ddl.is_none() {
        return Err(CatalogError::Inaccessible);
    }
    let mut predicates = Vec::new();
    let mut parameters = Vec::new();
    for filter in &request.filters {
        if !detail
            .columns
            .iter()
            .any(|column| column.name == filter.column)
        {
            return Err(CatalogError::InvalidFilter);
        }
        predicates.push(format!("{} IS ?", quote_identifier(&filter.column)));
        parameters.push(match &filter.value {
            Value::Null => SqliteValue::Null,
            Value::Integer(value) => SqliteValue::Integer(*value),
            Value::IntegerText(value) => {
                SqliteValue::Integer(value.parse().map_err(|_| CatalogError::InvalidFilter)?)
            }
            Value::Float(value) => SqliteValue::Real(*value),
            Value::Boolean(value) => SqliteValue::Integer(i64::from(*value)),
            Value::Binary(value) => SqliteValue::Blob(value.clone()),
            value => SqliteValue::Text(sql_filter_text(value)?.ok_or(CatalogError::InvalidFilter)?),
        });
    }
    let mut order = Vec::new();
    for sort in &request.sort {
        if !detail
            .columns
            .iter()
            .any(|column| column.name == sort.column)
        {
            return Err(CatalogError::InvalidFilter);
        }
        order.push(format!(
            "{} {}",
            quote_identifier(&sort.column),
            if sort.descending { "DESC" } else { "ASC" }
        ));
    }
    let mut key: Vec<_> = detail
        .columns
        .iter()
        .filter(|column| column.primary_key_position.is_some())
        .collect();
    key.sort_by_key(|column| column.primary_key_position);
    for column in key {
        if !request.sort.iter().any(|sort| sort.column == column.name) {
            order.push(quote_identifier(&column.name));
        }
    }
    let mut sql = format!("SELECT * FROM main.{}", quote_identifier(&object.name));
    if !predicates.is_empty() {
        sql.push_str(&format!(" WHERE {}", predicates.join(" AND ")));
    }
    if !order.is_empty() {
        sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
    }
    Ok((sql, parameters))
}

pub(crate) fn browse_sqlite_rows(
    connection: &rusqlite::Connection,
    request: &BrowseSpec,
    start: usize,
    limit: usize,
) -> Result<BrowsePage, CatalogError> {
    use crate::connectors::sqlite::SqliteConnector;
    let limit = limit.clamp(1, 1_000);
    let (mut sql, parameters) = sqlite_preview_sql(connection, request)?;
    sql.push_str(&format!(" LIMIT {} OFFSET {start}", limit + 1));
    let mut result =
        SqliteConnector::execute_sqlite_query_with_params(connection, &sql, &parameters)?;
    let has_next = result.rows.len() > limit;
    result.rows.truncate(limit);
    result.metadata.row_count = result.rows.len();
    Ok(BrowsePage {
        result,
        start,
        next_offset: has_next.then(|| start + limit),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::required_env;

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL fixture"]
    async fn catalog_navigation_pg() {
        let config = required_env("DBVERSE_TEST_PG_URL")
            .parse::<tokio_postgres::Config>()
            .unwrap();
        let tls = crate::transport::tls_client(false, None).unwrap();
        let (mut client, connection) = config
            .connect(tokio_postgres_rustls::MakeRustlsConnect::new(tls))
            .await
            .unwrap();
        let _driver = tokio::spawn(connection);
        let transaction = client.transaction().await.unwrap();
        transaction
            .batch_execute(
                r#"
            create schema "case one";
            create schema "case two";
            create table "case one"."same""name"(id int primary key);
            create table "case two"."same""name"(id int, region text, primary key (id,region));
            create table "case two".children(a int, b text,
                foreign key (a,b) references "case two"."same""name"(id,region));
            create index child_index on "case two".children (a);
            create view "case two".child_view as select a from "case two".children;
            create function "case two".label(id int) returns text language sql as 'select id::text';
            insert into "case two"."same""name" values (1,'east'), (2,'east'), (3,'west');
        "#,
            )
            .await
            .unwrap();
        let objects = list_pg_objects(&transaction).await.unwrap();
        let matches = objects
            .iter()
            .filter(|object| object.name == "same\"name")
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 2);
        let parent = matches
            .into_iter()
            .find(|object| object.schema.as_deref() == Some("case two"))
            .unwrap();
        let child = objects
            .iter()
            .find(|object| {
                object.name == "children" && object.schema.as_deref() == Some("case two")
            })
            .unwrap();
        let detail = describe_pg_object(&transaction, child).await.unwrap();
        assert!(detail.ddl.as_deref().unwrap().contains("FOREIGN KEY"));
        assert_eq!(detail.indexes[0].name, "child_index");
        assert_eq!(detail.foreign_keys[0].columns, ["a", "b"]);
        assert_eq!(detail.foreign_keys[0].target, *parent);
        let related = browse_pg_rows(
            &transaction,
            &BrowseSpec {
                object: detail.foreign_keys[0].target.clone(),
                sort: Vec::new(),
                filters: vec![
                    Filter {
                        column: detail.foreign_keys[0].target_columns[0].clone(),
                        value: Value::Integer(3),
                    },
                    Filter {
                        column: detail.foreign_keys[0].target_columns[1].clone(),
                        value: Value::Text("west".into()),
                    },
                ],
            },
            0,
            100,
        )
        .await
        .unwrap();
        assert_eq!(
            related.result.rows,
            vec![vec![Value::Integer(3), Value::Text("west".into())]]
        );
        let page = browse_pg_rows(
            &transaction,
            &BrowseSpec {
                object: parent.clone(),
                sort: vec![SortKey {
                    column: "id".into(),
                    descending: true,
                }],
                filters: vec![Filter {
                    column: "region".into(),
                    value: Value::Text("east".into()),
                }],
            },
            0,
            1,
        )
        .await
        .unwrap();
        assert_eq!(page.result.rows[0][0], Value::Integer(2));
        assert_eq!(page.next_offset, Some(1));
        for name in ["child_view", "label"] {
            let object = objects
                .iter()
                .find(|object| object.name == name && object.schema.as_deref() == Some("case two"))
                .unwrap();
            assert!(describe_pg_object(&transaction, object)
                .await
                .unwrap()
                .ddl
                .is_some());
        }
        transaction.rollback().await.unwrap();
    }

    #[test]
    fn catalog_navigation_sqlite() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "
            create table parent(a integer, b text, primary key(a,b));
            create table child(x integer, y text, foreign key(x,y) references parent);
            create trigger child_insert after insert on child begin select 1; end;
            insert into parent values (1, 'a'), (1, 'b');
        ",
            )
            .unwrap();
        let detail = describe_sqlite_table(&connection, "child").unwrap();
        assert!(detail.ddl.as_deref().unwrap().starts_with("CREATE TABLE"));
        assert_eq!(detail.triggers[0].name, "child_insert");
        assert!(detail.triggers[0].ddl.contains("CREATE TRIGGER"));
        assert_eq!(detail.foreign_keys[0].columns, ["x", "y"]);
        assert_eq!(detail.foreign_keys[0].target_columns, ["a", "b"]);
        let page = browse_sqlite_rows(
            &connection,
            &BrowseSpec {
                object: detail.foreign_keys[0].target.clone(),
                sort: Vec::new(),
                filters: vec![
                    Filter {
                        column: "a".into(),
                        value: Value::Integer(1),
                    },
                    Filter {
                        column: "b".into(),
                        value: Value::Text("b".into()),
                    },
                ],
            },
            0,
            100,
        )
        .unwrap();
        assert_eq!(
            page.result.rows,
            vec![vec![Value::Integer(1), Value::Text("b".into())]]
        );
    }
}
