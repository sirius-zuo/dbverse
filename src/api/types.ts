import type { ObjectRef } from "./catalog";

export type RemoteSqlKind = "mysql" | "mariadb" | "sqlserver";
export type DatabaseKind = "sqlite" | "postgresql" | "lancedb" | "redis" | "neo4j" | RemoteSqlKind;

export type PostgresSslMode = "disable" | "prefer" | "require" | "verifyFull";

export type Neo4jScheme = "bolt" | "boltSecure" | "neo4jRouting" | "neo4jRoutingSecure";

export type ConnectionConfig =
  | { kind: "sqlite"; path: string }
  | {
      kind: "postgresql";
      host: string;
      port: number;
      database: string;
      username: string;
      sslMode: PostgresSslMode;
      tlsRootCertificate?: string;
    }
  | { kind: "lancedb"; path: string }
  | {
      kind: "redis";
      host: string;
      port: number;
      username: string | null;
      db: number;
      keySeparator: string;
      tls?: { rootCertificate: string | null };
    }
  | {
      kind: "neo4j";
      host: string;
      port: number;
      scheme: Neo4jScheme;
      username: string;
      database: string;
    }
  | {
      kind: RemoteSqlKind;
      host: string;
      port: number;
      database: string;
      username: string;
      tls?: { rootCertificate: string | null };
    };

export interface SecretRef {
  key: string;
  label: string;
}

export interface ConnectionProfile {
  id: string;
  displayName: string;
  kind: DatabaseKind;
  config: ConnectionConfig;
  secretRefs: SecretRef[];
  lastUsedAt: string | null;
  ssh?: SshConfig;
}

export interface SshConfig {
  host: string;
  port: number;
  username: string;
  fingerprint: string;
}

export interface ConnectorCapabilities {
  supportsSql: boolean;
  supportsWriteQueries: boolean;
  supportsExplain: boolean;
  supportsTransactions: boolean;
  supportsVectorSearch: boolean;
  supportsEmbeddingSearch: boolean;
  supportsSchemaSql: boolean;
  supportsIndexes: boolean;
  supportsFunctions: boolean;
  supportsKeyBrowse: boolean;
  supportsTtl: boolean;
}

export interface SessionInfo {
  sessionId: string;
  profileId: string;
  kind: DatabaseKind;
  capabilities: ConnectorCapabilities;
}

export type NavigationNodeType =
  | "database"
  | "schema"
  | "table"
  | "view"
  | "index"
  | "trigger"
  | "function"
  | "field"
  | "vectorField";

export interface NavigationNode {
  id: string;
  label: string;
  nodeType: NavigationNodeType;
  children: NavigationNode[];
}

export type ValueType =
  | "null"
  | "boolean"
  | "integer"
  | "float"
  | "decimal"
  | "text"
  | "dateTime"
  | "json"
  | "binary"
  | "vector"
  | "databaseSpecific";

export interface ResultColumn {
  name: string;
  valueType: ValueType;
  databaseType: string | null;
}

export type ResultValue =
  | { type: "null" }
  | { type: "boolean"; value: boolean }
  | { type: "integer"; value: number }
  | { type: "integerText"; value: string }
  | { type: "float"; value: number }
  | { type: "decimal"; value: string }
  | { type: "text"; value: string }
  | { type: "dateTime"; value: string }
  | { type: "json"; value: unknown }
  | { type: "binary"; value: number[] }
  | { type: "vector"; value: number[] }
  | { type: "databaseSpecific"; value: string }
  | { type: "unsupported"; value: string }
  | { type: "undecodable"; value: string };

export interface ResultMetadata {
  rowCount: number;
  elapsedMs: number | null;
  operationId: string | null;
  notice: string | null;
}

export interface ResultSet {
  columns: ResultColumn[];
  rows: ResultValue[][];
  metadata: ResultMetadata;
}

export type Tab =
  | { id: string; type: "new-connection"; kind: DatabaseKind }
  | { id: string; type: "edit-connection"; profile: ConnectionProfile }
  | { id: string; type: "workspace"; profile: ConnectionProfile; unsaved: boolean; sessionPassword?: string };

export interface TableColumn {
  name: string;
  databaseType: string;
  isPrimaryKey: boolean;
}

export interface TableIndex {
  name: string;
  columnNames: string[];
}

export interface TableSchema {
  object?: ObjectRef;
  name: string;
  columns: TableColumn[];
  indexes: TableIndex[];
  rowCount: number;
}

export type FilterOperator = "contains" | "eq" | "gt" | "lt" | "gte" | "lte";

export interface ColumnFilter {
  column: string;
  op: FilterOperator;
  value: string;
}

export type SortDirection = "ASC" | "DESC" | null;

export interface SortConfig {
  column: string;
  direction: SortDirection;
}

/** Represents a selected table for the preview panel */
export interface TableSelection {
  profileId: string;
  tableName: string;
  object?: ObjectRef;
}

/** Represents a selected dataset for the preview panel (LanceDB) */
export interface DatasetSelection {
  profileId: string;
  datasetName: string;
}

export interface LanceDbDatasetSchema {
  name: string;
  columnNames: string[];
  columnTypes: string[];
  rowCount: number;
}

export type RedisResponse =
  | { type: "nil" }
  | { type: "status"; value: string }
  | { type: "integer"; value: number }
  | { type: "bulkString"; value: string }
  | { type: "array"; value: RedisResponse[] };

export type RedisKeyType =
  | "string" | "hash" | "list" | "set" | "zSet" | "stream" | "unknown";

export interface HashField {
  name: string;
  value: string;
}

export interface ZSetEntry {
  member: string;
  score: number;
}

export interface StreamEntry {
  id: string;
  fields: HashField[];
}

export type RedisKeyValue =
  | { kind: "stringVal"; value: string }
  | { kind: "hashVal"; fields: HashField[] }
  | { kind: "listVal"; items: string[] }
  | { kind: "setVal"; members: string[] }
  | { kind: "zSetVal"; entries: ZSetEntry[] }
  | { kind: "streamVal"; entries: StreamEntry[] }
  | { kind: "unknown" };

export interface RedisKeyInfo {
  key: string;
  keyType: RedisKeyType;
  ttl: number | null;
  value: RedisKeyValue;
}

export interface RedisScanResult {
  keys: string[];
  nextCursor: number;
}

export interface Neo4jNode {
  elementId: string;
  labels: string[];
  properties: unknown;
}

export interface Neo4jRelationship {
  elementId: string;
  relType: string;
  startNodeElementId: string;
  endNodeElementId: string;
  properties: unknown;
}

export interface Neo4jGraphData {
  nodes: Neo4jNode[];
  relationships: Neo4jRelationship[];
}

export interface Neo4jQueryResult {
  table: ResultSet;
  graph: Neo4jGraphData;
}
