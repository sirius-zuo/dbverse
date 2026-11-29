import { invoke } from "@tauri-apps/api/core";
import type { ConnectionProfile, ResultSet } from "./types";
import type { ObjectRef } from "./catalog";
import type { RowChange } from "../components/RowEditPanel";

export function applyRowEdits(session: string, object: ObjectRef, changes: RowChange[]): Promise<number> {
  return invoke("apply_row_edits", { session, object, changes });
}

export type OperationState = "running" | "cancellationRequested" | "completed" | "cancelled" | "failed" | "unknown";

export interface OperationStatus {
  id: string;
  state: OperationState;
  resultId: string | null;
  elapsedMs: number;
  fetchedRows: number;
  affectedRows: number | null;
  message: string | null;
}

export interface ResultPage {
  result: ResultSet;
  start: number;
  nextOffset: number | null;
}

export function isTerminal(state: OperationState): boolean {
  return state !== "running" && state !== "cancellationRequested";
}

export function openSqlSession(profile: ConnectionProfile, tabId: string, password: string | null): Promise<string> {
  return invoke("open_session", { profile, tabId, password });
}

export function startSql(session: string, sql: string): Promise<string> {
  return invoke("start_sql", { session, sql });
}

export function pollOperation(session: string, operation: string): Promise<OperationStatus> {
  return invoke("poll_operation", { session, operation });
}

export function readPage(session: string, result: string, start: number, limit: number): Promise<ResultPage> {
  return invoke("read_page", { session, result, start, limit });
}

export function stopOperation(session: string, operation: string): Promise<void> {
  return invoke("stop_operation", { session, operation });
}

export function closeSqlSession(session: string): Promise<void> {
  return invoke("close_session", { session });
}

export type TransactionMode = "auto" | "manual";
export type TransactionPhase = "idle" | "pending" | "failed" | "unknown";
export type TransactionAction = "commit" | "rollback";

export interface TransactionState {
  mode: TransactionMode;
  phase: TransactionPhase;
}

export function sessionTransaction(session: string): Promise<TransactionState> {
  return invoke("session_transaction", { session });
}

export function tabTransaction(tabId: string): Promise<[string, TransactionState] | null> {
  return invoke("tab_transaction", { tabId });
}

export function setTransactionMode(session: string, mode: TransactionMode): Promise<TransactionState> {
  return invoke("set_transaction_mode", { session, mode });
}

export function finishTransaction(session: string, action: TransactionAction): Promise<TransactionState> {
  return invoke("finish_transaction", { session, action });
}

export interface PlanNode {
  operation: string;
  relation: string | null;
  startupCost: number;
  totalCost: number;
  estimatedRows: number;
  children: PlanNode[];
}

export function explainRead(session: string, sql: string): Promise<PlanNode> {
  return invoke("explain_read", { session, sql });
}
