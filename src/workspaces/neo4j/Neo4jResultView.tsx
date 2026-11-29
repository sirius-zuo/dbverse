import { useEffect, useRef, useState } from "react";
import type { Neo4jQueryResult, ResultSet } from "../../api/types";
import { neo4jCapturedPage, type ExpandNeo4jNeighbors } from "../../api/neo4j";
import { ResultGrid } from "../../components/ResultGrid";
import { Neo4jGraphView } from "./Neo4jGraphView";

interface Props {
  result: Neo4jQueryResult | null;
  captureOwner?: string | null;
  expand?: ExpandNeo4jNeighbors;
}

export function Neo4jResultView({ result, captureOwner, expand }: Props) {
  const [tab, setTab] = useState<"table" | "graph">("table");
  const [table, setTable] = useState<ResultSet | null>(result?.table ?? null);
  const [pageStart, setPageStart] = useState(0);
  const [nextOffset, setNextOffset] = useState<number | null>(null);
  const [pageError, setPageError] = useState<string | null>(null);
  const latestPage = useRef<symbol | null>(null);

  useEffect(() => {
    latestPage.current = null;
    setTab(result && result.graph.nodes.length > 0 ? "graph" : "table");
    setTable(result?.table ?? null);
    setPageStart(0);
    setNextOffset(result && result.table.metadata.rowCount > result.table.rows.length ? result.table.rows.length : null);
    setPageError(null);
  }, [result]);

  if (!result) {
    return <div className="result-empty">No results yet.</div>;
  }

  const currentTable = table ?? result.table;
  const hasRows = currentTable.rows.length > 0;
  const hasGraph = result.graph.nodes.length > 0;

  return (
    <div className="neo4j-result-view">
      <div className="neo4j-result-tabs">
        <button
          className={`neo4j-result-tab ${tab === "table" ? "neo4j-result-tab-active" : ""}`}
          onClick={() => setTab("table")}
        >
          Table
        </button>
        <button
          className={`neo4j-result-tab ${tab === "graph" ? "neo4j-result-tab-active" : ""}`}
          onClick={() => setTab("graph")}
        >
          Graph
        </button>
      </div>
      {tab === "table" && (
        <>
          {currentTable.columns.length > 0 && <ResultGrid result={currentTable} exportData={captureOwner && result.table.metadata.operationId ? {
            source: { kind: "capture", owner: captureOwner, result: result.table.metadata.operationId },
            start: pageStart, complete: true,
          } : undefined} />}
          {!hasRows && <div className="result-empty">No rows</div>}
          {captureOwner && result.table.metadata.operationId && result.table.metadata.rowCount > 100 && <div className="result-pagination">
            <button disabled={pageStart === 0} onClick={() => void loadPage(Math.max(0, pageStart - 100))}>Previous</button>
            <span>{pageStart + 1}–{Math.min(pageStart + currentTable.rows.length, result.table.metadata.rowCount)} of {result.table.metadata.rowCount}</span>
            <button disabled={nextOffset === null} onClick={() => nextOffset !== null && void loadPage(nextOffset)}>More</button>
          </div>}
          {pageError && <div role="alert">{pageError}</div>}
        </>
      )}
      {tab === "graph" && (
        hasGraph ? <Neo4jGraphView graph={result.graph} expand={expand} /> : <div className="neo4j-graph-empty">No graph data</div>
      )}
    </div>
  );

  async function loadPage(start: number) {
    if (!captureOwner || !result?.table.metadata.operationId) return;
    const request = Symbol();
    latestPage.current = request;
    try {
      setPageError(null);
      const page = await neo4jCapturedPage(captureOwner, result.table.metadata.operationId, start, 100);
      if (latestPage.current !== request) return;
      setTable({ ...page.result, metadata: { ...page.result.metadata, operationId: result.table.metadata.operationId, rowCount: result.table.metadata.rowCount } });
      setPageStart(start);
      setNextOffset(page.nextOffset);
    } catch {
      if (latestPage.current === request) setPageError("Could not load this result page.");
    }
  }
}
