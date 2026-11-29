use arrow_array::{Array, RecordBatch};
use arrow_schema::DataType;
use futures::TryStreamExt;
use lancedb::query::{ExecutableQuery, QueryBase};
use serde::{Deserialize, Serialize};

use crate::result_model::{ResultColumn, ResultMetadata, ResultSet, Value, ValueType};

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, sync::Arc};

    use arrow_array::{types::Float32Type, FixedSizeListArray, Int64Array, StringArray};

    use super::*;

    #[tokio::test]
    async fn lance_inspection() {
        use arrow_array::StructArray;
        use arrow_schema::Field;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_str().unwrap();
        let db = lancedb::connect(path).execute().await.unwrap();
        let vectors = FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>([
            Some([Some(0.0); 6]), Some([Some(2.0); 6]), Some([Some(3.0); 6]),
        ], 6);
        let info = StructArray::from(vec![(
            Arc::new(Field::new("label", DataType::Utf8, false)),
            Arc::new(StringArray::from(vec!["first", "second", "third"])) as Arc<dyn Array>,
        )]);
        write_rows(&db, "inspection", RecordBatch::try_from_iter([
            ("id", Arc::new(Int64Array::from(vec![1, 2, 3])) as Arc<dyn Array>),
            ("category", Arc::new(StringArray::from(vec!["other", "team's", "team's"])) as Arc<dyn Array>),
            ("info", Arc::new(info) as Arc<dyn Array>),
            ("vector", Arc::new(vectors) as Arc<dyn Array>),
        ]).unwrap()).await;
        let filters = vec![LanceFilter { field: "category".into(), operator: LanceFilterOp::Eq, value: "team's".into() }];
        let mut browse = page_request(path, "inspection", 0);
        browse.filters = filters.clone();
        let (description, rows) = query_lancedb_dataset(browse).await.unwrap();
        assert_eq!(description.row_count, 2);
        assert_eq!(rows.rows[0][0], Value::Integer(2));
        assert_eq!(rows.rows[0][2], Value::Json(serde_json::json!({"label":"second"})));
        assert_eq!(rows.rows[0][3], Value::Vector(vec![2.0; 6]));
        let searched = search_lancedb(LanceSearchRequest {
            path: path.into(), table: "inspection".into(), vector_field: "vector".into(),
            vector: vec![0.0; 6], top_k: 3, filters,
        }).await.unwrap();
        assert_eq!(searched.rows.len(), 2);
        assert_eq!(searched.rows[0][0], Value::Integer(2));
        let catalog = describe_lance_dataset(path, "inspection").await.unwrap();
        assert!(catalog.fields.iter().any(|field| field.name == "category" && field.filterable));
    }

    async fn write_rows(db: &lancedb::Connection, name: &str, batch: RecordBatch) {
        let schema = batch.schema();
        if batch.num_rows() == 0 {
            db.create_empty_table(name, schema).execute().await.unwrap();
        } else {
            db.create_table(name, batch).execute().await.unwrap();
        }
    }

    #[tokio::test]
    async fn lance_page_boundaries() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_str().unwrap();
        let db = lancedb::connect(path).execute().await.unwrap();
        for (name, size) in [("large", 101), ("empty", 0)] {
            let ids = Arc::new(Int64Array::from_iter_values(0..size));
            write_rows(&db, name, RecordBatch::try_from_iter([("id", ids as _)]).unwrap()).await;
        }
        let mut ids = HashSet::new();
        for (offset, size) in [(0, 50), (50, 50), (100, 1)] {
            let (info, page) = query_lancedb_dataset(page_request(path, "large", offset))
                .await.unwrap();
            assert_eq!(info.row_count, 101);
            assert_eq!(page.rows.len(), size);
            for row in page.rows {
                let [Value::Integer(id)] = row.as_slice() else {
                    panic!("expected integer IDs");
                };
                assert!(ids.insert(*id));
            }
        }
        assert_eq!(ids, (0_i64..101).collect::<HashSet<_>>());
        let (info, page) = query_lancedb_dataset(page_request(path, "empty", 0)).await.unwrap();
        assert_eq!(info.row_count, 0);
        assert!(page.rows.is_empty());
    }

    fn page_request(path: &str, name: &str, offset: usize) -> LanceDbQueryRequest {
        LanceDbQueryRequest {
            path: path.into(),
            table: name.into(),
            offset,
            limit: 50,
            sort_column: None,
            sort_direction: None,
            filters: Vec::new(),
        }
    }

    #[tokio::test]
    async fn lance_vector_field() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_str().unwrap();
        let db = lancedb::connect(path).execute().await.unwrap();
        let list = |values: [f32; 2]| -> Arc<dyn Array> {
            Arc::new(FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>(
                values.map(|x| Some([Some(x), Some(0.0)])), 2,
            ))
        };
        let data = RecordBatch::try_from_iter([
            ("id", Arc::new(Int64Array::from(vec![1, 2])) as Arc<dyn Array>),
            ("first_vector", list([0.0, 5.0])),
            ("second_vector", list([5.0, 0.0])),
        ]).unwrap();
        write_rows(&db, "vectors", data).await;
        let mut request = LanceSearchRequest {
            path: path.into(),
            table: "vectors".into(),
            vector_field: "first_vector".into(),
            vector: vec![0.0, 0.0],
            top_k: 1,
            filters: Vec::new(),
        };
        for (field, id) in [("first_vector", 1), ("second_vector", 2)] {
            request.vector_field = field.into();
            let result = search_lancedb(request.clone()).await.unwrap();
            assert_eq!(result.rows[0][0], Value::Integer(id));
        }
        request.top_k = 2;
        assert_eq!(search_lancedb(request.clone()).await.unwrap().rows.len(), 2);
        for field in ["unknown", "id"] {
            request.vector_field = field.into();
            assert!(search_lancedb(request.clone()).await.unwrap_err().to_string().contains(field));
        }
        request.vector_field = "first_vector".into();
        request.vector.pop();
        assert!(search_lancedb(request).await.unwrap_err().to_string().contains("dimension"));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanceDbDatasetInfo {
    pub name: String,
    pub column_names: Vec<String>,
    pub column_types: Vec<String>,
    pub row_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanceDbQueryRequest {
    pub path: String,
    pub table: String,
    pub offset: usize,
    pub limit: usize,
    pub sort_column: Option<String>,
    pub sort_direction: Option<String>,
    #[serde(default)]
    pub filters: Vec<LanceFilter>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanceSearchRequest {
    pub path: String,
    pub table: String,
    pub vector_field: String,
    pub vector: Vec<f32>,
    pub top_k: usize,
    #[serde(default)]
    pub filters: Vec<LanceFilter>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanceFilter {
    field: String,
    operator: LanceFilterOp,
    value: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum LanceFilterOp { Eq, Ne, Lt, Le, Gt, Ge, IsNull, IsNotNull }

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LanceDatasetDetails {
    fields: Vec<LanceField>,
    indexes: Vec<LanceIndex>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LanceField {
    name: String,
    database_type: String,
    dimension: Option<i32>,
    filterable: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LanceIndex {
    name: String,
    kind: String,
    columns: Vec<String>,
}

pub(crate) async fn describe_lance_dataset(path: &str, table: &str)
    -> Result<LanceDatasetDetails, lancedb::Error> {
    let database = lancedb::connect(path).execute().await?;
    let table = database.open_table(table).execute().await?;
    let schema = table.schema().await?;
    let fields = schema.fields().iter().map(|field| LanceField {
        name: field.name().clone(),
        database_type: field.data_type().to_string(),
        dimension: vector_dimension(field.data_type()),
        filterable: filterable(field.data_type()),
    }).collect();
    let indexes = table.list_indices().await?.into_iter().map(|index| LanceIndex {
        name: index.name,
        kind: format!("{:?}", index.index_type),
        columns: index.columns,
    }).collect();
    Ok(LanceDatasetDetails { fields, indexes })
}

fn filterable(ty: &DataType) -> bool {
    matches!(ty, DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View | DataType::Boolean
        | DataType::Date32 | DataType::Date64 | DataType::Timestamp(_, _))
        || ty.is_numeric()
}

pub(crate) fn lance_filter_sql(schema: &arrow_schema::Schema, filters: &[LanceFilter])
    -> Result<Option<String>, lancedb::Error> {
    use LanceFilterOp::*;
    let mut clauses = Vec::with_capacity(filters.len());
    for filter in filters {
        let invalid = |message| lancedb::Error::InvalidInput {
            message: format!("Filter on `{}`: {message}", filter.field),
        };
        let field = schema.field_with_name(&filter.field).map_err(|_| invalid("column is missing"))?;
        let field_type = field.data_type();
        if !filterable(field_type) { return Err(invalid("column is not a supported scalar")); }
        let identifier = format!("`{}`", field.name().replace('`', "``"));
        let operator = match filter.operator {
            IsNull | IsNotNull => {
                let operator = if matches!(filter.operator, IsNull) { "IS NULL" } else { "IS NOT NULL" };
                clauses.push(format!("{identifier} {operator}"));
                continue;
            }
            Eq => "=", Ne => "!=", Lt => "<", Le => "<=", Gt => ">", Ge => ">=",
        };
        let value = filter.value.as_str();
        let literal = match field_type {
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View =>
                format!("'{}'", value.replace('\'', "''")),
            DataType::Date32 | DataType::Date64 =>
                format!("DATE '{}'", value.replace('\'', "''")),
            DataType::Timestamp(_, _) =>
                format!("TIMESTAMP '{}'", value.replace('\'', "''")),
            DataType::Boolean => value.trim().to_ascii_lowercase().parse::<bool>()
                .map_err(|_| invalid("enter true or false"))?.to_string(),
            ty if ty.is_integer() => value.trim().parse::<i128>()
                .map_err(|_| invalid("enter an integer"))?.to_string(),
            ty if ty.is_floating() => {
                let number = value.trim().parse::<f64>().ok().filter(|number| number.is_finite())
                    .ok_or_else(|| invalid("enter a finite number"))?;
                number.to_string()
            }
            _ => {
                let value = value.trim();
                let unsigned = value.strip_prefix('-').unwrap_or(value);
                let valid = unsigned.chars().any(|character| character.is_ascii_digit())
                    && unsigned.matches('.').count() <= 1
                    && unsigned.chars().all(|character| character.is_ascii_digit() || character == '.');
                if !valid { return Err(invalid("enter a decimal number")); }
                value.to_owned()
            }
        };
        clauses.push(format!("{identifier} {operator} {literal}"));
    }
    Ok((!clauses.is_empty()).then(|| clauses.join(" AND ")))
}

/// List all dataset names in a LanceDB database.
pub async fn list_lancedb_datasets(path: &str) -> Result<Vec<String>, lancedb::Error> {
    let db = lancedb::connect(path).execute().await?;
    let mut names = db.table_names().execute().await?;
    names.sort();
    Ok(names)
}

/// Query a LanceDB dataset with pagination.
pub async fn query_lancedb_dataset(
    request: LanceDbQueryRequest,
) -> Result<(LanceDbDatasetInfo, ResultSet), lancedb::Error> {
    let db = lancedb::connect(&request.path).execute().await?;
    let table = db.open_table(&request.table).execute().await?;

    // Get schema info
    let schema = table.schema().await?;
    let column_names: Vec<String> = schema.fields().iter().map(|f| f.name().to_string()).collect();
    let column_types: Vec<String> = schema
        .fields()
        .iter()
        .map(|f| f.data_type().to_string())
        .collect();

    let filter = lance_filter_sql(&schema, &request.filters)?;
    let total_rows = table.count_rows(filter.clone()).await?;
    let mut query = table.query();
    if let Some(filter) = filter { query = query.only_if(filter); }
    let batches = query
        .offset(request.offset)
        .limit(request.limit)
        .execute()
        .await?
        .try_collect::<Vec<RecordBatch>>()
        .await?;
    let displayed_rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
    let start = if displayed_rows == 0 { 0 } else { request.offset + 1 };
    let end = if displayed_rows == 0 { 0 } else { request.offset + displayed_rows };
    let result_set = record_batches_to_result_set(
        batches,
        Some(format!("Queried dataset `{}`. Showing rows {start}-{end} of {total_rows}.", request.table)),
    );

    let dataset_info = LanceDbDatasetInfo {
        name: request.table.clone(),
        column_names,
        column_types,
        row_count: total_rows,
    };

    Ok((dataset_info, result_set))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanceVectorInfo {
    name: String,
    dimension: i32,
}

fn vector_dimension(data_type: &DataType) -> Option<i32> {
    match data_type {
        DataType::FixedSizeList(item, dimension)
            if matches!(item.data_type(), DataType::Float16 | DataType::Float32 | DataType::Float64) =>
        {
            Some(*dimension)
        }
        _ => None,
    }
}

pub async fn describe_vectors(path: &str, table: &str) -> Result<Vec<LanceVectorInfo>, lancedb::Error> {
    let db = lancedb::connect(path).execute().await?;
    let table = db.open_table(table).execute().await?;
    Ok(table.schema().await?.fields().iter().filter_map(|field| {
        Some(LanceVectorInfo {
            name: field.name().clone(),
            dimension: vector_dimension(field.data_type())?,
        })
    }).collect())
}

pub async fn search_lancedb(
    request: LanceSearchRequest,
) -> Result<ResultSet, lancedb::Error> {
    let db = lancedb::connect(&request.path).execute().await?;
    let table = db
        .open_table(&request.table)
        .execute()
        .await?;
    let schema = table.schema().await?;
    let dimension = schema.field_with_name(&request.vector_field).ok()
        .and_then(|field| vector_dimension(field.data_type()))
        .ok_or_else(|| lancedb::Error::InvalidInput {
            message: format!("Field `{}` is missing or is not a vector column.", request.vector_field),
        })?;
    if request.vector.len() != dimension as usize {
        return Err(lancedb::Error::InvalidInput {
            message: format!(
                "Vector field `{}` requires dimension {dimension}. The embedding has dimension {}.",
                request.vector_field, request.vector.len()
            ),
        });
    }
    let mut query = table.query()
        .nearest_to(request.vector.as_slice())?
        .column(&request.vector_field)
        .limit(request.top_k.clamp(1, 100));
    if let Some(filter) = lance_filter_sql(&schema, &request.filters)? {
        query = query.only_if(filter);
    }
    let batches = query.execute().await?.try_collect::<Vec<RecordBatch>>().await?;

    Ok(record_batches_to_result_set(
        batches,
        Some(format!(
            "Searched `{}` using vector field `{}`.",
            request.table, request.vector_field
        )),
    ))
}

fn record_batches_to_result_set(
    batches: Vec<RecordBatch>,
    notice: Option<String>,
) -> ResultSet {
    let columns = batches
        .first()
        .map(|batch| {
            batch
                .schema()
                .fields()
                .iter()
                .map(|field| ResultColumn {
                    name: field.name().to_string(),
                    value_type: ValueType::DatabaseSpecific,
                    database_type: Some(field.data_type().to_string()),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let rows = batches
        .iter()
        .flat_map(|batch| {
            (0..batch.num_rows()).map(|row_index| {
                batch
                    .columns()
                    .iter()
                    .map(|array| {
                        arrow_value_to_result_value(array.as_ref(), row_index)
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Vec<_>>();

    let row_count = rows.len();

    ResultSet {
        columns,
        rows,
        metadata: ResultMetadata {
            row_count,
            elapsed_ms: None,
            operation_id: None,
            notice,
        },
    }
}

pub(crate) fn arrow_value_to_result_value(array: &dyn Array, row: usize) -> Value {
    use arrow_array::*;
    use DataType as Type;
    if array.is_null(row) { return Value::Null; }

    macro_rules! typed {
        ($array:ty, $convert:expr) => {
            array.as_any().downcast_ref::<$array>().map(|array| ($convert)(array.value(row)))
                .unwrap_or_else(|| Value::Undecodable(array.data_type().to_string()))
        };
    }

    fn integer_unsigned(value: u64) -> Value {
        i64::try_from(value).map(Value::integer).unwrap_or_else(|_| Value::IntegerText(value.to_string()))
    }

    fn float(value: f64) -> Value {
        if value.is_finite() { Value::Float(value) } else { Value::DatabaseSpecific(value.to_string()) }
    }

    fn text(value: &str) -> Value { Value::Text(value.to_owned()) }

    fn list(values: ArrayRef, vector: bool) -> Value {
        let values: Vec<_> = (0..values.len()).map(|row| arrow_value_to_result_value(values.as_ref(), row)).collect();
        if vector && values.iter().all(|value| matches!(value, Value::Float(_))) {
            return Value::Vector(values.into_iter().filter_map(|value| match value {
                Value::Float(value) => Some(value), _ => None,
            }).collect());
        }
        Value::Json(serde_json::Value::Array(values.iter().map(crate::export::export_value).collect()))
    }

    match array.data_type() {
        Type::Utf8 => typed!(StringArray, text),
        Type::LargeUtf8 => typed!(LargeStringArray, text),
        Type::Utf8View => typed!(StringViewArray, text),
        Type::Float16 => typed!(Float16Array, |value| float(f64::from(value))),
        Type::Float32 => typed!(Float32Array, |value| float(f64::from(value))),
        Type::Float64 => typed!(Float64Array, float),
        Type::Int8 => typed!(Int8Array, |value| Value::integer(i64::from(value))),
        Type::Int16 => typed!(Int16Array, |value| Value::integer(i64::from(value))),
        Type::Int32 => typed!(Int32Array, |value| Value::integer(i64::from(value))),
        Type::Int64 => typed!(Int64Array, Value::integer),
        Type::UInt8 => typed!(UInt8Array, |value| integer_unsigned(u64::from(value))),
        Type::UInt16 => typed!(UInt16Array, |value| integer_unsigned(u64::from(value))),
        Type::UInt32 => typed!(UInt32Array, |value| integer_unsigned(u64::from(value))),
        Type::UInt64 => typed!(UInt64Array, integer_unsigned),
        Type::Boolean => typed!(BooleanArray, Value::Boolean),
        Type::Binary => typed!(BinaryArray, |value: &[u8]| Value::Binary(value.to_vec())),
        Type::LargeBinary => typed!(LargeBinaryArray, |value: &[u8]| Value::Binary(value.to_vec())),
        Type::FixedSizeBinary(_) => typed!(FixedSizeBinaryArray, |value: &[u8]| Value::Binary(value.to_vec())),
        Type::List(_) => typed!(ListArray, |value| list(value, false)),
        Type::LargeList(_) => typed!(LargeListArray, |value| list(value, false)),
        Type::FixedSizeList(_, _) => typed!(FixedSizeListArray, |value| list(value, vector_dimension(array.data_type()).is_some())),
        Type::Struct(fields) => {
            let Some(values) = array.as_any().downcast_ref::<StructArray>() else {
                return Value::Undecodable(array.data_type().to_string());
            };
            Value::Json(serde_json::Value::Object(fields.iter().zip(values.columns()).map(|(field, array)| {
                (field.name().clone(), crate::export::export_value(&arrow_value_to_result_value(array.as_ref(), row)))
            }).collect()))
        }
        field_type => {
            use arrow_cast::display::{ArrayFormatter, FormatOptions};
            let options = FormatOptions::default();
            let Ok(formatter) = ArrayFormatter::try_new(array, &options) else {
                return Value::Unsupported(field_type.to_string());
            };
            let value = formatter.value(row).to_string();
            if field_type.is_decimal() { Value::Decimal(value) }
            else if field_type.is_temporal() { Value::DateTime(value) }
            else { Value::DatabaseSpecific(value) }
        }
    }
}
