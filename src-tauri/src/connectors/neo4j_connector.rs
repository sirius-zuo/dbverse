// src-tauri/src/connectors/neo4j_connector.rs
use crate::domain::{ConnectionConfig, ConnectionProfile, Neo4jScheme};
use crate::errors::{AppError, AppRuntimeError};
use crate::neo4j_model::{
    bolt_like_to_json, build_query_result, BoltLike, Neo4jNeighborPage, Neo4jNode, Neo4jQueryResult,
    Neo4jRelationship,
};
use crate::result_model::Value;
use neo4rs::{query, BoltType, ConfigBuilder, Graph};
use std::collections::BTreeMap;
use crate::transport::{forward_route, ssh_route, tls_client, RouteLease};

pub fn build_neo4j_uri(profile: &ConnectionProfile) -> Option<String> {
    let ConnectionConfig::Neo4j { host, port, scheme, .. } = &profile.config else {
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
) -> Result<(Graph, Option<RouteLease>), AppRuntimeError> {
    let ConnectionConfig::Neo4j { host, port, scheme, username, database, .. } = &profile.config else {
        return Err(make_conn_error("Not a Neo4j profile"));
    };
    let route = ssh_route(profile).await.map_err(make_conn_error)?;
    let lease = if let Some(route) = route {
        let secure = matches!(scheme, Neo4jScheme::BoltSecure | Neo4jScheme::Neo4jRoutingSecure);
        let tls = secure.then(|| tls_client(true, None)).transpose().map_err(make_conn_error)?;
        Some(forward_route(route, host, *port, tls).await.map_err(make_conn_error)?)
    } else { None };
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
    Ok((Graph::connect(config).await.map_err(make_conn_error)?, lease))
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
            map.insert(key.to_string(), bolt_like_to_json(&bolt_type_to_bolt_like(value)));
        }
    }
    serde_json::Value::Object(map)
}

pub async fn execute_neo4j_query(
    profile: &ConnectionProfile,
    password: Option<&str>,
    cypher: &str,
) -> Result<Neo4jQueryResult, AppRuntimeError> {
    let (graph, _lease) = connect(profile, password).await?;
    let mut stream = graph.execute(query(cypher)).await.map_err(make_query_error)?;

    let mut column_names: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<BoltLike>> = Vec::new();

    loop {
        match stream.next().await {
            Ok(Some(row)) => {
                if column_names.is_empty() {
                    column_names = row
                        .to_strict::<BTreeMap<String, serde::de::IgnoredAny>>()
                        .map(|attributes| attributes.into_keys().collect())
                        .map_err(make_query_error)?;
                }
                let values = column_names
                    .iter()
                    .map(|key| {
                        row.get::<BoltType>(key)
                            .map(bolt_type_to_bolt_like)
                            .unwrap_or(BoltLike::Scalar(Value::Null))
                    })
                    .collect();
                rows.push(values);
            }
            Ok(None) => break,
            Err(e) => return Err(make_query_error(e)),
        }
    }

    Ok(build_query_result(column_names, rows))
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
    let after: i64 = cursor.map(str::parse).transpose().map_err(make_query_error)?.unwrap_or(-1);
    let limit = limit.clamp(1, 100) as usize;
    let (graph, _lease) = connect(profile, password).await?;
    let mut stream = graph.execute(query(
        "MATCH (n) WHERE id(n) = $node
         MATCH (n)-[r]-() WHERE id(r) > $after
         WITH DISTINCT r ORDER BY id(r) LIMIT $take
         RETURN startNode(r) AS source, r AS edge, endNode(r) AS target, id(r) AS identity
         ORDER BY identity",
    ).param("node", node).param("after", after).param("take", limit as i64 + 1))
        .await.map_err(make_query_error)?;
    let columns = ["source", "edge", "target"];
    let mut rows = Vec::with_capacity(limit);
    let mut last = None;
    let mut next_cursor = None;
    while let Some(row) = stream.next().await.map_err(make_query_error)? {
        if rows.len() == limit {
            next_cursor = last.take();
            continue;
        }
        last = Some(row.get::<i64>("identity").map_err(make_query_error)?.to_string());
        let values = columns.iter().map(|column|
            row.get::<BoltType>(column).map(bolt_type_to_bolt_like).map_err(make_query_error)
        ).collect::<Result<Vec<_>, _>>()?;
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
    let result = execute_neo4j_query(profile, password, cypher).await?;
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

    #[tokio::test]
    #[ignore = "requires a disposable Neo4j fixture"]
    async fn neo4j_neighbors() {
        use crate::test_support::required_env;
        let mut profile = neo4j_profile(Neo4jScheme::Bolt);
        if let ConnectionConfig::Neo4j { port, .. } = &mut profile.config {
            *port = required_env("DBVERSE_TEST_NEO4J_PORT").parse().unwrap();
        }
        let password = required_env("DBVERSE_TEST_NEO4J_PASSWORD");
        let (neo4j, _lease) = connect(&profile, Some(&password)).await.unwrap();
        let fixture = Uuid::new_v4().to_string();
        let create = "CREATE (n:NeighborTest {fixture:$fixture}), (m:NeighborTest {fixture:$fixture}),
            (n)-[:NEIGHBOR {kind:'self'}]->(n), (n)-[:NEIGHBOR {kind:'out'}]->(m),
            (n)-[:NEIGHBOR {kind:'parallel'}]->(m), (m)-[:NEIGHBOR {kind:'in'}]->(n)
            WITH n UNWIND range(1, 107) AS item
            CREATE (n)-[:NEIGHBOR]->(:NeighborTest {fixture:$fixture, item:item})
            RETURN DISTINCT id(n) AS id";
        let mut result = neo4j.execute(query(create).param("fixture", fixture.clone())).await.unwrap();
        let node = result.next().await.unwrap().unwrap().get::<i64>("id").unwrap().to_string();
        assert!(result.next().await.unwrap().is_none());
        drop(result);

        let page = expand_neo4j_neighbors(&profile, Some(&password), &node, None, 200).await.unwrap();
        let mut edges = page.graph.relationships;
        assert_eq!(edges.len(), 100);
        let next = page.next_cursor.unwrap();
        let more = expand_neo4j_neighbors(&profile, Some(&password), &node, Some(&next), 100).await.unwrap();
        assert_eq!(more.graph.relationships.len(), 11);
        assert!(more.next_cursor.is_none());
        edges.extend(more.graph.relationships);
        let reloaded = expand_neo4j_neighbors(&profile, Some(&password), &node, None, 1).await.unwrap();
        assert_eq!(reloaded.graph.relationships[0].element_id, edges[0].element_id);
        assert_eq!(edges.iter().map(|edge| &edge.element_id).collect::<std::collections::HashSet<_>>().len(), 111);
        for kind in ["self", "out", "parallel", "in"] {
            let edge = edges.iter().find(|edge| edge.properties["kind"] == kind).unwrap();
            if kind != "in" { assert_eq!(edge.start_node_element_id, node); }
            if kind == "in" || kind == "self" { assert_eq!(edge.end_node_element_id, node); }
        }
        neo4j.run(query("MATCH (n:NeighborTest {fixture:$fixture}) DETACH DELETE n")
            .param("fixture", fixture)).await.unwrap();
    }

    #[test]
    fn uri_bolt() {
        let profile = neo4j_profile(Neo4jScheme::Bolt);
        assert_eq!(build_neo4j_uri(&profile).unwrap(), "bolt://localhost:7687");
    }

    #[test]
    fn uri_bolt_secure() {
        let profile = neo4j_profile(Neo4jScheme::BoltSecure);
        assert_eq!(build_neo4j_uri(&profile).unwrap(), "bolt+s://localhost:7687");
    }

    #[test]
    fn uri_neo4j_routing() {
        let profile = neo4j_profile(Neo4jScheme::Neo4jRouting);
        assert_eq!(build_neo4j_uri(&profile).unwrap(), "neo4j://localhost:7687");
    }

    #[test]
    fn uri_neo4j_routing_secure() {
        let profile = neo4j_profile(Neo4jScheme::Neo4jRoutingSecure);
        assert_eq!(build_neo4j_uri(&profile).unwrap(), "neo4j+s://localhost:7687");
    }

    #[test]
    fn uri_wrong_kind_returns_none() {
        let profile = ConnectionProfile {
            id: Uuid::new_v4(),
            display_name: "test".into(),
            kind: DatabaseKind::Sqlite,
            config: ConnectionConfig::Sqlite { path: "/tmp/test.db".into() },
            secret_refs: vec![],
            last_used_at: None,
            ssh: None,
        };
        assert!(build_neo4j_uri(&profile).is_none());
    }
}
