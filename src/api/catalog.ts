import { invoke } from "@tauri-apps/api/core";
import type { ConnectionProfile, ResultSet, ResultValue } from "./types";

export interface ObjectRef {
  catalog: string;
  schema: string | null;
  name: string;
  kind: "schema" | "table" | "view" | "materializedView" | "function";
  identity: string | null;
}

export interface ForeignKey {
  name: string;
  columns: string[];
  target: ObjectRef;
  targetColumns: string[];
}

export interface ObjectDetail {
  ddl: string | null;
  editable?: boolean;
  identityColumns?: string[];
  columns: Array<{
    name: string;
    databaseType: string;
    nullable: boolean;
    defaultExpression: string | null;
    primaryKeyPosition: number | null;
    writable?: boolean;
    generated?: boolean;
  }>;
  indexes: Array<{ name: string; ddl: string }>;
  triggers: Array<{ name: string; ddl: string }>;
  foreignKeys: ForeignKey[];
}

export interface BrowseSpec {
  object: ObjectRef;
  sort: Array<{ column: string; descending: boolean }>;
  filters: Array<{ column: string; value: ResultValue }>;
}

export interface BrowsePage {
  result: ResultSet;
  start: number;
  nextOffset: number | null;
}

export function objectKey(object: ObjectRef): string {
  return JSON.stringify([object.catalog, object.schema, object.name, object.kind, object.identity]);
}

export function listCatalog(profile: ConnectionProfile, password: string | null): Promise<ObjectRef[]> {
  return invoke("list_catalog", { profile, password });
}

export function describeCatalogObject(
  profile: ConnectionProfile,
  password: string | null,
  object: ObjectRef,
): Promise<ObjectDetail> {
  return invoke("describe_catalog_object", { profile, password, object });
}

export function browseCatalogRows(
  profile: ConnectionProfile,
  password: string | null,
  request: BrowseSpec,
  start: number,
  limit: number,
): Promise<BrowsePage> {
  return invoke("browse_catalog_rows", { profile, password, request, start, limit });
}
