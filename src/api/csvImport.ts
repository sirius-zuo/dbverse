import { invoke } from "@tauri-apps/api/core";
import type { ObjectRef } from "./catalog";
import type { OperationStatus } from "./session";
import type { ConnectionProfile } from "./types";

export interface CsvImportOptions {
  hasHeader: boolean;
  nullToken: string | null;
}

export interface CsvPreview {
  fields: string[];
  sample: (string | null)[][];
}

export interface CsvColumnMapping {
  sourceIndex: number;
  column: string;
}

export function chooseCsvSource(): Promise<string | null> {
  return invoke("choose_csv_source");
}

export function previewCsv(path: string, options: CsvImportOptions): Promise<CsvPreview> {
  return invoke("preview_csv", { path, options });
}

export function startCsvImport(
  profile: ConnectionProfile,
  password: string | null,
  object: ObjectRef,
  path: string,
  options: CsvImportOptions,
  mapping: CsvColumnMapping[],
): Promise<string> {
  return invoke("start_csv_import", { profile, password, object, path, options, mapping });
}

export function pollCsvImport(operation: string): Promise<OperationStatus> {
  return invoke("poll_csv_import", { operation });
}

export function stopCsvImport(operation: string): Promise<void> {
  return invoke("stop_csv_import", { operation });
}

export function releaseCsvImport(operation: string): Promise<void> {
  return invoke("release_csv_import", { operation });
}
