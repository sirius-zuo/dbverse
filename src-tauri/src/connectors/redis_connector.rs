use crate::domain::{ConnectionConfig, ConnectionProfile};
use crate::errors::{AppError, AppErrorCategory, AppRuntimeError};
use crate::redis_model::{
    HashField, RedisChange, RedisEdit, RedisEditResult, RedisScanResult, RedisKeyInfo,
    RedisKeyType, RedisKeyValue, RedisResponse, StreamEntry, ZSetEntry,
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
    key_type: Option<RedisKeyType>,
) -> Result<RedisScanResult, AppRuntimeError> {
    let (mut conn, _driver) = connect_redis(profile, password).await?;

    let mut scan = redis::cmd("SCAN");
    scan.arg(cursor).arg("MATCH").arg(pattern).arg("COUNT").arg(count.max(1));
    if let Some(kind) = key_type {
        let mut typed_scan = scan.clone();
        match typed_scan.arg("TYPE").arg(kind.as_redis()).query_async(&mut conn).await {
            Ok((next_cursor, keys)) => return Ok(RedisScanResult { keys, next_cursor }),
            Err(error) if error.code() == Some("ERR")
                && error.detail().is_some_and(|detail| detail.contains("syntax error")) => {}
            Err(error) => return Err(make_query_error(error)),
        }
    }
    let (next_cursor, mut keys): (u64, Vec<String>) = scan.query_async(&mut conn).await.map_err(make_query_error)?;
    if let Some(kind) = key_type.filter(|_| !keys.is_empty()) {
        let mut pipe = redis::pipe();
        for key in &keys {
            pipe.cmd("TYPE").arg(key);
        }
        let types: Vec<String> = pipe.query_async(&mut conn).await.map_err(make_query_error)?;
        keys = keys.into_iter().zip(types).filter_map(|(key, actual)|
            (actual == kind.as_redis()).then_some(key)).collect();
    }

    Ok(RedisScanResult { keys, next_cursor })
}

// TYPE and the change run together so an expired or retyped key cannot be recreated.
const EDIT_EXISTING: &str = r#"
local key = KEYS[1]
local kind = redis.call('TYPE', key).ok
if kind == 'none' then return redis.error_reply('ERR Key expired or was deleted') end
if kind ~= ARGV[1] then return redis.error_reply('ERR Key type changed; reopen the key') end
local command = ARGV[2]
if command == 'DELETE_LIST_INDEX' then
    local item = redis.call('LINDEX', key, ARGV[3])
    if item == false then return redis.error_reply('ERR List index is no longer available') end
    local marker = ARGV[4]
    if redis.call('LPOS', key, marker) then return redis.error_reply('ERR List deletion marker collision') end
    if redis.acl_check_cmd and not redis.acl_check_cmd('LREM', key, 1, marker) then
        return redis.error_reply('NOPERM List removal is disallowed by ACL')
    end
    redis.call('LSET', key, ARGV[3], marker)
    return tostring(redis.call('LREM', key, 1, marker))
end
local result = redis.call(command, key, unpack(ARGV, 3))
if type(result) == 'table' then return result.ok end
return tostring(result)
"#;

pub async fn edit_redis_key(
    profile: &ConnectionProfile,
    password: Option<&str>,
    key: &str,
    expected: RedisKeyType,
    edit: RedisEdit,
) -> Result<RedisEditResult, AppRuntimeError> {
    use RedisChange::*;
    let (kind, command, args) = match edit {
        RedisEdit::SetExpiry { seconds } if seconds > 0 => (expected, "EXPIRE", vec![seconds.to_string()]),
        RedisEdit::SetExpiry { .. } => return Err(redis_message("Expiry must be a positive number of seconds.")),
        RedisEdit::RemoveExpiry => (expected, "PERSIST", vec![]),
        RedisEdit::Change { change } => match change {
            SetString { value } => (RedisKeyType::String, "SET", vec![value, "XX".into(), "KEEPTTL".into()]),
            SetHashField { field, value } => (RedisKeyType::Hash, "HSET", vec![field, value]),
            DeleteHashField { field } => (RedisKeyType::Hash, "HDEL", vec![field]),
            UpdateListItem { index, value } => (RedisKeyType::List, "LSET", vec![index.to_string(), value]),
            AppendListItem { value } => (RedisKeyType::List, "RPUSH", vec![value]),
            DeleteListItem { index } => (RedisKeyType::List, "DELETE_LIST_INDEX", vec![index.to_string(), uuid::Uuid::new_v4().to_string()]),
            AddSetMember { member } => (RedisKeyType::Set, "SADD", vec![member]),
            DeleteSetMember { member } => (RedisKeyType::Set, "SREM", vec![member]),
            SetSortedMember { member, score } if score.is_finite() => (RedisKeyType::ZSet, "ZADD", vec![score.to_string(), member]),
            SetSortedMember { .. } => return Err(redis_message("Score must be a finite number.")),
            DeleteSortedMember { member } => (RedisKeyType::ZSet, "ZREM", vec![member]),
            AppendStream { fields } if !fields.is_empty() && fields.len() <= 1000 => {
                let mut args = vec!["*".into()];
                args.extend(fields.into_iter().flat_map(|field| [field.name, field.value]));
                (RedisKeyType::Stream, "XADD", args)
            }
            AppendStream { .. } => return Err(redis_message("Enter between 1 and 1000 stream fields.")),
            DeleteStream { id } => (RedisKeyType::Stream, "XDEL", vec![id]),
        },
    };
    if kind != expected || kind == RedisKeyType::Unknown {
        return Err(redis_message("The edit does not match this key type."));
    }
    let (mut conn, _driver) = connect_redis(profile, password).await?;
    let outcome = redis::cmd("EVAL").arg(EDIT_EXISTING).arg(1).arg(key)
        .arg(expected.as_redis()).arg(command).arg(args)
        .query_async(&mut conn).await.map_err(make_query_error)?;
    let (info, refresh_error) = match read_redis_key(&mut conn, key).await {
        Ok(info) => (info, None),
        Err(error) => (None, Some(error.to_string())),
    };
    Ok(RedisEditResult { info, outcome, refresh_error })
}

fn redis_message(message: &str) -> AppRuntimeError {
    AppRuntimeError::User(AppError {
        category: AppErrorCategory::QueryError,
        message: message.into(),
        recovery_hint: None,
        technical_details: None,
        operation_id: None,
    })
}

pub async fn get_redis_key(
    profile: &ConnectionProfile,
    password: Option<&str>,
    key: &str,
) -> Result<RedisKeyInfo, AppRuntimeError> {
    let (mut conn, _driver) = connect_redis(profile, password).await?;
    read_redis_key(&mut conn, key).await?
        .ok_or_else(|| redis_message("Key may have expired or been deleted."))
}

async fn read_redis_key(
    conn: &mut redis::aio::MultiplexedConnection,
    key: &str,
) -> Result<Option<RedisKeyInfo>, AppRuntimeError> {
    let type_str: String = redis::cmd("TYPE")
        .arg(key)
        .query_async(conn)
        .await
        .map_err(make_query_error)?;

    if type_str == "none" {
        return Ok(None);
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
        .query_async(conn)
        .await
        .map_err(make_query_error)?;
    if raw_ttl == -2 {
        return Ok(None);
    }
    let ttl = (raw_ttl >= 0).then_some(raw_ttl);

    let value = match key_type {
        RedisKeyType::String => {
            let v: Option<String> = redis::cmd("GET")
                .arg(key)
                .query_async(conn)
                .await
                .map_err(make_query_error)?;
            RedisKeyValue::StringVal { value: v.unwrap_or_default() }
        }
        RedisKeyType::Hash => {
            let map: HashMap<String, String> = redis::cmd("HGETALL")
                .arg(key)
                .query_async(conn)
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
                .query_async(conn)
                .await
                .map_err(make_query_error)?;
            RedisKeyValue::ListVal { items }
        }
        RedisKeyType::Set => {
            let members: Vec<String> = redis::cmd("SMEMBERS")
                .arg(key)
                .query_async(conn)
                .await
                .map_err(make_query_error)?;
            RedisKeyValue::SetVal { members }
        }
        RedisKeyType::ZSet => {
            let flat: Vec<String> = redis::cmd("ZRANGE")
                .arg(key).arg(0i64).arg(-1i64).arg("WITHSCORES")
                .query_async(conn)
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
                .query_async(conn)
                .await
                .map_err(make_query_error)?;
            RedisKeyValue::StreamVal { entries: parse_stream(raw) }
        }
        RedisKeyType::Unknown => RedisKeyValue::Unknown,
    };

    Ok(Some(RedisKeyInfo { key: key.to_string(), key_type, ttl, value }))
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

    #[tokio::test]
    #[ignore = "requires a disposable TLS Redis fixture"]
    async fn redis_key_workflow() {
        use crate::{domain::{DatabaseKind, TlsConfig}, redis_model::{RedisChange, RedisEdit}, test_support::required_env};
        let profile = ConnectionProfile {
            id: uuid::Uuid::new_v4(), display_name: "Redis fixture".into(), kind: DatabaseKind::Redis,
            config: ConnectionConfig::Redis {
                host: "localhost".into(), port: required_env("DBVERSE_TEST_REDIS_PORT").parse().unwrap(),
                username: None, db: 0, key_separator: ":".into(),
                tls: Some(TlsConfig { root_certificate: Some(required_env("DBVERSE_TEST_PG_CA")) }),
            },
            secret_refs: vec![], last_used_at: None, ssh: None,
        };
        let prefix = format!("test:{}", uuid::Uuid::new_v4());
        let (mut connection, _driver) = connect_redis(&profile, None).await.unwrap();
        let fixtures = [
            ("SET", vec!["before"], RedisKeyType::String, RedisChange::SetString { value: "new value".into() }),
            ("HSET", vec!["name", "before"], RedisKeyType::Hash, RedisChange::SetHashField { field: "name".into(), value: "after".into() }),
            ("RPUSH", vec!["duplicate", "duplicate"], RedisKeyType::List, RedisChange::DeleteListItem { index: 1 }),
            ("SADD", vec!["before"], RedisKeyType::Set, RedisChange::AddSetMember { member: "after".into() }),
            ("ZADD", vec!["1", "member"], RedisKeyType::ZSet, RedisChange::SetSortedMember { member: "member".into(), score: 2.25 }),
            ("XADD", vec!["*", "name", "before"], RedisKeyType::Stream, RedisChange::AppendStream { fields: vec![HashField { name: "name".into(), value: "after".into() }] }),
        ];
        for (command, args, kind, change) in fixtures {
            let key = format!("{prefix}:{}", kind.as_redis());
            let _: redis::Value = redis::cmd(command).arg(&key).arg(args).query_async(&mut connection).await.unwrap();
            let _: i64 = redis::cmd("PEXPIRE").arg(&key).arg(144_000).query_async(&mut connection).await.unwrap();
            let expiry: i64 = redis::cmd("PEXPIRETIME").arg(&key).query_async(&mut connection).await.unwrap();
            let response = edit_redis_key(&profile, None, &key, kind, RedisEdit::Change { change }).await.unwrap();
            assert!(response.info.unwrap().ttl.is_some());
            let after: i64 = redis::cmd("PEXPIRETIME").arg(&key).query_async(&mut connection).await.unwrap();
            assert_eq!(expiry, after);
            let found = scan_redis_keys(&profile, None, &format!("{prefix}:*"), 0, 100, Some(kind)).await.unwrap();
            assert_eq!(found.keys, vec![key.clone()]);
            if kind == RedisKeyType::Stream {
                let id = response.outcome;
                assert!(id.contains('-'));
                let removed = edit_redis_key(&profile, None, &key, kind, RedisEdit::Change { change: RedisChange::DeleteStream { id } }).await.unwrap();
                assert_eq!(removed.outcome, "1");
            }
            let expired = edit_redis_key(&profile, None, &key, kind, RedisEdit::SetExpiry { seconds: 30 }).await.unwrap();
            assert_eq!(expired.info.unwrap().ttl, Some(30));
            let persistent = edit_redis_key(&profile, None, &key, kind, RedisEdit::RemoveExpiry).await.unwrap();
            assert_eq!(persistent.info.unwrap().ttl, None);
            assert!(edit_redis_key(&profile, None, &key, RedisKeyType::Unknown, RedisEdit::RemoveExpiry).await.is_err());
            let _: i64 = redis::cmd("DEL").arg(&key).query_async(&mut connection).await.unwrap();
            assert!(edit_redis_key(&profile, None, &key, kind, RedisEdit::SetExpiry { seconds: 30 }).await.is_err());
        }
    }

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
