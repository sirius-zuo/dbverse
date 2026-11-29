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
      {error && <div className="error-banner" role="alert">{error}</div>}
      {status && (
        <div className="sql-result-status" role="status">
          {labels[status.state]} · {status.elapsedMs} ms
          {status.resultId && ` · ${status.fetchedRows} fetched`}
          {status.affectedRows !== null && ` · ${status.affectedRows} affected`}
          {status.message && ` · ${status.message}`}
        </div>
      )}
      <ResultGrid result={page?.result ?? null} />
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
