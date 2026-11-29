import { invoke } from "@tauri-apps/api/core";
import type { BrowseSpec } from "./catalog";
import type { OperationState, OperationStatus, ResultPage } from "./session";
import type { ColumnFilter, ConnectionProfile } from "./types";
import type { LanceFilter } from "./lancedb";

export type ExportFormat = "csv" | "json";
export type ExportScope = { kind: "page"; start: number; length: number } | { kind: "full" };
export interface ExportSource {
  kind: "session" | "capture";
  owner: string;
  result: string;
}
export interface ExportStatus {
  state: OperationState;
  rowsWritten: number;
  message: string | null;
}

export type PreviewRequest =
  | { kind: "catalog"; request: BrowseSpec }
  | { kind: "sqliteSorted"; table: string; sortColumn: string | null; sortDirection: string | null;
      filters: [string, ColumnFilter["op"], string][]; globalSearch: string | null }
  | { kind: "lance"; table: string; filters?: LanceFilter[] };

export function startCapturedPreview(owner: string, profile: ConnectionProfile,
  request: PreviewRequest, password?: string): Promise<void> {
  return invoke("start_captured_preview", { owner, profile, request, password: password ?? null });
}

export function capturedPreviewStatus(owner: string): Promise<OperationStatus> {
  return invoke("captured_preview_status", { owner });
}

export function readCapturedPage(owner: string, result: string, start: number, limit: number): Promise<ResultPage> {
  return invoke("captured_preview_page", { owner, result, start, limit });
}

export function releaseCapture(owner: string): Promise<void> {
  return invoke("release_capture", { owner });
}

export function chooseExportDestination(format: ExportFormat): Promise<string | null> {
  return invoke("choose_export_destination", { format });
}

export function exportResult(
  source: ExportSource, scope: ExportScope, format: ExportFormat, destination: string,
): Promise<string> {
  return invoke("export_result", { source, scope, format, destination });
}

export function pollExport(job: string): Promise<ExportStatus> {
  return invoke("poll_export", { job });
}

export function cancelExport(job: string): Promise<void> {
  return invoke("cancel_export", { job });
}

export function releaseExport(job: string): Promise<void> {
  return invoke("release_export", { job });
}
