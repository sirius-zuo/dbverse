import type { OperationState } from "../api/session";
import type { useSqlSession } from "../workspaces/useSqlSession";
import { ResultGrid } from "./ResultGrid";

const labels: Record<OperationState, string> = {
  running: "Running",
  cancellationRequested: "Cancellation requested",
  completed: "Completed",
  cancelled: "Cancelled",
  failed: "Failed",
  unknown: "Outcome unknown",
};

export function SqlResultPanel({ query }: { query: ReturnType<typeof useSqlSession> }) {
  const { error, status, page } = query;
  return (
    <>
      {query.session && (
        <div className="table-preview-toolbar">
          <label>
            Transaction mode
            <select value={query.transaction.mode} disabled={query.working || query.transaction.phase !== "idle"}
              onChange={(event) => void query.setMode(event.target.value === "manual" ? "manual" : "auto")}>
              <option value="auto">Autocommit</option>
              <option value="manual">Manual</option>
            </select>
          </label>
          <button disabled={query.working || query.transaction.phase !== "pending"} onClick={() => void query.finish("commit")}>Commit</button>
          <button disabled={query.working || !["pending", "failed"].includes(query.transaction.phase)}
            onClick={() => void query.finish("rollback")}>Roll Back</button>
          {query.transaction.phase === "pending" && <span>Transaction in progress</span>}
          {query.transaction.phase === "failed" && <span>Transaction aborted. Roll back to continue.</span>}
          {query.transaction.phase === "unknown" && <span>Transaction outcome unknown</span>}
        </div>
      )}
      {error && <div className="error-banner" role="alert">{error}</div>}
      {status && (
        <div className="sql-result-status" role="status">
          {labels[status.state]} · {status.elapsedMs} ms
          {status.resultId && ` · ${status.fetchedRows} fetched`}
          {status.affectedRows !== null && ` · ${status.affectedRows} affected`}
          {status.message && ` · ${status.message}`}
        </div>
      )}
      <ResultGrid result={page?.result ?? null}
        exportData={query.session && status?.resultId && page ? {
          source: { kind: "session", owner: query.session, result: status.resultId },
          start: page.start, complete: status.state === "completed",
        } : undefined} />
      {page && (query.hasPrevious || query.hasNext) && (
        <div className="table-preview-pagination">
          <button disabled={!query.hasPrevious} onClick={query.previous}>Previous</button>
          <span>Rows {page.start + 1}–{page.start + page.result.rows.length}</span>
          <button disabled={!query.hasNext} onClick={query.more}>More</button>
        </div>
      )}
    </>
  );
}
