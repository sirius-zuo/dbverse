use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultSet {
    pub columns: Vec<ResultColumn>,
    pub rows: Vec<Vec<Value>>,
    pub metadata: ResultMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultColumn {
    pub name: String,
    pub value_type: ValueType,
    pub database_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ValueType {
    Null,
    Boolean,
    Integer,
    Float,
    Decimal,
    Text,
    DateTime,
    Json,
    Binary,
    Vector,
    DatabaseSpecific,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub enum Value {
    Null,
    Boolean(bool),
    Integer(i64),
    IntegerText(String),
    Float(f64),
    Decimal(String),
    Text(String),
    DateTime(String),
    Json(serde_json::Value),
    Binary(Vec<u8>),
    Vector(Vec<f64>),
    DatabaseSpecific(String),
    Unsupported(String),
    Undecodable(String),
}

impl Value {
    pub fn integer(value: i64) -> Self {
        const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;
        if (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value) {
            Self::Integer(value)
        } else {
            Self::IntegerText(value.to_string())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResultMetadata {
    pub row_count: usize,
    pub elapsed_ms: Option<u128>,
    pub operation_id: Option<String>,
    pub notice: Option<String>,
}
