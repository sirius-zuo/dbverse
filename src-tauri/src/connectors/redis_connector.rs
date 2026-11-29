use crate::domain::{ConnectionConfig, ConnectionProfile};
use crate::errors::{AppError, AppErrorCategory, AppRuntimeError};
use crate::redis_model::{
    HashField, RedisScanResult, RedisKeyInfo, RedisKeyType, RedisKeyValue,
    RedisResponse, StreamEntry, ZSetEntry,
};
use std::collections::HashMap;
use crate::transport::{connect_stream, ssh_route, tls_client, SshRoute};

struct RedisDriver {
    task: tokio::task::JoinHandle<()>,
    _route: Option<SshRoute>,
}

impl Drop for RedisDriver {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn redis_credentials(username: Option<&str>, password: Option<&str>, db: u8) -> redis::RedisConnectionInfo {
    let password = password.filter(|password| !password.is_empty()).map(str::to_owned);
    redis::RedisConnectionInfo {
        db: i64::from(db),
        username: password.as_ref().and(username).filter(|username| !username.is_empty()).map(str::to_owned),
        password,
        ..Default::default()
    }
}

async fn connect_redis(
    profile: &ConnectionProfile,
    password: Option<&str>,
) -> Result<(redis::aio::MultiplexedConnection, RedisDriver), AppRuntimeError> {
    let ConnectionConfig::Redis { host, port, username, db, tls, .. } = &profile.config else {
        return Err(make_conn_error("Not a Redis profile"));
    };
    let tls = tls.as_ref().map(|config| tls_client(true, config.root_certificate.as_deref()))
        .transpose().map_err(make_conn_error)?;
    let route = ssh_route(profile).await.map_err(make_conn_error)?;
    let stream = connect_stream(route.as_ref(), host, *port, tls).await.map_err(make_conn_error)?;
    let credentials = redis_credentials(username.as_deref(), password, *db);
    let (connection, driver) = redis::aio::MultiplexedConnection::new(&credentials, stream)
        .await.map_err(make_conn_error)?;
    Ok((connection, RedisDriver { task: tokio::spawn(driver), _route: route }))
}

fn make_conn_error(e: impl std::fmt::Display) -> AppRuntimeError {
    AppRuntimeError::User(AppError {
        category: AppErrorCategory::ConnectionFailed,
        message: "Could not connect to Redis.".into(),
        recovery_hint: Some("Check host, port, and credentials.".into()),
        technical_details: Some(e.to_string()),
        operation_id: None,
    })
}

fn make_query_error(e: impl std::fmt::Display) -> AppRuntimeError {
    AppRuntimeError::User(AppError {
        category: AppErrorCategory::QueryError,
        message: "Redis command failed.".into(),
        recovery_hint: None,
        technical_details: Some(e.to_string()),
        operation_id: None,
    })
}

fn redis_value_to_response(value: redis::Value) -> RedisResponse {
    match value {
        redis::Value::Nil => RedisResponse::Nil,
        redis::Value::Int(n) => RedisResponse::Integer { value: n },
        redis::Value::BulkString(bytes) => RedisResponse::BulkString {
            value: String::from_utf8_lossy(&bytes).into_owned(),
        },
        redis::Value::SimpleString(s) => RedisResponse::Status { value: s },
        redis::Value::Okay => RedisResponse::Status { value: "OK".into() },
        redis::Value::Array(items) => RedisResponse::Array {
            value: items.into_iter().map(redis_value_to_response).collect(),
        },
        other => RedisResponse::BulkString {
            value: format!("{other:?}"),
        },
    }
}

pub async fn execute_redis_command(
    profile: &ConnectionProfile,
    password: Option<&str>,
    command: &str,
) -> Result<RedisResponse, AppRuntimeError> {
    let (mut conn, _driver) = connect_redis(profile, password).await?;

    let parts: Vec<&str> = command.split_whitespace().collect();
    if parts.is_empty() {
        return Ok(RedisResponse::Nil);
    }

    let mut cmd = redis::cmd(parts[0]);
    for arg in &parts[1..] {
        cmd.arg(arg);
    }

    let value: redis::Value = cmd.query_async(&mut conn).await.map_err(make_query_error)?;
    Ok(redis_value_to_response(value))
}

pub async fn scan_redis_keys(
    profile: &ConnectionProfile,
    password: Option<&str>,
    pattern: &str,
    cursor: u64,
    count: u32,
) -> Result<RedisScanResult, AppRuntimeError> {
    let (mut conn, _driver) = connect_redis(profile, password).await?;

    let (next_cursor, keys): (u64, Vec<String>) = redis::cmd("SCAN")
        .arg(cursor)
        .arg("MATCH")
        .arg(pattern)
        .arg("COUNT")
        .arg(count)
        .query_async(&mut conn)
        .await
        .map_err(make_query_error)?;

    Ok(RedisScanResult { keys, next_cursor })
}

pub async fn get_redis_key(
    profile: &ConnectionProfile,
    password: Option<&str>,
    key: &str,
) -> Result<RedisKeyInfo, AppRuntimeError> {
    let (mut conn, _driver) = connect_redis(profile, password).await?;

    let type_str: String = redis::cmd("TYPE")
        .arg(key)
        .query_async(&mut conn)
        .await
        .map_err(make_query_error)?;

    if type_str == "none" {
        return Err(AppRuntimeError::User(AppError {
            category: AppErrorCategory::QueryError,
            message: "Key does not exist.".into(),
            recovery_hint: Some("The key may have expired or been deleted.".into()),
            technical_details: None,
            operation_id: None,
        }));
    }

    let key_type = match type_str.as_str() {
        "string" => RedisKeyType::String,
        "hash"   => RedisKeyType::Hash,
        "list"   => RedisKeyType::List,
        "set"    => RedisKeyType::Set,
        "zset"   => RedisKeyType::ZSet,
        "stream" => RedisKeyType::Stream,
        _        => RedisKeyType::Unknown,
    };

    let raw_ttl: i64 = redis::cmd("TTL")
        .arg(key)
        .query_async(&mut conn)
        .await
        .map_err(make_query_error)?;
    let ttl = if raw_ttl >= 0 { Some(raw_ttl) } else { None };

    let value = match key_type {
        RedisKeyType::String => {
            let v: Option<String> = redis::cmd("GET")
                .arg(key)
                .query_async(&mut conn)
                .await
                .map_err(make_query_error)?;
            RedisKeyValue::StringVal { value: v.unwrap_or_default() }
        }
        RedisKeyType::Hash => {
            let map: HashMap<String, String> = redis::cmd("HGETALL")
                .arg(key)
                .query_async(&mut conn)
                .await
                .map_err(make_query_error)?;
            let mut fields: Vec<HashField> = map
                .into_iter()
                .map(|(name, value)| HashField { name, value })
                .collect();
            fields.sort_by(|a, b| a.name.cmp(&b.name));
            RedisKeyValue::HashVal { fields }
        }
        RedisKeyType::List => {
            let items: Vec<String> = redis::cmd("LRANGE")
                .arg(key).arg(0i64).arg(-1i64)
                .query_async(&mut conn)
                .await
                .map_err(make_query_error)?;
            RedisKeyValue::ListVal { items }
        }
        RedisKeyType::Set => {
            let members: Vec<String> = redis::cmd("SMEMBERS")
                .arg(key)
                .query_async(&mut conn)
                .await
                .map_err(make_query_error)?;
            RedisKeyValue::SetVal { members }
        }
        RedisKeyType::ZSet => {
            let flat: Vec<String> = redis::cmd("ZRANGE")
                .arg(key).arg(0i64).arg(-1i64).arg("WITHSCORES")
                .query_async(&mut conn)
                .await
                .map_err(make_query_error)?;
            let entries = flat
                .chunks(2)
                .filter_map(|chunk| {
                    chunk.get(1).and_then(|s| s.parse::<f64>().ok()).map(|score| ZSetEntry {
                        member: chunk[0].clone(),
                        score,
                    })
                })
                .collect();
            RedisKeyValue::ZSetVal { entries }
        }
        RedisKeyType::Stream => {
            let raw: redis::Value = redis::cmd("XRANGE")
                .arg(key).arg("-").arg("+")
                .query_async(&mut conn)
                .await
                .map_err(make_query_error)?;
            RedisKeyValue::StreamVal { entries: parse_stream(raw) }
        }
        RedisKeyType::Unknown => RedisKeyValue::Unknown,
    };

    Ok(RedisKeyInfo { key: key.to_string(), key_type, ttl, value })
}

fn parse_stream(value: redis::Value) -> Vec<StreamEntry> {
    let redis::Value::Array(entries) = value else { return vec![]; };
    entries
        .into_iter()
        .filter_map(|entry| {
            let redis::Value::Array(parts) = entry else { return None; };
            let id = match parts.first() {
                Some(redis::Value::BulkString(b)) => String::from_utf8_lossy(b).into_owned(),
                _ => return None,
            };
            let fields = match parts.get(1) {
                Some(redis::Value::Array(fv)) => fv
                    .chunks(2)
                    .filter_map(|c| {
                        if c.len() < 2 { return None; }
                        let name = match &c[0] {
                            redis::Value::BulkString(b) => String::from_utf8_lossy(b).into_owned(),
                            _ => return None,
                        };
                        let value = match &c[1] {
                            redis::Value::BulkString(b) => String::from_utf8_lossy(b).into_owned(),
                            _ => return None,
                        };
                        Some(HashField { name, value })
                    })
                    .collect(),
                _ => vec![],
            };
            Some(StreamEntry { id, fields })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redis_credentials_preserve_values_and_accept_passwordless_profiles() {
        let auth = redis_credentials(Some("named user"), Some("p@ss word"), 2);
        assert_eq!(auth.db, 2);
        assert_eq!(auth.username.as_deref(), Some("named user"));
        assert_eq!(auth.password.as_deref(), Some("p@ss word"));
        let no_auth = redis_credentials(None, Some(""), 0);
        assert_eq!(no_auth.db, 0);
        assert!(no_auth.password.is_none());
        let legacy = redis_credentials(None, Some("legacy"), 1);
        assert!(legacy.username.is_none());
        assert_eq!(legacy.password.as_deref(), Some("legacy"));
    }
}
