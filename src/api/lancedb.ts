import { invoke } from "@tauri-apps/api/core";
import type { ResultSet } from "./types";

export interface LanceSearchRequest {
  path: string;
  table: string;
  vectorField: string;
  vector: number[];
  topK: number;
  filters?: LanceFilter[];
}

export type LanceFilterOp = "eq" | "ne" | "lt" | "le" | "gt" | "ge" | "isNull" | "isNotNull";
export interface LanceFilter {
  field: string;
  operator: LanceFilterOp;
  value: string;
}
export interface LanceDatasetDetails {
  fields: Array<{ name: string; databaseType: string; dimension: number | null; filterable: boolean }>;
  indexes: Array<{ name: string; kind: string; columns: string[] }>;
}

export function describeLanceDataset(path: string, table: string): Promise<LanceDatasetDetails> {
  return invoke("lancedb_describe_dataset", { path, table });
}

export function searchLanceDb(
  request: LanceSearchRequest,
  owner?: string,
): Promise<ResultSet> {
  return invoke<ResultSet>("search_lancedb", { request, ...(owner ? { owner } : {}) });
}

export interface LanceDbDatasetInfo {
  name: string;
  columnNames: string[];
  columnTypes: string[];
  rowCount: number;
}

export interface LanceDbQueryRequest {
  path: string;
  table: string;
  offset: number;
  limit: number;
  sortColumn: string | null;
  sortDirection: string | null;
  filters?: LanceFilter[];
}

export function listLanceDbDatasets(
  path: string
): Promise<string[]> {
  return invoke<string[]>("lancedb_list_datasets", { path });
}

export function describeLanceDbVectors(
  path: string,
  table: string,
): Promise<Array<{ name: string; dimension: number }>> {
  return invoke("lancedb_describe_vectors", { path, table });
}

export function queryLanceDbDataset(
  request: LanceDbQueryRequest
): Promise<[LanceDbDatasetInfo, ResultSet]> {
  return invoke<[LanceDbDatasetInfo, ResultSet]>("lancedb_query_dataset", { request });
}
