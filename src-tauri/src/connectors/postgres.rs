use crate::domain::{ConnectionConfig, ConnectionProfile, PostgresSslMode};
use crate::result_model::{ResultColumn, ResultMetadata, ResultSet, Value, ValueType};

use crate::transport::{forward_route, ssh_route, tls_client, Endpoint, RouteError, RouteLease};
use tokio_postgres::{config::SslMode, Client, Config};

#[derive(Debug, thiserror::Error)]
pub(crate) enum PostgresOpenError {
    #[error("Invalid PostgreSQL profile.")]
    InvalidProfile,
    #[error(transparent)]
    Route(#[from] RouteError),
    #[error("Could not configure PostgreSQL TLS: {0}")]
    Tls(#[from] std::io::Error),
    #[error("Could not connect to PostgreSQL: {0}")]
    Connect(#[from] tokio_postgres::Error),
}

fn connection_config<'a>(
    profile: &'a ConnectionProfile,
    password: Option<&str>,
    endpoint: Option<&Endpoint>,
) -> Result<(Config, PostgresSslMode, Option<&'a str>), PostgresOpenError> {
    let ConnectionConfig::Postgresql {
        host,
        port,
        database,
        username,
        ssl_mode,
        tls_root_certificate,
    } = &profile.config
    else {
        return Err(PostgresOpenError::InvalidProfile);
    };
    let mut config = Config::new();
    config
        .host(endpoint.map_or(host.as_str(), |endpoint| endpoint.hostname.as_str()))
        .port(endpoint.map_or(*port, |endpoint| endpoint.port))
        .dbname(database)
        .user(username)
        .ssl_mode(match ssl_mode {
            PostgresSslMode::Disable => SslMode::Disable,
            PostgresSslMode::Prefer => SslMode::Prefer,
            PostgresSslMode::Require | PostgresSslMode::VerifyFull => SslMode::Require,
        });
    if let Some(address) = endpoint.and_then(|endpoint| endpoint.dial_address) {
        config.hostaddr(address);
    }
    if let Some(password) = password {
        config.password(password);
    }
    Ok((config, *ssl_mode, tls_root_certificate.as_deref()))
}

pub(crate) struct PostgresDriver {
    task: tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>,
    _route: Option<RouteLease>,
    tls: Option<rustls::ClientConfig>,
}

impl Drop for PostgresDriver {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
pub(crate) struct PostgresCancel {
    token: tokio_postgres::CancelToken,
    tls: Option<rustls::ClientConfig>,
}

impl PostgresDriver {
    pub(crate) fn cancel_handle(&self, client: &Client) -> PostgresCancel {
        PostgresCancel { token: client.cancel_token(), tls: self.tls.clone() }
    }
}

impl PostgresCancel {
    pub(crate) async fn send(&self) -> Result<(), tokio_postgres::Error> {
        if let Some(tls) = self.tls.clone() {
            self.token.cancel_query(tokio_postgres_rustls::MakeRustlsConnect::new(tls)).await
        } else {
            self.token.cancel_query(tokio_postgres::NoTls).await
        }
    }
}

pub(crate) async fn open_postgres(
    profile: &ConnectionProfile,
    password: Option<&str>,
    endpoint: Option<&Endpoint>,
) -> Result<(Client, PostgresDriver), PostgresOpenError> {
    let ConnectionConfig::Postgresql { host, port, .. } = &profile.config else {
        return Err(PostgresOpenError::InvalidProfile);
    };
    let lease = if let Some(route) = ssh_route(profile).await? {
        Some(forward_route(route, host, *port, None).await?)
    } else {
        None
    };
    let endpoint = lease.as_ref().map(|lease| &lease.endpoint).or(endpoint);
    let (config, mode, ca_path) = connection_config(profile, password, endpoint)?;
    let tls = if mode == PostgresSslMode::Disable {
        None
    } else {
        Some(tls_client(mode == PostgresSslMode::VerifyFull, ca_path)?)
    };
    let (client, task) = if let Some(tls) = tls.clone() {
        let (client, connection) = config.connect(tokio_postgres_rustls::MakeRustlsConnect::new(tls)).await?;
        (client, tokio::spawn(connection))
    } else {
        let (client, connection) = config.connect(tokio_postgres::NoTls).await?;
        (client, tokio::spawn(connection))
    };
    Ok((client, PostgresDriver { task, _route: lease, tls }))
}

#[derive(Debug)]
enum DecodeError {
    Unsupported(String),
    Invalid(String),
}

struct RawPgValue<'a>(&'a [u8]);

impl<'a> tokio_postgres::types::FromSql<'a> for RawPgValue<'a> {
    fn from_sql(
        _: &tokio_postgres::types::Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self(raw))
    }

    fn accepts(_: &tokio_postgres::types::Type) -> bool {
        true
    }
}

fn decode_pg_cell(row: &tokio_postgres::Row, index: usize) -> Result<Value, DecodeError> {
    let column_type = row.columns()[index].type_();
    let name = column_type.name();
    let invalid = || DecodeError::Invalid(name.to_string());
    let raw = row.try_get::<_, Option<RawPgValue>>(index).map_err(|_| invalid())?;
    let Some(raw) = raw else {
        return Ok(Value::Null);
    };

    macro_rules! decode {
        ($type:ty, $map:expr) => {
            row.try_get::<_, $type>(index).map($map).map_err(|_| invalid())
        };
    }
    use tokio_postgres::types::Type;
    match *column_type {
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => decode!(String, Value::Text),
        Type::CHAR => decode!(i8, |value| Value::Integer(value.into())),
        Type::INT2 => decode!(i16, |value| Value::Integer(value.into())),
        Type::INT4 => decode!(i32, |value| Value::Integer(value.into())),
        Type::INT8 => decode!(i64, Value::integer),
        Type::OID => decode!(u32, |value| Value::Integer(value.into())),
        Type::FLOAT4 => decode!(f32, |value| pg_float(value.into())),
        Type::FLOAT8 => decode!(f64, pg_float),
        Type::NUMERIC => decode_pg_numeric(raw.0).map(Value::Decimal).ok_or_else(invalid),
        Type::BOOL => decode!(bool, Value::Boolean),
        Type::UUID => decode!(uuid::Uuid, |value| Value::Text(value.to_string())),
        Type::TIMESTAMPTZ => decode!(chrono::DateTime<chrono::Utc>, |value| {
            Value::DateTime(value.to_rfc3339())
        }),
        Type::TIMESTAMP => decode!(chrono::NaiveDateTime, |value| Value::DateTime(value.to_string())),
        Type::DATE => decode!(chrono::NaiveDate, |value| Value::DateTime(value.to_string())),
        Type::TIME => decode!(chrono::NaiveTime, |value| Value::DateTime(value.to_string())),
        Type::JSON | Type::JSONB => decode!(serde_json::Value, Value::Json),
        Type::BYTEA => decode!(Vec<u8>, Value::Binary),
        _ if name == "citext" => decode!(String, Value::Text),
        _ => Err(DecodeError::Unsupported(name.to_string())),
    }
}

fn pg_float(value: f64) -> Value {
    if value.is_finite() {
        Value::Float(value)
    } else {
        Value::DatabaseSpecific(value.to_string())
    }
}

// PostgreSQL's binary numeric format stores base-10,000 digits with a signed
// exponent for the first group and a separate scale for printed precision.
fn decode_pg_numeric(bytes: &[u8]) -> Option<String> {
    use std::fmt::Write;

    let read = |offset| {
        bytes.get(offset..offset + 2)
            .and_then(|pair| <[u8; 2]>::try_from(pair).ok())
            .map(u16::from_be_bytes)
    };
    let count = usize::from(read(0)?);
    let weight = i32::from(i16::from_be_bytes(bytes.get(2..4)?.try_into().ok()?));
    let sign = read(4)?;
    let scale = usize::from(read(6)?);
    if bytes.len() != 8 + count * 2 || scale > 16_383 {
        return None;
    }
    match sign {
        0xC000 => return Some("NaN".into()),
        0xD000 => return Some("Infinity".into()),
        0xF000 => return Some("-Infinity".into()),
        0x0000 | 0x4000 => {}
        _ => return None,
    }
    let groups: Vec<u16> = (0..count).map(|index| read(8 + index * 2)).collect::<Option<_>>()?;
    if groups.iter().any(|digit| *digit >= 10_000) {
        return None;
    }
    let group = |exponent: i32| {
        usize::try_from(weight - exponent).ok()
            .and_then(|index| groups.get(index)).copied().unwrap_or(0)
    };
    let mut output = String::new();
    if sign == 0x4000 {
        output.push('-');
    }
    if weight < 0 || groups.is_empty() {
        output.push('0');
    } else {
        write!(output, "{}", group(weight)).ok()?;
        for exponent in (0..weight).rev() {
            write!(output, "{:04}", group(exponent)).ok()?;
        }
    }
    if scale > 0 {
        output.push('.');
        let stop = output.len() + scale;
        for index in 1..=scale.div_ceil(4) {
            write!(output, "{:04}", group(-(index as i32))).ok()?;
        }
        output.truncate(stop);
    }
    Some(output)
}

pub async fn execute_postgres_query(
    client: &Client,
    sql: &str,
) -> Result<ResultSet, tokio_postgres::Error> {
    execute_postgres_query_with_params(client, sql, &[]).await
}

pub(crate) async fn execute_postgres_query_with_params(
    client: &impl tokio_postgres::GenericClient,
    sql: &str,
    parameters: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Result<ResultSet, tokio_postgres::Error> {
    let statement = client.prepare(sql).await?;
    let columns = postgres_columns(&statement);
    let rows = client.query(&statement, parameters).await?;
    let values: Vec<Vec<Value>> = rows.iter().map(postgres_row).collect();
    Ok(ResultSet {
        columns,
        metadata: ResultMetadata {
            row_count: values.len(),
            elapsed_ms: None,
            operation_id: None,
            notice: None,
        },
        rows: values,
    })
}

pub(crate) fn postgres_columns(statement: &tokio_postgres::Statement) -> Vec<ResultColumn> {
    statement.columns().iter().map(|column| ResultColumn {
        name: column.name().to_string(),
        value_type: ValueType::DatabaseSpecific,
        database_type: Some(column.type_().name().to_string()),
    }).collect()
}

pub(crate) fn postgres_row(row: &tokio_postgres::Row) -> Vec<Value> {
    (0..row.len()).map(|index| match decode_pg_cell(row, index) {
        Ok(value) => value,
        Err(DecodeError::Unsupported(name)) => Value::Unsupported(name),
        Err(DecodeError::Invalid(name)) => Value::Undecodable(name),
    }).collect()
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlanNode {
    #[serde(rename(deserialize = "Node Type"))]
    operation: String,
    #[serde(rename(deserialize = "Relation Name"))]
    relation: Option<String>,
    #[serde(rename(deserialize = "Startup Cost"))]
    startup_cost: f64,
    #[serde(rename(deserialize = "Total Cost"))]
    total_cost: f64,
    #[serde(rename(deserialize = "Plan Rows"))]
    estimated_rows: f64,
    #[serde(default, rename(deserialize = "Plans"))]
    children: Vec<PlanNode>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ExplainError {
    #[error("Select one read query to explain.")]
    NotReadQuery,
    #[error("PostgreSQL did not return an estimated plan.")]
    NoPlan,
    #[error(transparent)]
    Query(#[from] tokio_postgres::Error),
    #[error(transparent)]
    InvalidPlan(#[from] serde_json::Error),
}

pub(crate) async fn explain_read(client: &Client, sql: &str) -> Result<PlanNode, ExplainError> {
    use sqlparser::{ast::Statement, dialect::PostgreSqlDialect, parser::Parser};
    let statements = Parser::parse_sql(&PostgreSqlDialect {}, sql).map_err(|_| ExplainError::NotReadQuery)?;
    if !matches!(statements.as_slice(), [Statement::Query(_)])
        || crate::query_safety::classify_sql(sql).safety != crate::query_safety::StatementSafety::ReadOnly
    {
        return Err(ExplainError::NotReadQuery);
    }
    let prepared = client.prepare(&format!("EXPLAIN (FORMAT JSON) {}", statements[0])).await?;
    let row = client.query_one(&prepared, &[]).await?;
    let payload: serde_json::Value = row.try_get(0)?;
    let plan = payload.get(0).and_then(|entry| entry.get("Plan")).ok_or(ExplainError::NoPlan)?;
    Ok(serde_json::from_value(plan.clone())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{domain::DatabaseKind, test_support};

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL fixture"]
    async fn pg_estimated_plan() {
        let config = test_support::required_env("DBVERSE_TEST_PG_URL").parse::<Config>().unwrap();
        let password = config.get_password().map(|value| std::str::from_utf8(value).unwrap());
        let profile = fixture_profile(&config, PostgresSslMode::Require, None);
        let (client, _driver) = open_postgres(&profile, password, None).await.unwrap();
        client.batch_execute("CREATE TEMP SEQUENCE explain_fixture; CREATE TEMP TABLE parent(id int);
            CREATE TEMP TABLE child(id int);").await.unwrap();
        let plan = explain_read(&client, "SELECT nextval('explain_fixture') FROM parent JOIN child USING(id)").await.unwrap();
        assert!(!plan.operation.is_empty());
        assert!(plan.total_cost >= plan.startup_cost);
        assert!(!plan.children.is_empty());
        assert!(!client.query_one("SELECT is_called FROM explain_fixture", &[]).await.unwrap().get::<_, bool>(0));
        for sql in ["DELETE FROM parent", "SELECT 1; SELECT 2", "CALL invalid()", "WITH w AS (DELETE FROM child RETURNING id) SELECT * FROM w"] {
            assert!(explain_read(&client, sql).await.is_err(), "{sql}");
        }
    }

    fn fixture_profile(
        config: &Config,
        mode: PostgresSslMode,
        ca: Option<String>,
    ) -> ConnectionProfile {
        let tokio_postgres::config::Host::Tcp(host) = &config.get_hosts()[0] else {
            panic!("fixture must use TCP");
        };
        ConnectionProfile {
            id: uuid::Uuid::new_v4(),
            display_name: "Disposable PostgreSQL fixture".into(),
            kind: DatabaseKind::Postgresql,
            config: ConnectionConfig::Postgresql {
                host: host.clone(),
                port: config.get_ports()[0],
                database: config.get_dbname().expect("fixture database").into(),
                username: config.get_user().expect("fixture username").into(),
                ssl_mode: mode,
                tls_root_certificate: ca,
            },
            secret_refs: vec![],
            last_used_at: None,
            ssh: None,
        }
    }

    #[tokio::test]
    #[ignore = "requires disposable TLS and plaintext PostgreSQL fixtures"]
    async fn pg_tls_profile() {
        let tls = test_support::required_env("DBVERSE_TEST_PG_URL").parse::<Config>()
            .expect("invalid TLS fixture URL");
        let plain = test_support::required_env("DBVERSE_TEST_PG_PLAIN_URL").parse::<Config>()
            .expect("invalid plaintext fixture URL");
        let ca = test_support::required_env("DBVERSE_TEST_PG_CA");
        let tls_password = tls.get_password().map(|password| std::str::from_utf8(password).unwrap());
        let plain_password = plain.get_password().map(|password| std::str::from_utf8(password).unwrap());
        let verified = fixture_profile(&tls, PostgresSslMode::VerifyFull, Some(ca));

        let (client, _driver) = open_postgres(&verified, tls_password, None).await
            .expect("the matching certificate should verify");
        let query = "select ssl from pg_stat_ssl where pid = pg_backend_pid()";
        assert_eq!(execute_postgres_query(&client, query).await.unwrap().rows,
            vec![vec![Value::Boolean(true)]]);

        let tokio_postgres::config::Host::Tcp(host) = &tls.get_hosts()[0] else {
            panic!("fixture must use TCP");
        };
        let dial = tokio::net::lookup_host((host.as_str(), tls.get_ports()[0]))
            .await.unwrap().find(|address| address.is_ipv4()).expect("IPv4 fixture").ip();
        let wrong = Endpoint {
            hostname: "wrong.invalid".into(),
            port: tls.get_ports()[0],
            dial_address: Some(dial),
        };
        assert!(open_postgres(&verified, tls_password, Some(&wrong)).await.is_err());

        let untrusted = fixture_profile(&tls, PostgresSslMode::VerifyFull, None);
        assert!(open_postgres(&untrusted, tls_password, None).await.is_err());

        for mode in [PostgresSslMode::Prefer, PostgresSslMode::Require] {
            let profile = fixture_profile(&tls, mode, None);
            let (client, _driver) = open_postgres(&profile, tls_password, None).await.unwrap();
            assert_eq!(execute_postgres_query(&client, query).await.unwrap().rows,
                vec![vec![Value::Boolean(true)]]);
        }
        for mode in [PostgresSslMode::Require, PostgresSslMode::VerifyFull] {
            let profile = fixture_profile(&plain, mode, None);
            assert!(open_postgres(&profile, plain_password, None).await.is_err());
        }
        for mode in [PostgresSslMode::Disable, PostgresSslMode::Prefer] {
            let profile = fixture_profile(&plain, mode, None);
            let (client, _driver) = open_postgres(&profile, plain_password, None).await.unwrap();
            assert_eq!(execute_postgres_query(&client, query).await.unwrap().rows,
                vec![vec![Value::Boolean(false)]]);
        }
    }

    #[test]
    fn pg_legacy_ssl_modes_round_trip() {
        for mode in ["disable", "prefer", "require"] {
            let original = serde_json::json!({
                "kind": "postgresql", "host": "localhost", "port": 5432,
                "database": "my db", "username": "my user", "sslMode": mode
            });
            let config: ConnectionConfig = serde_json::from_value(original.clone()).unwrap();
            assert_eq!(serde_json::to_value(config).unwrap(), original);
        }
        let config = Config::new().host("localhost").port(5432)
            .dbname("my db").user("my user").clone();
        let profile = fixture_profile(&config, PostgresSslMode::Require, None);
        let (config, _, _) = connection_config(&profile, Some("secret with spaces"), None).unwrap();
        assert_eq!(config.get_password(), Some(b"secret with spaces".as_slice()));
        assert_eq!(config.get_dbname(), Some("my db"));
        assert_eq!(config.get_user(), Some("my user"));
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL fixture"]
    async fn pg_value_fidelity() {
        let config = test_support::required_env("DBVERSE_TEST_PG_URL")
            .parse::<Config>().expect("invalid PostgreSQL fixture URL");
        let password = config.get_password().map(|password| std::str::from_utf8(password).unwrap());
        let profile = fixture_profile(&config, PostgresSslMode::Require, None);
        let (client, _driver) = open_postgres(&profile, password, None).await.unwrap();
        let sql = "select 123456789012345678901234567890.00100::numeric as exact, \
            9007199254740993::bigint as large, null::numeric as unset, point(1,2) as unsupported, \
            null::point as unset_point, '-0.00000001200'::numeric as small, 'NaN'::numeric as special";
        let result = execute_postgres_query(&client, sql).await.unwrap();
        assert_eq!(serde_json::to_value(&result.rows[0]).unwrap(), serde_json::json!([
            {"type":"decimal","value":"123456789012345678901234567890.00100"},
            {"type":"integerText","value":"9007199254740993"},
            {"type":"null"},
            {"type":"unsupported","value":"point"},
            {"type":"null"},
            {"type":"decimal","value":"-0.00000001200"},
            {"type":"decimal","value":"NaN"}
        ]));
        let empty = execute_postgres_query(&client, "select 1::numeric as amount where false")
            .await.unwrap();
        assert!(empty.rows.is_empty());
        assert_eq!(empty.columns[0].name, "amount");
        assert_eq!(empty.columns[0].database_type.as_deref(), Some("numeric"));
    }
}
