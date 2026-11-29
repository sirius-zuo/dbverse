import { useState, useMemo } from "react";
import type { ConnectionProfile, ResultSet, DatasetSelection } from "../../api/types";
import { embedTextOpenAI } from "../../api/embeddings";
import { searchLanceDb, type LanceFilter } from "../../api/lancedb";
import { extractApiError } from "../../api/errors";
import { useCapturedPreview } from "../../components/useCapturedPreview";
import { useResultCapture } from "../../components/useResultCapture";
import { LanceRecordView } from "./LanceRecordView";
import { LanceMetadata, useLanceMetadata } from "./LanceMetadata";

interface LanceDbWorkspaceProps {
  profile: ConnectionProfile;
  selectedDataset: DatasetSelection | null;
  onDatasetPreviewClose(): void;
}

const PAGE_SIZES = [25, 50, 100];

export function LanceDbWorkspace({
  profile,
  selectedDataset,
  onDatasetPreviewClose,
}: LanceDbWorkspaceProps) {
  const path =
    profile.config.kind === "lancedb" ? profile.config.path : "";
  const [baseUrl, setBaseUrl] = useState("https://api.openai.com/v1");
  const [apiKey, setApiKey] = useState("");
  const [model, setModel] = useState("text-embedding-3-small");
  const [table, setTable] = useState("");
  const [vectorField, setVectorField] = useState("");
  const [filters, setFilters] = useState<LanceFilter[]>([]);
  const metadata = useLanceMetadata(path, table.trim());
  const vectorColumns = metadata?.details?.fields.filter((field) => field.dimension !== null) ?? [];
  const chosenVector = vectorColumns.find((field) => field.name === vectorField)?.name
    ?? vectorColumns.find((field) => field.name === "vector")?.name ?? vectorColumns[0]?.name ?? "";
  const [topK, setTopK] = useState(10);
  const [query, setQuery] = useState("");
  const [result, setResult] = useState<ResultSet | null>(null);
  const [running, setRunning] = useState(false);
  const { owner, executeCaptured } = useResultCapture();
  const [message, setMessage] = useState<string | null>(null);

  async function runEmbeddingSearch() {
    if (running) return;
    setRunning(true);
    setMessage(null);
    try {
      const result = await executeCaptured(async (owner) => {
        const embedding = await embedTextOpenAI(baseUrl, apiKey, model, query);
        return searchLanceDb({
          path, table: table.trim(), vectorField: chosenVector, vector: embedding.vector, topK,
          ...(filters.length ? { filters } : {}),
        }, owner);
      });
      if (result) setResult(result);
    } catch (error) {
      setMessage(extractApiError(error, "Embedding search failed."));
    } finally {
      setRunning(false);
    }
  }

  return (
    <section className="workspace lancedb-workspace">
      <header className="workspace-header">
        <div>
          <h2>LanceDB Workspace</h2>
          <p>{path || profile.displayName}</p>
        </div>
        <button
          onClick={runEmbeddingSearch}
          disabled={running || !!selectedDataset || !baseUrl.trim() || !query.trim() || !chosenVector}
        >
          Embed + Search
        </button>
      </header>

      {selectedDataset && path && (
        <DatasetPreview key={JSON.stringify([path, selectedDataset.datasetName])}
          profile={profile} datasetName={selectedDataset.datasetName} onDatasetPreviewClose={onDatasetPreviewClose} />
      )}

      {/* Embedding Search Controls */}
      {!selectedDataset && (
        <>
          <div className="lancedb-controls">
            <label className="field-label">
              Base URL
              <input
                value={baseUrl}
                onChange={(event) => setBaseUrl(event.target.value)}
                placeholder="https://api.openai.com/v1"
              />
            </label>
            <label className="field-label">
              API key <span className="field-optional">(optional)</span>
              <input
                type="password"
                value={apiKey}
                onChange={(event) => setApiKey(event.target.value)}
                placeholder="sk-… or leave blank for local"
              />
            </label>
            <label className="field-label">
              Model
              <input
                value={model}
                onChange={(event) => setModel(event.target.value)}
              />
            </label>
          </div>
          <div className="lancedb-controls">
            <label className="field-label">
              Table
              <input
                value={table}
                onChange={(event) => {
                  setTable(event.target.value);
                  setVectorField("");
                  setFilters([]);
                }}
              />
            </label>
            <label className="field-label">
              Vector field
              <select
                value={chosenVector}
                onChange={(event) => setVectorField(event.target.value)}
                disabled={vectorColumns.length === 0}
              >
                {vectorColumns.length === 0 && <option value="">Choose a table first</option>}
                {vectorColumns.map((column) => <option key={column.name}>{column.name}</option>)}
              </select>
            </label>
            <label className="field-label">
              Top K
              <input
                type="number"
                min={1}
                max={100}
                value={topK}
                onChange={(event) => setTopK(Number(event.target.value))}
              />
            </label>
          </div>
          <label className="field-label lancedb-query-label">
            Query
            <textarea
              className="query-editor"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="Enter text to embed and search…"
            />
          </label>
        </>
      )}
      {!selectedDataset && <LanceMetadata key={table.trim()} details={metadata?.details ?? null}
        filters={filters} onChange={setFilters} />}
      {metadata?.error && !selectedDataset && <div className="error-banner">{metadata.error}</div>}
      {message ? <div className="error-banner">{message}</div> : null}
      {result && <p className="lancedb-results-label">Query results</p>}
      <LanceRecordView result={result} exportData={owner && result?.metadata.operationId ? {
        source: { kind: "capture", owner, result: result.metadata.operationId },
        start: 0, complete: true,
      } : undefined} />
    </section>
  );
}

function DatasetPreview({
  profile,
  datasetName,
  onDatasetPreviewClose,
}: {
  profile: ConnectionProfile;
  datasetName: string;
  onDatasetPreviewClose(): void;
}) {
  const [page, setPage] = useState(0);
  const [pageSize, setPageSize] = useState(50);
  const [filters, setFilters] = useState<LanceFilter[]>([]);
  const path = profile.config.kind === "lancedb" ? profile.config.path : "";
  const metadata = useLanceMetadata(path, datasetName);
  const request = useMemo(() => ({ kind: "lance" as const, table: datasetName,
    ...(filters.length ? { filters } : {}),
  }), [datasetName, filters]);
  const preview = useCapturedPreview(profile, request, page * pageSize, pageSize);
  const dataLoading = preview.loading;
  const dataError = preview.error;
  const dataResult = preview.page?.result;
  const totalPages = Math.max(1, Math.ceil(preview.fetched / pageSize));
  const startRow = dataResult?.rows.length ? page * pageSize + 1 : 0;
  const endRow = startRow ? startRow + (dataResult?.rows.length ?? 0) - 1 : 0;

  return (
    <div className="lancedb-dataset-panel">
      {/* Toolbar */}
      <div className="table-preview-toolbar">
        <button
          className="table-preview-close"
          onClick={onDatasetPreviewClose}
          title="Close"
        >
          ✕
        </button>
        <span className="table-preview-title">{datasetName}</span>
        <span className="table-preview-row-count">
          {dataLoading ? "..." : `${startRow}-${endRow} of ${preview.fetched}${preview.complete ? "" : "+"}`}
        </span>
        <select
          className="table-preview-page-size"
          value={pageSize}
          onChange={(e) => { setPageSize(Number(e.target.value)); setPage(0); }}
        >
          {PAGE_SIZES.map((s) => (
            <option key={s} value={s}>{s}</option>
          ))}
        </select>
      </div>

      <LanceMetadata details={metadata?.details ?? null} filters={filters}
        onChange={(filters) => { setFilters(filters); setPage(0); }} />
      {/* Data */}
      {dataError && (
        <div className="table-preview-error">{dataError}</div>
      )}
      {!dataLoading && dataResult && (
        <LanceRecordView result={dataResult} exportData={preview.source && preview.page ? {
          source: preview.source, start: preview.page.start, complete: preview.complete,
        } : undefined} />
      )}
      {dataLoading && !dataResult && (
        <div className="table-preview-loading">Loading dataset data...</div>
      )}

      {/* Pagination */}
      {!dataLoading && totalPages > 1 && (
        <div className="table-preview-pagination">
          <button
            className="table-preview-page-btn"
            disabled={page === 0}
            onClick={() => setPage((p) => p - 1)}
          >
            ←
          </button>
          {pageNumbers(page, totalPages).map((p) => (
            p === "..." ? (
              <span key={`e-${p}`} className="table-preview-ellipsis">...</span>
            ) : (
              <button
                key={p}
                className={`table-preview-page-btn ${p === page ? "table-preview-page-active" : ""}`}
                onClick={() => setPage(p as number)}
              >
                {p + 1}
              </button>
            )
          ))}
          <button
            className="table-preview-page-btn"
            disabled={page >= totalPages - 1}
            onClick={() => setPage((p) => p + 1)}
          >
            →
          </button>
        </div>
      )}
    </div>
  );
}

/* ---- Utilities ---- */

function pageNumbers(currentPage: number, totalPages: number): (number | "...")[] {
  if (totalPages <= 7) {
    return Array.from({ length: totalPages }, (_, i) => i);
  }
  const pages: (number | "...")[] = [];
  if (currentPage <= 3) {
    pages.push(0, 1, 2, 3, "...", totalPages - 1);
  } else if (currentPage >= totalPages - 4) {
    pages.push(0, "...", totalPages - 4, totalPages - 3, totalPages - 2, totalPages - 1);
  } else {
    pages.push(0, "...", currentPage - 1, currentPage, currentPage + 1, "...", totalPages - 1);
  }
  return pages;
}
