use std::{collections::BTreeMap, sync::Arc, time::Duration};

use uuid::Uuid;

use crate::{
    catalog::{BrowseSpec, Filter, ObjectKind, ObjectRef, SortKey},
    connectors::relational::{Client, RemoteError},
    csv_import::{CsvMapping, CsvOptions, ImportJobs},
    domain::{ConnectionConfig, ConnectionProfile, DatabaseKind, TlsConfig},
    export::{ExportFormat, ExportJobs, ExportScope},
    operation::{Operation, OperationState, OperationStatus},
    preview::{collect_preview, PreviewRequest},
    result_model::Value,
    row_edits::RowChange,
    session::{SessionError, SessionStore, TransactionAction, TransactionMode},
    test_support::{required_env, test_bastion, TEST_SSH_PASSWORD},
    transport::update_ssh_secret,
};

const EXACT: &str = "1234567890123456789012345678.1234567890";
const UNICODE: &str = "你好 – Héllo";
const POLL: Duration = Duration::from_millis(10);

pub(crate) fn profile(kind: DatabaseKind) -> (ConnectionProfile, String) {
    let tls = Some(TlsConfig {
        root_certificate: Some(required_env("DBVERSE_TEST_PG_CA")),
    });
    let (config, password) = if kind == DatabaseKind::Sqlserver {
        let dsn = required_env("DBVERSE_TEST_SQLSERVER_DSN");
        let fields = dsn
            .split(';')
            .filter_map(|part| part.split_once('='))
            .map(|(key, value)| (key.trim().to_ascii_lowercase(), value.trim()))
            .collect::<BTreeMap<_, _>>();
        let server = fields
            .get("server")
            .expect("fixture DSN requires Server")
            .trim_start_matches("tcp:");
        let (host, port) = server
            .rsplit_once(',')
            .expect("fixture DSN requires host,port");
        (
            ConnectionConfig::Sqlserver {
                host: host.into(),
                port: port.parse().expect("fixture server port"),
                database: fields["database"].into(),
                username: fields["user id"].into(),
                tls,
            },
            fields["password"].into(),
        )
    } else {
        let variable = if kind == DatabaseKind::Mysql {
            "DBVERSE_TEST_MYSQL_URL"
        } else {
            "DBVERSE_TEST_MARIADB_URL"
        };
        let options = mysql_async::Opts::from_url(&required_env(variable))
            .expect("valid MySQL fixture settings");
        let host = options.ip_or_hostname().into();
        let port = options.tcp_port();
        let username = options.user().expect("fixture user").into();
        let database = options.db_name().expect("fixture database").into();
        let config = if kind == DatabaseKind::Mysql {
            ConnectionConfig::Mysql {
                host,
                port,
                username,
                database,
                tls,
            }
        } else {
            ConnectionConfig::Mariadb {
                host,
                port,
                username,
                database,
                tls,
            }
        };
        (config, options.pass().expect("fixture password").into())
    };
    (
        ConnectionProfile {
            id: Uuid::new_v4(),
            display_name: "Disposable relational fixture".into(),
            kind,
            config,
            secret_refs: vec![],
            last_used_at: None,
            ssh: None,
        },
        password,
    )
}

async fn await_sql(store: &SessionStore, session: Uuid, operation: Uuid) -> OperationStatus {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let report = store.poll(session, operation).unwrap();
            if report.state.is_terminal() {
                return report;
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .expect("SQL operation timed out")
}

async fn run(store: &SessionStore, session: Uuid, sql: &str) -> OperationStatus {
    let id = store.start(session, sql.into()).unwrap();
    let report = await_sql(store, session, id).await;
    assert_eq!(
        report.state,
        OperationState::Completed,
        "SQL failed: {sql}, {:?}",
        report.message
    );
    report
}

async fn count(client: &mut Client, table: &str, filter: &str) -> i64 {
    let operation = Operation::new();
    client
        .run(
            &format!("SELECT COUNT(*) AS total FROM {table} {filter}"),
            &operation,
        )
        .await
        .unwrap();
    let id = operation.status().result_id.unwrap();
    match &operation.page(id, 0, 1).unwrap().result.rows[0][0] {
        Value::Integer(value) => *value,
        other => panic!("unexpected count {other:?}"),
    }
}

async fn exercise(kind: DatabaseKind) {
    let (profile, password) = profile(kind);
    let (port, catalog) = match &profile.config {
        ConnectionConfig::Mysql { port, database, .. }
        | ConnectionConfig::Mariadb { port, database, .. }
        | ConnectionConfig::Sqlserver { port, database, .. } => (*port, database.as_str()),
        _ => unreachable!(),
    };
    let sqlserver = kind == DatabaseKind::Sqlserver;
    let mut other = Client::open(&profile, Some(&password)).await.unwrap();
    let mut wrong = profile.clone();
    match &mut wrong.config {
        ConnectionConfig::Mysql { host, .. }
        | ConnectionConfig::Mariadb { host, .. }
        | ConnectionConfig::Sqlserver { host, .. } => *host = "127.0.0.1".into(),
        _ => unreachable!(),
    }
    assert!(
        Client::open(&wrong, Some(&password)).await.is_err(),
        "Verified TLS accepted the wrong hostname."
    );
    let bastion = test_bastion(vec![port]).await;
    let mut tunneled = profile.clone();
    tunneled.id = Uuid::new_v4();
    tunneled.ssh = Some(bastion.config.clone());
    update_ssh_secret(tunneled.id, Some(TEST_SSH_PASSWORD.into()));
    let mut tunnel = Client::open(&tunneled, Some(&password)).await.unwrap();
    let version = Operation::new();
    let version_sql = if sqlserver {
        "SELECT @@VERSION AS product"
    } else {
        "SELECT VERSION() AS product"
    };
    tunnel.run(version_sql, &version).await.unwrap();
    let text = &version
        .page(version.status().result_id.unwrap(), 0, 1)
        .unwrap()
        .result
        .rows[0][0];
    let Value::Text(text) = text else {
        panic!("Missing server product and version");
    };
    assert!(!text.is_empty());
    assert_eq!(text.contains("MariaDB"), kind == DatabaseKind::Mariadb);
    assert_eq!(text.contains("Microsoft SQL Server"), sqlserver);
    wrong.ssh = tunneled.ssh.clone();
    wrong.id = tunneled.id;
    assert!(
        Client::open(&wrong, Some(&password)).await.is_err(),
        "Tunneled verified TLS accepted the wrong hostname."
    );
    drop(tunnel);
    update_ssh_secret(tunneled.id, None);

    let suffix = Uuid::new_v4().simple().to_string();
    let schema = if sqlserver {
        format!("a_{suffix}")
    } else {
        catalog.to_owned()
    };
    let extra_schema = format!("b_{suffix}");
    let name = format!("t_{suffix}");
    let quote = |text: &str| {
        if sqlserver {
            format!("[{text}]")
        } else {
            format!("`{text}`")
        }
    };
    let table = format!("{}.{}", quote(&schema), quote(&name));
    let related_name = format!("r_{suffix}");
    let related = format!("{}.{}", quote(&schema), quote(&related_name));
    let side = format!("{}.{}", quote(&schema), quote(&format!("s_{suffix}")));
    if sqlserver {
        other
            .command(&format!("CREATE SCHEMA {}", quote(&schema)))
            .await
            .unwrap();
        other
            .command(&format!("CREATE SCHEMA {}", quote(&extra_schema)))
            .await
            .unwrap();
        other
            .command(&format!(
                "CREATE TABLE {}.{} (v int)",
                quote(&extra_schema),
                quote(&name)
            ))
            .await
            .unwrap();
    }
    let identity = if sqlserver {
        "INT IDENTITY(1,1)"
    } else {
        "INT AUTO_INCREMENT"
    };
    let suffix_sql = if sqlserver {
        ""
    } else {
        " ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
    };
    other
        .command(&format!(
            "CREATE TABLE {table} (id {identity} PRIMARY KEY,
        code VARCHAR(30) NOT NULL UNIQUE, amount DECIMAL(38,10), title NVARCHAR(100)){suffix_sql}"
        ))
        .await
        .unwrap();
    other.command(&format!("CREATE TABLE {related} (id INT PRIMARY KEY, item_id INT REFERENCES {table}(id)){suffix_sql}")).await.unwrap();
    // In MySQL, table-level FOREIGN KEY syntax is used on both tested products.
    if !sqlserver {
        other.command(&format!("ALTER TABLE {related} ADD CONSTRAINT {} FOREIGN KEY(item_id) REFERENCES {table}(id)",
            quote(&format!("fk_{suffix}")))).await.unwrap();
    }
    other
        .command(&format!("CREATE TABLE {side} (v INT NOT NULL){suffix_sql}"))
        .await
        .unwrap();
    let object = ObjectRef {
        catalog: catalog.into(),
        schema: Some(schema.clone()),
        name: name.clone(),
        kind: ObjectKind::Table,
        identity: None,
    };
    let listing = other.list_objects().await.unwrap();
    assert!(listing
        .iter()
        .any(|candidate| candidate.schema.as_deref() == Some(&schema) && candidate.name == name));
    if sqlserver {
        assert!(listing.iter().any(
            |candidate| candidate.schema.as_deref() == Some(&extra_schema)
                && candidate.name == name
        ));
    }
    assert!(other
        .completions()
        .await
        .unwrap()
        .iter()
        .any(|candidate| candidate.schema.as_deref() == Some(&schema)
            && candidate.name == name
            && candidate.columns.contains(&"title".into())));
    let detail = other.describe(&object).await.unwrap();
    assert!(detail
        .ddl
        .as_deref()
        .unwrap_or("")
        .to_ascii_uppercase()
        .contains("CREATE TABLE"));
    assert!(detail.editable);
    assert!(detail
        .columns
        .iter()
        .any(|column| column.name == "id" && !column.writable));
    let mut foreign = object.clone();
    foreign.name = related_name;
    assert!(other
        .describe(&foreign)
        .await
        .unwrap()
        .foreign_keys
        .iter()
        .any(|key| key.columns == ["item_id"] && key.target.name == name));

    let store = SessionStore::default();
    let session = store
        .open(&profile, Uuid::new_v4(), Some(&password))
        .await
        .unwrap();
    let empty = run(
        &store,
        session,
        &format!("SELECT id, amount FROM {table} WHERE 1=0"),
    )
    .await;
    assert_eq!(
        store
            .read_page(session, empty.result_id.unwrap(), 0, 100)
            .unwrap()
            .result
            .columns
            .len(),
        2
    );
    let created = store
        .apply_edits(
            session,
            object.clone(),
            vec![RowChange::Insert {
                values: BTreeMap::from([
                    ("code".into(), Some("small".into())),
                    ("amount".into(), Some(EXACT.into())),
                    ("title".into(), Some(UNICODE.into())),
                ]),
            }],
        )
        .await
        .unwrap();
    assert_eq!(created, 1);
    let changed = run(
        &store,
        session,
        &format!("INSERT INTO {table}(code) VALUES ('large')"),
    )
    .await;
    assert_eq!(changed.affected_rows, Some(1));
    let capture = Arc::new(Operation::new());
    collect_preview(
        profile.clone(),
        Some(password.clone()),
        PreviewRequest::Catalog {
            request: BrowseSpec {
                object: object.clone(),
                sort: vec![SortKey {
                    column: "id".into(),
                    descending: true,
                }],
                filters: vec![Filter {
                    column: "code".into(),
                    value: Value::Text("small".into()),
                }],
            },
        },
        capture.clone(),
    )
    .await;
    let report = capture.status();
    assert_eq!(
        report.state,
        OperationState::Completed,
        "{:?}",
        report.message
    );
    assert_eq!(report.fetched_rows, 1);
    let result = report.result_id.unwrap();
    let rows = capture.page(result, 0, 100).unwrap().result;
    let original = rows
        .columns
        .iter()
        .map(|column| column.name.clone())
        .zip(rows.rows[0].clone())
        .collect::<BTreeMap<_, _>>();
    assert_eq!(original.get("amount"), Some(&Value::Decimal(EXACT.into())));
    assert_eq!(original.get("title"), Some(&Value::Text(UNICODE.into())));

    let temp = tempfile::tempdir().unwrap();
    let destination = temp.path().join("export.json");
    let exports = ExportJobs::default();
    let export = exports
        .start(
            capture,
            result,
            ExportScope::Full,
            ExportFormat::Json,
            destination.clone(),
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let report = serde_json::to_value(exports.poll(export).unwrap()).unwrap();
            if report["state"] != "running" {
                assert_eq!(report["state"], "completed", "{report}");
                break;
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .unwrap();
    let data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(destination).unwrap()).unwrap();
    assert_eq!(data[0]["amount"], EXACT);
    assert_eq!(data[0]["title"], UNICODE);

    other
        .command(&format!(
            "UPDATE {table} SET title='external' WHERE code='small'"
        ))
        .await
        .unwrap();
    store
        .set_mode(session, TransactionMode::Manual)
        .await
        .unwrap();
    run(&store, session, &format!("INSERT INTO {side} VALUES(1)")).await;
    let failure = store
        .apply_edits(
            session,
            object.clone(),
            vec![
                RowChange::Insert {
                    values: BTreeMap::from([("code".into(), Some("rollback".into()))]),
                },
                RowChange::Delete { original },
            ],
        )
        .await;
    assert!(
        matches!(failure, Err(SessionError::Remote(RemoteError::Conflict))),
        "{failure:?}"
    );
    assert_eq!(count(&mut other, &table, "WHERE code='rollback'").await, 0);
    if !sqlserver {
        assert_eq!(count(&mut other, &side, "").await, 0);
    }
    store
        .finish_transaction(session, TransactionAction::Commit)
        .await
        .unwrap();
    assert_eq!(count(&mut other, &side, "").await, 1);
    // InnoDB can retain row locks after ROLLBACK TO SAVEPOINT. Run the
    // independent import while a fresh console transaction holds unrelated work.
    run(&store, session, &format!("INSERT INTO {side} VALUES(2)")).await;

    let csv = temp.path().join("input.csv");
    std::fs::write(&csv, "code,title\nimported,new\nlarge,duplicate").unwrap();
    let mapping = serde_json::from_value::<Vec<CsvMapping>>(serde_json::json!([
        {"sourceIndex":0,"column":"code"}, {"sourceIndex":1,"column":"title"}
    ]))
    .unwrap();
    let options = serde_json::from_value::<CsvOptions>(
        serde_json::json!({"hasHeader":true,"nullToken":null}),
    )
    .unwrap();
    let imports = ImportJobs::default();
    let import = imports.start(
        profile.clone(),
        Some(password.clone()),
        object.clone(),
        csv,
        options,
        mapping,
    );
    let imported = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let report = imports.status(import).unwrap();
            if report.state.is_terminal() {
                return report;
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        imported.state,
        OperationState::Failed,
        "{:?}",
        imported.message
    );
    assert!(imported.message.unwrap().contains("record 3"));
    assert_eq!(count(&mut other, &table, "WHERE code='imported'").await, 0);
    store
        .finish_transaction(session, TransactionAction::Rollback)
        .await
        .unwrap();
    assert_eq!(count(&mut other, &side, "").await, 1);
    store
        .set_mode(session, TransactionMode::Auto)
        .await
        .unwrap();

    let values = (0..205)
        .map(|index| format!("('preview-{index}')"))
        .collect::<Vec<_>>()
        .join(",");
    other
        .command(&format!("INSERT INTO {table}(code) VALUES {values}"))
        .await
        .unwrap();
    let preview = Arc::new(Operation::new());
    collect_preview(
        profile.clone(),
        Some(password.clone()),
        PreviewRequest::Catalog {
            request: BrowseSpec {
                object,
                sort: vec![SortKey {
                    column: "id".into(),
                    descending: true,
                }],
                filters: vec![Filter {
                    column: "amount".into(),
                    value: Value::Null,
                }],
            },
        },
        preview.clone(),
    )
    .await;
    let status = preview.status();
    assert_eq!(
        status.state,
        OperationState::Completed,
        "{:?}",
        status.message
    );
    assert_eq!(status.fetched_rows, 206);
    assert_eq!(
        preview
            .page(status.result_id.unwrap(), 200, 100)
            .unwrap()
            .result
            .rows
            .len(),
        6
    );

    let pages = if sqlserver {
        "WITH seq AS (SELECT 1 AS n UNION ALL SELECT n+1 FROM seq WHERE n < 205)
        SELECT n FROM seq ORDER BY n OPTION(MAXRECURSION 205)"
    } else {
        "WITH RECURSIVE seq AS (SELECT 1 AS n UNION ALL SELECT n+1 FROM seq WHERE n < 205) SELECT n FROM seq ORDER BY n"
    };
    let report = run(&store, session, pages).await;
    let id = report.result_id.unwrap();
    assert_eq!(
        store
            .read_page(session, id, 0, 100)
            .unwrap()
            .result
            .rows
            .len(),
        100
    );
    assert_eq!(
        store
            .read_page(session, id, 200, 100)
            .unwrap()
            .result
            .rows
            .len(),
        5
    );

    let slow = if sqlserver {
        "WAITFOR DELAY '00:00:08'; SELECT 1;"
    } else {
        "SELECT 1 WHERE SLEEP(8)=0"
    };
    let operation = store.start(session, slow.into()).unwrap();
    tokio::time::sleep(Duration::from_millis(350)).await;
    store.stop(session, operation).await.unwrap();
    let cancelled = await_sql(&store, session, operation).await;
    assert_eq!(
        cancelled.state,
        OperationState::Cancelled,
        "{:?}",
        cancelled.message
    );
    let report = run(&store, session, "SELECT 1 AS after_cancel").await;
    assert_eq!(report.fetched_rows, 1);
    store.close(session).await.unwrap();
    for target in [&related, &table, &side] {
        other
            .command(&format!("DROP TABLE {target}"))
            .await
            .unwrap();
    }
    if sqlserver {
        other
            .command(&format!(
                "DROP TABLE {}.{}",
                quote(&extra_schema),
                quote(&name)
            ))
            .await
            .unwrap();
        for schema in [&schema, &extra_schema] {
            other
                .command(&format!("DROP SCHEMA {}", quote(schema)))
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable MySQL TLS and SSH server fixtures"]
async fn relational_workflows_mysql() {
    exercise(DatabaseKind::Mysql).await;
}

#[tokio::test]
#[ignore = "requires disposable MariaDB TLS and SSH server fixtures"]
async fn relational_workflows_mariadb() {
    exercise(DatabaseKind::Mariadb).await;
}

#[tokio::test]
#[ignore = "requires disposable SQL Server TLS and SSH server fixtures"]
async fn relational_contract_sqlserver() {
    exercise(DatabaseKind::Sqlserver).await;
}

#[tokio::test]
#[ignore = "requires a disposable SQL Server TLS fixture"]
async fn relational_contract_sqlserver_catalog_and_snapshot() {
    let (profile, password) = profile(DatabaseKind::Sqlserver);
    let ConnectionConfig::Sqlserver { database, .. } = &profile.config else {
        unreachable!();
    };
    let mut client = Client::open(&profile, Some(&password)).await.unwrap();
    let suffix = Uuid::new_v4().simple().to_string();
    let name = format!("t_{suffix}");
    let view_name = format!("v_{suffix}");
    let table = format!("[dbo].[{name}]");
    let view = format!("[dbo].[{view_name}]");
    client
        .command(&format!(
            "CREATE TABLE {table} (
        id int NOT NULL PRIMARY KEY,
        serial_no int IDENTITY(10,5) NOT NULL,
        label nvarchar(40) COLLATE Latin1_General_100_CI_AS NOT NULL UNIQUE,
        active bit NOT NULL,
        cost decimal(28,9) NOT NULL CHECK (cost >= 0),
        computed AS (cost * 2) PERSISTED)"
        ))
        .await
        .unwrap();
    client
        .command(&format!(
            "CREATE VIEW {view} AS SELECT id, label FROM {table} WHERE active = 1"
        ))
        .await
        .unwrap();
    client
        .command(&format!(
            "INSERT INTO {table} (id, label, active, cost) VALUES (1, N'Example', 1, 2)"
        ))
        .await
        .unwrap();
    let object = ObjectRef {
        catalog: database.clone(),
        schema: Some("dbo".into()),
        name,
        kind: ObjectKind::Table,
        identity: None,
    };
    let detail = client.describe(&object).await.unwrap();
    assert_eq!(detail.identity_columns, ["id"]);
    assert_eq!(detail.columns.len(), 6);
    assert_eq!(detail.columns[0].primary_key_position, Some(1));
    assert!(detail.columns[0].writable);
    assert!(detail.columns[1].generated && !detail.columns[1].writable);
    assert_eq!(detail.columns[2].primary_key_position, None);
    let ddl = detail.ddl.unwrap().to_ascii_uppercase();
    for clause in [
        "IDENTITY(10,5)",
        "DECIMAL(28,9)",
        "NVARCHAR(40)",
        "PRIMARY KEY ([ID])",
        "UNIQUE",
        "CHECK",
        "[COMPUTED] AS",
        "PERSISTED",
    ] {
        assert!(ddl.contains(clause), "Missing {clause} in {ddl}");
    }
    let view = ObjectRef {
        name: view_name,
        kind: ObjectKind::View,
        ..object.clone()
    };
    let view_ddl = client.describe(&view).await.unwrap().ddl.unwrap();
    assert!(view_ddl.contains("WHERE active = 1"), "{view_ddl}");

    let original = BTreeMap::from([
        ("id".into(), Value::Integer(1)),
        ("serial_no".into(), Value::Integer(10)),
        ("label".into(), Value::Text("Example".into())),
        ("active".into(), Value::Boolean(true)),
        ("cost".into(), Value::Decimal("2".into())),
        ("computed".into(), Value::Decimal("4".into())),
    ]);
    let store = SessionStore::default();
    let session = store
        .open(&profile, Uuid::new_v4(), Some(&password))
        .await
        .unwrap();
    let update = || {
        vec![RowChange::Update {
            original: original.clone(),
            values: BTreeMap::from([("cost".into(), Some("2".into()))]),
        }]
    };
    assert_eq!(
        store
            .apply_edits(session, object.clone(), update())
            .await
            .unwrap(),
        1
    );
    client
        .command(&format!("UPDATE {table} SET label=N'example' WHERE id=1"))
        .await
        .unwrap();
    let conflict = store.apply_edits(session, object, update()).await;
    assert!(
        matches!(conflict, Err(SessionError::Remote(RemoteError::Conflict))),
        "{conflict:?}"
    );
    store.close(session).await.unwrap();
    client
        .command(&format!("DROP VIEW [dbo].[v_{suffix}]; DROP TABLE {table}"))
        .await
        .unwrap();
}
