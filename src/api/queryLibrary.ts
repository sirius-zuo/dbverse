import { invoke } from "@tauri-apps/api/core";

export interface HistoryEntry {
  id: number;
  text: string;
  succeeded: boolean;
  ranAt: string;
}

export interface SavedQuery {
  id: string;
  name: string;
  text: string;
}

export interface QueryLibraryResult {
  history: HistoryEntry[];
  saved: SavedQuery[];
}

const historyChangeEvent = "dbverse:query-history";

export function readQueryLibrary(profileId: string, search: string): Promise<QueryLibraryResult> {
  return invoke("query_library", { profileId, search });
}

export function subscribeToQueryHistory(profileId: string, callback: () => void): () => void {
  function receive(event: Event) {
    if (event instanceof CustomEvent && event.detail === profileId) callback();
  }
  window.addEventListener(historyChangeEvent, receive);
  return () => window.removeEventListener(historyChangeEvent, receive);
}

export async function recordExecutedQuery(profileId: string, text: string, succeeded: boolean): Promise<void> {
  await invoke("record_executed_query", { profileId, text, succeeded });
  window.dispatchEvent(new CustomEvent(historyChangeEvent, { detail: profileId }));
}

export function saveNamedQuery(profileId: string, query: SavedQuery): Promise<void> {
  return invoke("save_named_query", { profileId, ...query });
}

export function deleteNamedQuery(profileId: string, id: string): Promise<void> {
  return invoke("delete_named_query", { profileId, id });
}
