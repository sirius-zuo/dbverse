use arrow_array::{Array, BooleanArray, FixedSizeListArray, Float32Array, Float64Array, Int32Array, Int64Array, RecordBatch, StringArray, UInt32Array, UInt64Array};
use arrow_schema::DataType;
use futures::TryStreamExt;
use lancedb::query::{ExecutableQuery, QueryBase};
use serde::{Deserialize, Serialize};

use crate::result_model::{ResultColumn, ResultMetadata, ResultSet, Value, ValueType};

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, sync::Arc};

    use arrow_array::types::Float32Type;

    use super::*;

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanceSearchRequest {
    pub path: String,
    pub table: String,
    pub vector_field: String,
    pub vector: Vec<f32>,
    pub top_k: usize,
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

    let total_rows = table.count_rows(None).await?;
    let batches = table.query()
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
    let batches = table
        .query()
        .nearest_to(request.vector.as_slice())?
        .column(&request.vector_field)
        .limit(request.top_k)
        .execute()
        .await?
        .try_collect::<Vec<RecordBatch>>()
        .await?;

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

pub(crate) fn arrow_value_to_result_value(array: &dyn Array, row_index: usize) -> Value {
    if array.is_null(row_index) {
        return Value::Null;
    }

    match array.data_type() {
        DataType::LargeUtf8 | DataType::Utf8 => {
            if let Some(str_arr) = array.as_any().downcast_ref::<StringArray>() {
                return Value::Text(str_arr.value(row_index).to_string());
            }
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        DataType::Float32 => {
            if let Some(arr) = array.as_any().downcast_ref::<Float32Array>() {
                return Value::Float(arr.value(row_index) as f64);
            }
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        DataType::Float64 => {
            if let Some(arr) = array.as_any().downcast_ref::<Float64Array>() {
                return Value::Float(arr.value(row_index));
            }
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        DataType::Int32 => {
            if let Some(arr) = array.as_any().downcast_ref::<Int32Array>() {
                return Value::Integer(arr.value(row_index) as i64);
            }
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        DataType::Int64 => {
            if let Some(arr) = array.as_any().downcast_ref::<Int64Array>() {
                return Value::integer(arr.value(row_index));
            }
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        DataType::UInt32 => {
            if let Some(arr) = array.as_any().downcast_ref::<UInt32Array>() {
                return Value::Integer(arr.value(row_index) as i64);
            }
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        DataType::UInt64 => {
            if let Some(arr) = array.as_any().downcast_ref::<UInt64Array>() {
                let value = arr.value(row_index);
                return i64::try_from(value).map(Value::integer)
                    .unwrap_or_else(|_| Value::IntegerText(value.to_string()));
            }
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        DataType::Boolean => {
            if let Some(arr) = array.as_any().downcast_ref::<BooleanArray>() {
                return Value::Boolean(arr.value(row_index));
            }
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        DataType::FixedSizeList(_, _) => {
            if let Some(list_arr) = array.as_any().downcast_ref::<FixedSizeListArray>() {
                let inner = list_arr.value(row_index);
                if let Some(float_arr) = inner.as_any().downcast_ref::<Float32Array>() {
                    return Value::Vector(float_arr.values().to_vec());
                }
            }
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        DataType::LargeList(_) => {
            Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1)))
        }
        _ => Value::DatabaseSpecific(format!("{:?}", array.slice(row_index, 1))),
    }
}
