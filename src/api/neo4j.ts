import { invoke } from "@tauri-apps/api/core";
import type { ConnectionProfile, Neo4jGraphData, Neo4jQueryResult } from "./types";

export type Neo4jNeighborPage = Neo4jGraphData & { nextCursor: string | null };
export type ExpandNeo4jNeighbors = (nodeId: string, cursor: string | null) => Promise<Neo4jNeighborPage>;

export function neo4jExpandNeighbors(
  profile: ConnectionProfile,
  password: string | null,
  nodeId: string,
  cursor: string | null,
  limit = 50,
): Promise<Neo4jNeighborPage> {
  return invoke("neo4j_expand_neighbors", { profile, password, nodeId, cursor, limit });
}

export function neo4jExecuteQuery(
  profile: ConnectionProfile,
  password: string | null,
  cypher: string,
  owner?: string,
): Promise<Neo4jQueryResult> {
  return invoke("neo4j_execute_query", { profile, password, cypher, ...(owner ? { owner } : {}) });
}

export function neo4jListLabels(
  profile: ConnectionProfile,
  password: string | null,
): Promise<string[]> {
  return invoke("neo4j_list_labels", { profile, password });
}

export function neo4jListRelationshipTypes(
  profile: ConnectionProfile,
  password: string | null,
): Promise<string[]> {
  return invoke("neo4j_list_relationship_types", { profile, password });
}
