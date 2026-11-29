// src-tauri/src/connectors/neo4j_connector.rs
use crate::domain::{ConnectionConfig, ConnectionProfile, Neo4jScheme};
use crate::errors::{AppError, AppRuntimeError};
use crate::neo4j_model::{
    BoltLike, Neo4jNeighborPage, Neo4jNode, Neo4jQueryResult, Neo4jRelationship, Neo4jResultBuilder,
    bolt_like_to_json, build_query_result,
};
use crate::result_model::Value;
use crate::operation::{Operation, OperationState};
use crate::transport::{RouteLease, forward_route, ssh_route, tls_client};
use neo4rs::{BoltType, ConfigBuilder, Graph, query};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy)]
enum RoutingIntent {
    Read,
    Write,
}

fn parse_routing_address(address: &str) -> Option<(String, u16)> {
    let (host, port) = if let Some(bracketed) = address.strip_prefix('[') {
        let (host, suffix) = bracketed.split_once("]:")?;
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        (host, suffix)
    } else {
        let (host, port) = address.rsplit_once(':')?;
        if host.chars().any(|ch| matches!(ch, ':' | '[' | ']')) {
            return None;
        }
        (host, port)
    };
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return None;
    }
    let port = port.parse::<u16>().ok().filter(|port| *port != 0)?;
    Some((host.to_owned(), port))
}

fn select_routing_destination(servers: BoltType, intent: RoutingIntent) -> Option<(String, u16)> {
    let BoltType::List(servers) = servers else {
        return None;
    };
    let mut destinations = Vec::new();
    for server in servers.value {
        let BoltType::Map(server) = server else {
            continue;
        };
        let Some(BoltType::String(role)) = server.value.get("role") else {
            continue;
        };
        let Some(BoltType::List(addresses)) = server.value.get("addresses") else {
            continue;
        };
        let role = role.value.to_ascii_uppercase();
        for address in &addresses.value {
            let BoltType::String(address) = address else {
                continue;
            };
            let Some(endpoint) = parse_routing_address(&address.value) else {
                continue;
            };
            destinations.push((role.clone(), endpoint));
        }
    }

    let preferred = match intent {
        RoutingIntent::Read => "READ",
        RoutingIntent::Write => "WRITE",
    };
    destinations
        .iter()
        .find(|(role, _)| role == preferred)
        .or_else(|| {
            if matches!(intent, RoutingIntent::Read) {
                destinations.iter().find(|(role, _)| role == "WRITE")
            } else {
                None
            }
        })
        .map(|(_, endpoint)| endpoint.clone())
}

fn routed_driver_uri(port: u16) -> String {
    format!("bolt://127.0.0.1:{port}")
}

pub fn build_neo4j_uri(profile: &ConnectionProfile) -> Option<String> {
    let ConnectionConfig::Neo4j {
        host, port, scheme, ..
    } = &profile.config
    else {
        return None;
    };
    let scheme_str = match scheme {
        Neo4jScheme::Bolt => "bolt",
        Neo4jScheme::BoltSecure => "bolt+s",
        Neo4jScheme::Neo4jRouting => "neo4j",
        Neo4jScheme::Neo4jRoutingSecure => "neo4j+s",
    };
    Some(format!("{scheme_str}://{host}:{port}"))
}

fn make_conn_error(e: impl std::fmt::Display) -> AppRuntimeError {
    AppRuntimeError::User(AppError::connection_failed(
        "Could not connect to Neo4j.",
        "Check host, port, scheme, username, and password.",
        e,
    ))
}

fn make_query_error(e: impl std::fmt::Display) -> AppRuntimeError {
    AppRuntimeError::User(AppError::query_failed("Cypher query failed.", e))
}

async fn connect(
    profile: &ConnectionProfile,
    password: Option<&str>,
    intent: RoutingIntent,
) -> Result<(Graph, Option<RouteLease>), AppRuntimeError> {
    crate::transport::ensure_crypto_provider();
    let ConnectionConfig::Neo4j {
        host,
        port,
        scheme,
        username,
        database,
        ..
    } = &profile.config
    else {
        return Err(make_conn_error("Not a Neo4j profile"));
    };
    let is_routing = matches!(
        scheme,
        Neo4jScheme::Neo4jRouting | Neo4jScheme::Neo4jRoutingSecure
    );
    let secure = matches!(
        scheme,
        Neo4jScheme::BoltSecure | Neo4jScheme::Neo4jRoutingSecure
    );
    if is_routing && profile.ssh.is_some() {
        let route = ssh_route(profile)
            .await
            .map_err(make_conn_error)?
            .ok_or_else(|| make_conn_error("SSH route disappeared during Neo4j discovery"))?;
        // Discover through the seed's tunnel, then replace it with a lease to
        // the advertised endpoint. neo4rs 0.8 accepts neo4j:// but opens its
        // sockets itself, so letting it follow this table would bypass SSH.
        let seed_tls = secure
            .then(|| tls_client(true, None))
            .transpose()
            .map_err(make_conn_error)?;
        let seed_lease = forward_route(route, host, *port, seed_tls.clone())
            .await
            .map_err(make_conn_error)?;
        let seed_uri = routed_driver_uri(seed_lease.endpoint.port);
        let seed_config = ConfigBuilder::default()
            .uri(seed_uri)
            .user(username.as_str())
            .password(password.unwrap_or(""))
            .db(database.as_str())
            .build()
            .map_err(make_conn_error)?;
        let seed_graph = Graph::connect(seed_config).await.map_err(make_conn_error)?;
        let mut result = seed_graph
            .execute(
                query("CALL dbms.routing.getRoutingTable({}, $database)")
                    .param("database", database.as_str()),
            )
            .await
            .map_err(make_conn_error)?;
        let row = result
            .next()
            .await
            .map_err(make_conn_error)?
            .ok_or_else(|| make_conn_error("Neo4j returned an empty routing table"))?;
        let servers = row.get::<BoltType>("servers").map_err(make_conn_error)?;
        let (destination_host, destination_port) = select_routing_destination(servers, intent)
            .ok_or_else(|| make_conn_error("Neo4j returned no usable server for this operation"))?;
        drop(result);
        drop(seed_graph);
        drop(seed_lease);

        let destination_route = ssh_route(profile)
            .await
            .map_err(make_conn_error)?
            .ok_or_else(|| make_conn_error("SSH route disappeared during Neo4j discovery"))?;
        let destination_lease = forward_route(
            destination_route,
            &destination_host,
            destination_port,
            seed_tls,
        )
        .await
        .map_err(make_conn_error)?;
        let config = ConfigBuilder::default()
            .uri(routed_driver_uri(destination_lease.endpoint.port))
            .user(username.as_str())
            .password(password.unwrap_or(""))
            .db(database.as_str())
            .build()
            .map_err(make_conn_error)?;
        let graph = Graph::connect(config).await.map_err(make_conn_error)?;
        return Ok((graph, Some(destination_lease)));
    }
    let route = ssh_route(profile).await.map_err(make_conn_error)?;
    let lease = if let Some(route) = route {
        let tls = secure
            .then(|| tls_client(true, None))
            .transpose()
            .map_err(make_conn_error)?;
        Some(
            forward_route(route, host, *port, tls)
                .await
                .map_err(make_conn_error)?,
        )
    } else {
        None
    };
    let uri = if let Some(lease) = &lease {
        let driver_scheme = match scheme {
            Neo4jScheme::Neo4jRouting | Neo4jScheme::Neo4jRoutingSecure => "neo4j",
            _ => "bolt",
        };
        format!("{driver_scheme}://127.0.0.1:{}", lease.endpoint.port)
    } else {
        build_neo4j_uri(profile).ok_or_else(|| make_conn_error("Not a Neo4j profile"))?
    };
    let config = ConfigBuilder::default()
        .uri(uri)
        .user(username.as_str())
        .password(password.unwrap_or(""))
        .db(database.as_str())
        .build()
        .map_err(make_conn_error)?;
    Ok((
        Graph::connect(config).await.map_err(make_conn_error)?,
        lease,
    ))
}

// Adapter from `neo4rs::BoltType` (the live driver's dynamic value type) into
// our connector-agnostic `BoltLike` (see `neo4j_model::BoltLike`). This is
// the one piece of this file that depends on the exact `neo4rs` API surface;
// if it fails to compile against the installed crate version, run
// `cargo doc -p neo4rs --no-deps --open` and adjust the field/method names
// below — the surrounding match structure should not need to change.
fn bolt_type_to_bolt_like(value: BoltType) -> BoltLike {
    match value {
        BoltType::Null(_) => BoltLike::Scalar(Value::Null),
        BoltType::Boolean(b) => BoltLike::Scalar(Value::Boolean(b.value)),
        BoltType::Integer(i) => BoltLike::Scalar(Value::Integer(i.value)),
        BoltType::Float(f) => BoltLike::Scalar(Value::Float(f.value)),
        BoltType::String(s) => BoltLike::Scalar(Value::Text(s.value)),
        BoltType::List(list) => {
            BoltLike::List(list.value.into_iter().map(bolt_type_to_bolt_like).collect())
        }
        BoltType::Map(map) => BoltLike::Map(
            map.value
                .into_iter()
                .map(|(k, v)| (k.value, bolt_type_to_bolt_like(v)))
                .collect::<BTreeMap<_, _>>(),
        ),
        BoltType::Node(bolt_node) => {
            let node = neo4rs::Node::new(bolt_node);
            BoltLike::Node(Neo4jNode {
                // neo4rs 0.8 has no string element_id API; this is the stringified numeric Bolt id,
                // not a true Neo4j-5 element ID. Unique only within this query result, not stable across executions.
                element_id: node.id().to_string(),
                labels: node.labels().into_iter().map(|l| l.to_string()).collect(),
                properties: properties_json(node.keys(), |key| node.get::<BoltType>(key)),
            })
        }
        BoltType::Relation(bolt_rel) => {
            let rel = neo4rs::Relation::new(bolt_rel);
            BoltLike::Relationship(Neo4jRelationship {
                // neo4rs 0.8 has no string element_id API; these are stringified numeric Bolt ids,
                // not true Neo4j-5 element IDs. Unique only within this query result, not stable across executions.
                element_id: rel.id().to_string(),
                rel_type: rel.typ().to_string(),
                start_node_element_id: rel.start_node_id().to_string(),
                end_node_element_id: rel.end_node_id().to_string(),
                properties: properties_json(rel.keys(), |key| rel.get::<BoltType>(key)),
            })
        }
        other => BoltLike::Scalar(Value::DatabaseSpecific(format!("{other:?}"))),
    }
}

// `neo4rs::Node` and `neo4rs::Relation` both expose `.keys() -> Vec<&str>` and
// `.get::<T>(key) -> Result<T, _>` with the same shape but share no common
// trait in the crate, so this takes the already-resolved keys/getter rather
// than the entity itself.
fn properties_json<'a>(
    keys: Vec<&'a str>,
    get: impl Fn(&str) -> Result<BoltType, neo4rs::DeError>,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for key in keys {
        if let Ok(value) = get(key) {
            map.insert(
                key.to_string(),
                bolt_like_to_json(&bolt_type_to_bolt_like(value)),
            );
        }
    }
    serde_json::Value::Object(map)
}

pub async fn execute_neo4j_query(
    profile: &ConnectionProfile,
    password: Option<&str>,
    cypher: &str,
) -> Result<Neo4jQueryResult, AppRuntimeError> {
    execute_neo4j_query_with_intent(profile, password, cypher, RoutingIntent::Write).await
}

pub(crate) async fn execute_neo4j_query_captured(
    profile: &ConnectionProfile,
    password: Option<&str>,
    cypher: &str,
    capture: Arc<Operation>,
) -> Result<Neo4jQueryResult, AppRuntimeError> {
    execute_neo4j_query_with_intent_and_capture(profile, password, cypher, RoutingIntent::Write, Some(capture)).await
}

async fn execute_neo4j_read_query(
    profile: &ConnectionProfile,
    password: Option<&str>,
    cypher: &str,
) -> Result<Neo4jQueryResult, AppRuntimeError> {
    execute_neo4j_query_with_intent(profile, password, cypher, RoutingIntent::Read).await
}

async fn execute_neo4j_query_with_intent(
    profile: &ConnectionProfile,
    password: Option<&str>,
    cypher: &str,
    intent: RoutingIntent,
) -> Result<Neo4jQueryResult, AppRuntimeError> {
    execute_neo4j_query_with_intent_and_capture(profile, password, cypher, intent, None).await
}

async fn execute_neo4j_query_with_intent_and_capture(
    profile: &ConnectionProfile,
    password: Option<&str>,
    cypher: &str,
    intent: RoutingIntent,
    capture: Option<Arc<Operation>>,
) -> Result<Neo4jQueryResult, AppRuntimeError> {
    let (graph, _lease) = connect(profile, password, intent).await?;
    let mut stream = graph
        .execute(query(cypher))
        .await
        .map_err(make_query_error)?;

    let column_names = stream.columns();
    let mut builder = Neo4jResultBuilder::new(column_names.clone());
    let columns = builder.columns();
    let mut rows: Vec<Vec<BoltLike>> = Vec::new();

    if let Some(capture) = &capture {
        capture.publish(columns).map_err(make_query_error)?;
    }

    loop {
        match stream.next().await {
            Ok(Some(row)) => {
                let values = column_names
                    .iter()
                    .map(|key| {
                        row.get::<BoltType>(key)
                            .map(bolt_type_to_bolt_like)
                            .unwrap_or(BoltLike::Scalar(Value::Null))
                    })
                    .collect();
                if let Some(capture) = &capture {
                    let converted = builder.push_row(values);
                    capture.append(&converted).map_err(make_query_error)?;
                } else {
                    rows.push(values);
                }
            }
            Ok(None) => break,
            Err(e) => return Err(make_query_error(e)),
        }
    }

    if let Some(capture) = capture {
        let mut result = builder.finish();
        capture.update_columns(result.table.columns.clone());
        capture.finish(OperationState::Completed, None, None);
        let status = capture.status();
        result.table.rows = match status.result_id {
            Some(id) => capture.page(id, 0, 100).map_err(make_query_error)?.result.rows,
            None => Vec::new(),
        };
        result.table.metadata.operation_id = status.result_id.map(|id| id.to_string());
        result.table.metadata.row_count = status.fetched_rows;
        result.table.metadata.elapsed_ms = Some(status.elapsed_ms.into());
        Ok(result)
    } else {
        let mut value_rows = Vec::with_capacity(rows.len());
        for row in rows { value_rows.push(builder.push_row(row)); }
        let mut result = builder.finish();
        result.table.rows = value_rows;
        Ok(result)
    }
}

pub async fn expand_neo4j_neighbors(
    profile: &ConnectionProfile,
    password: Option<&str>,
    node_id: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<Neo4jNeighborPage, AppRuntimeError> {
    // The Bolt version negotiated by neo4rs 0.8 exposes numeric identities.
    // Keep them as strings across the UI boundary to preserve all bits.
    let node: i64 = node_id.parse().map_err(make_query_error)?;
    let after: i64 = cursor
        .map(str::parse)
        .transpose()
        .map_err(make_query_error)?
        .unwrap_or(-1);
    let limit = limit.clamp(1, 100) as usize;
    let (graph, _lease) = connect(profile, password, RoutingIntent::Read).await?;
    let mut stream = graph
        .execute(
            query(
                "MATCH (n) WHERE id(n) = $node
         MATCH (n)-[r]-() WHERE id(r) > $after
         WITH DISTINCT r ORDER BY id(r) LIMIT $take
         RETURN startNode(r) AS source, r AS edge, endNode(r) AS target, id(r) AS identity
         ORDER BY identity",
            )
            .param("node", node)
            .param("after", after)
            .param("take", limit as i64 + 1),
        )
        .await
        .map_err(make_query_error)?;
    let columns = ["source", "edge", "target"];
    let mut rows = Vec::with_capacity(limit);
    let mut last = None;
    let mut next_cursor = None;
    while let Some(row) = stream.next().await.map_err(make_query_error)? {
        if rows.len() == limit {
            next_cursor = last.take();
            continue;
        }
        last = Some(
            row.get::<i64>("identity")
                .map_err(make_query_error)?
                .to_string(),
        );
        let values = columns
            .iter()
            .map(|column| {
                row.get::<BoltType>(column)
                    .map(bolt_type_to_bolt_like)
                    .map_err(make_query_error)
            })
            .collect::<Result<Vec<_>, _>>()?;
        rows.push(values);
    }
    Ok(Neo4jNeighborPage {
        graph: build_query_result(columns.into_iter().map(str::to_owned).collect(), rows).graph,
        next_cursor,
    })
}

async fn list_single_text_column(
    profile: &ConnectionProfile,
    password: Option<&str>,
    cypher: &str,
) -> Result<Vec<String>, AppRuntimeError> {
    let result = execute_neo4j_read_query(profile, password, cypher).await?;
    Ok(result
        .table
        .rows
        .into_iter()
        .filter_map(|row| row.into_iter().next())
        .filter_map(|value| match value {
            Value::Text(s) => Some(s),
            _ => None,
        })
        .collect())
}

pub async fn list_neo4j_labels(
    profile: &ConnectionProfile,
    password: Option<&str>,
) -> Result<Vec<String>, AppRuntimeError> {
    list_single_text_column(profile, password, "CALL db.labels()").await
}

pub async fn list_neo4j_relationship_types(
    profile: &ConnectionProfile,
    password: Option<&str>,
) -> Result<Vec<String>, AppRuntimeError> {
    list_single_text_column(profile, password, "CALL db.relationshipTypes()").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::DatabaseKind;
    use uuid::Uuid;

    fn neo4j_profile(scheme: Neo4jScheme) -> ConnectionProfile {
        ConnectionProfile {
            id: Uuid::new_v4(),
            display_name: "test".into(),
            kind: DatabaseKind::Neo4j,
            config: ConnectionConfig::Neo4j {
                host: "localhost".into(),
                port: 7687,
                scheme,
                username: "neo4j".into(),
                database: "neo4j".into(),
            },
            secret_refs: vec![],
            last_used_at: None,
            ssh: None,
        }
    }

    #[test]
    fn parses_advertised_ipv4_and_ipv6_addresses() {
        assert_eq!(
            parse_routing_address("db.internal:7687"),
            Some(("db.internal".into(), 7687))
        );
        assert_eq!(
            parse_routing_address("[2001:db8::1]:7688"),
            Some(("2001:db8::1".into(), 7688))
        );
    }

    #[test]
    fn rejects_malformed_advertised_addresses() {
        for address in [
            "",
            "db.internal",
            "db.internal:0",
            "db.internal:65536",
            "2001:db8::1:7687",
            "[::1]:nope",
        ] {
            assert_eq!(parse_routing_address(address), None, "{address}");
        }
    }

    #[test]
    fn selects_read_and_write_destinations_by_role() {
        fn server(role: &str, address: &str) -> BoltType {
            let mut map = neo4rs::BoltMap::new();
            map.put("role".into(), BoltType::from(role));
            map.put(
                "addresses".into(),
                BoltType::List(vec![BoltType::from(address)].into()),
            );
            BoltType::Map(map)
        }

        let servers: BoltType = vec![
            server("READ", "reader.internal:7687"),
            server("WRITE", "writer.internal:7687"),
        ]
        .into();
        assert_eq!(
            select_routing_destination(servers.clone(), RoutingIntent::Read),
            Some(("reader.internal".into(), 7687))
        );
        assert_eq!(
            select_routing_destination(servers, RoutingIntent::Write),
            Some(("writer.internal".into(), 7687))
        );
    }

    #[tokio::test]
    #[ignore = "requires a disposable Neo4j fixture"]
    async fn captured_query_preserves_projection_order_and_pages_streamed_rows() {
        use crate::test_support::required_env;
        let mut profile = neo4j_profile(Neo4jScheme::Bolt);
        if let ConnectionConfig::Neo4j { port, .. } = &mut profile.config {
            *port = required_env("DBVERSE_TEST_NEO4J_PORT").parse().unwrap();
        }
        let password = required_env("DBVERSE_TEST_NEO4J_PASSWORD");
        let capture = Arc::new(Operation::new());
        let result = execute_neo4j_query_captured(
            &profile,
            Some(&password),
            "UNWIND range(1, 105) AS i RETURN i AS z, i * 2 AS a",
            capture.clone(),
        ).await.unwrap();
        assert_eq!(result.table.columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["z", "a"]);
        assert_eq!(result.table.rows.len(), 100);
        assert_eq!(result.table.rows[0], vec![Value::Integer(1), Value::Integer(2)]);
        assert_eq!(result.table.metadata.row_count, 105);
        let id = capture.status().result_id.unwrap();
        let last_page = capture.page(id, 100, 100).unwrap();
        assert_eq!(last_page.result.rows.len(), 5);
        assert_eq!(last_page.next_offset, None);

        let empty = execute_neo4j_query_captured(
            &profile,
            Some(&password),
            "UNWIND [] AS i RETURN i AS z, i + 1 AS a",
            Arc::new(Operation::new()),
        ).await.unwrap();
        assert_eq!(empty.table.columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["z", "a"]);
        assert!(empty.table.rows.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires a disposable Neo4j fixture"]
    async fn neo4j_neighbors() {
        use crate::test_support::required_env;
        let mut profile = neo4j_profile(Neo4jScheme::Bolt);
        if let ConnectionConfig::Neo4j { port, .. } = &mut profile.config {
            *port = required_env("DBVERSE_TEST_NEO4J_PORT").parse().unwrap();
        }
        let password = required_env("DBVERSE_TEST_NEO4J_PASSWORD");
        let (neo4j, _lease) = connect(&profile, Some(&password), RoutingIntent::Write)
            .await
            .unwrap();
        let fixture = Uuid::new_v4().to_string();
        let create =
            "CREATE (n:NeighborTest {fixture:$fixture}), (m:NeighborTest {fixture:$fixture}),
            (n)-[:NEIGHBOR {kind:'self'}]->(n), (n)-[:NEIGHBOR {kind:'out'}]->(m),
            (n)-[:NEIGHBOR {kind:'parallel'}]->(m), (m)-[:NEIGHBOR {kind:'in'}]->(n)
            WITH n UNWIND range(1, 107) AS item
            CREATE (n)-[:NEIGHBOR]->(:NeighborTest {fixture:$fixture, item:item})
            RETURN DISTINCT id(n) AS id";
        let mut result = neo4j
            .execute(query(create).param("fixture", fixture.clone()))
            .await
            .unwrap();
        let node = result
            .next()
            .await
            .unwrap()
            .unwrap()
            .get::<i64>("id")
            .unwrap()
            .to_string();
        assert!(result.next().await.unwrap().is_none());
        drop(result);

        let page = expand_neo4j_neighbors(&profile, Some(&password), &node, None, 200)
            .await
            .unwrap();
        let mut edges = page.graph.relationships;
        assert_eq!(edges.len(), 100);
        let next = page.next_cursor.unwrap();
        let more = expand_neo4j_neighbors(&profile, Some(&password), &node, Some(&next), 100)
            .await
            .unwrap();
        assert_eq!(more.graph.relationships.len(), 11);
        assert!(more.next_cursor.is_none());
        edges.extend(more.graph.relationships);
        let reloaded = expand_neo4j_neighbors(&profile, Some(&password), &node, None, 1)
            .await
            .unwrap();
        assert_eq!(
            reloaded.graph.relationships[0].element_id,
            edges[0].element_id
        );
        assert_eq!(
            edges
                .iter()
                .map(|edge| &edge.element_id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            111
        );
        for kind in ["self", "out", "parallel", "in"] {
            let edge = edges
                .iter()
                .find(|edge| edge.properties["kind"] == kind)
                .unwrap();
            if kind != "in" {
                assert_eq!(edge.start_node_element_id, node);
            }
            if kind == "in" || kind == "self" {
                assert_eq!(edge.end_node_element_id, node);
            }
        }
        neo4j
            .run(
                query("MATCH (n:NeighborTest {fixture:$fixture}) DETACH DELETE n")
                    .param("fixture", fixture),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires disposable Neo4j and bastion fixtures"]
    async fn neo4j_routing_discovery_uses_bastion_for_seed_and_destination() {
        use crate::test_support::{TEST_SSH_PASSWORD, required_env, test_bastion};

        let port = required_env("DBVERSE_TEST_NEO4J_ROUTING_PORT").parse().unwrap();
        let destination = required_env("DBVERSE_TEST_NEO4J_ROUTING_DESTINATION_PORT").parse().unwrap();
        assert_ne!(port, destination);
        let password = required_env("DBVERSE_TEST_NEO4J_PASSWORD");
        let bastion = test_bastion(vec![port, destination]).await;
        let mut profile = neo4j_profile(Neo4jScheme::Neo4jRouting);
        if let ConnectionConfig::Neo4j {
            port: profile_port, ..
        } = &mut profile.config
        {
            *profile_port = port;
        }
        profile.ssh = Some(bastion.config.clone());
        crate::transport::update_ssh_secret(profile.id, Some(TEST_SSH_PASSWORD.into()));

        let result = execute_neo4j_query(&profile, Some(&password), "RETURN 1 AS value")
            .await
            .unwrap();
        assert_eq!(result.table.rows, vec![vec![Value::Integer(1)]]);

        let read_result = execute_neo4j_read_query(&profile, Some(&password), "RETURN 2 AS value")
            .await
            .unwrap();
        assert_eq!(read_result.table.rows, vec![vec![Value::Integer(2)]]);
        crate::transport::update_ssh_secret(profile.id, None);
    }

    #[test]
    fn uri_bolt() {
        let profile = neo4j_profile(Neo4jScheme::Bolt);
        assert_eq!(build_neo4j_uri(&profile).unwrap(), "bolt://localhost:7687");
    }

    #[test]
    fn uri_bolt_secure() {
        let profile = neo4j_profile(Neo4jScheme::BoltSecure);
        assert_eq!(
            build_neo4j_uri(&profile).unwrap(),
            "bolt+s://localhost:7687"
        );
    }

    #[test]
    fn uri_neo4j_routing() {
        let profile = neo4j_profile(Neo4jScheme::Neo4jRouting);
        assert_eq!(build_neo4j_uri(&profile).unwrap(), "neo4j://localhost:7687");
    }

    #[test]
    fn uri_neo4j_routing_secure() {
        let profile = neo4j_profile(Neo4jScheme::Neo4jRoutingSecure);
        assert_eq!(
            build_neo4j_uri(&profile).unwrap(),
            "neo4j+s://localhost:7687"
        );
    }

    #[test]
    fn uri_wrong_kind_returns_none() {
        let profile = ConnectionProfile {
            id: Uuid::new_v4(),
            display_name: "test".into(),
            kind: DatabaseKind::Sqlite,
            config: ConnectionConfig::Sqlite {
                path: "/tmp/test.db".into(),
            },
            secret_refs: vec![],
            last_used_at: None,
            ssh: None,
        };
        assert!(build_neo4j_uri(&profile).is_none());
    }
}
