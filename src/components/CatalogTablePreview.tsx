import { useEffect, useMemo, useState, type FormEvent } from "react";
import type { ConnectionProfile } from "../api/types";
import { describeCatalogObject, objectKey, type BrowseSpec, type ObjectDetail, type ObjectRef } from "../api/catalog";
import { extractApiError } from "../api/errors";
import { CatalogDetails, RelatedRowActions } from "./CatalogDetails";
import { useCapturedPreview } from "./useCapturedPreview";
import { ResultGrid } from "./ResultGrid";
import { TableWriteControls, type TableEditContext } from "./TableWriteControls";

interface Props {
  profile: ConnectionProfile;
  object: ObjectRef;
  password?: string;
  edits?: TableEditContext;
  onClose(): void;
  initialFilters?: BrowseSpec["filters"];
}

const PAGE_SIZE = 100;

export function CatalogTablePreview({ profile, object, password, onClose, initialFilters, edits }: Props) {
  const [related, setRelated] = useState<BrowseSpec | null>(null);
  if (related) {
    return (
      <CatalogTablePreview key={objectKey(related.object)} profile={profile} object={related.object}
        password={password} edits={edits} initialFilters={related.filters} onClose={() => setRelated(null)} />
    );
  }
  return <CatalogPreview profile={profile} object={object} password={password}
    edits={edits} initialFilters={initialFilters} onClose={onClose} onOpenRelated={setRelated} />;
}

function CatalogPreview({
  profile, object, password, onClose, initialFilters, onOpenRelated, edits,
}: Props & { onOpenRelated(spec: BrowseSpec): void }) {
  const [detail, setDetail] = useState<ObjectDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [offset, setOffset] = useState(0);
  const [sort, setSort] = useState<BrowseSpec["sort"]>([]);
  const [filters, setFilters] = useState<BrowseSpec["filters"]>(initialFilters ?? []);
  const [filterColumn, setFilterColumn] = useState("");
  const [filterText, setFilterText] = useState("");
  const [filterNull, setFilterNull] = useState(false);
  const browsable = object.kind === "table" || object.kind === "view" || object.kind === "materializedView";

  useEffect(() => {
    let cancelled = false;
    describeCatalogObject(profile, password ?? null, object)
      .then((value) => { if (!cancelled) setDetail(value); })
      .catch((error: unknown) => {
        if (!cancelled) setError(extractApiError(error, "Could not read definition."));
      });
    return () => { cancelled = true; };
  }, [profile, password, object]);

  const request = useMemo(() => browsable ? { kind: "catalog" as const, request: { object, sort, filters } } : null,
    [browsable, object, sort, filters]);
  const preview = useCapturedPreview(profile, request, offset, PAGE_SIZE, password, edits?.phase);
  const { page, loading: reading } = preview;

  function applyFilter(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!filterColumn) return;
    setFilters([...(initialFilters ?? []), {
      column: filterColumn,
      value: filterNull ? { type: "null" } : { type: "text", value: filterText },
    }]);
    setOffset(0);
  }

  const next = page?.nextOffset ?? (page && preview.fetched > offset + PAGE_SIZE ? offset + PAGE_SIZE : null);
  const result = page?.result ?? null;
  const rowCount = result?.rows.length ?? 0;
  const foreignKeys = detail?.foreignKeys ?? [];

  return (
    <section className="table-preview">
      <div className="table-preview-toolbar">
        <span className="table-preview-title">{[object.schema, object.name].filter(Boolean).join(".")}</span>
        {initialFilters?.length ? <button onClick={onClose}>Back to referencing rows</button> :
          <button className="table-preview-close" onClick={onClose} aria-label="Close preview">✕</button>}
      </div>
      <CatalogDetails detail={detail} />
      {detail && <TableWriteControls profile={profile} object={object} detail={detail} password={password}
        result={result} edits={edits} refresh={() => { setOffset(0); preview.refresh(); }} />}
      {browsable && detail && (
        <div className="table-preview-toolbar">
          <label>
            Sort by
            <select value={sort[0]?.column ?? ""} onChange={(event) => {
              setSort(event.target.value ? [{ column: event.target.value, descending: false }] : []);
              setOffset(0);
            }}>
              <option value="">Default order</option>
              {detail.columns.map((column) => <option key={column.name}>{column.name}</option>)}
            </select>
          </label>
          {sort[0] && (
            <button onClick={() => {
              setSort([{ ...sort[0], descending: !sort[0].descending }]);
              setOffset(0);
            }}>{sort[0].descending ? "Descending" : "Ascending"}</button>
          )}
          <form onSubmit={applyFilter}>
            <label>
              Filter column
              <select value={filterColumn} onChange={(event) => setFilterColumn(event.target.value)}>
                <option value="">Choose a column</option>
                {detail.columns.map((column) => <option key={column.name}>{column.name}</option>)}
              </select>
            </label>
            <label>Equals <input value={filterText} disabled={filterNull} onChange={(event) => setFilterText(event.target.value)} /></label>
            <label><input type="checkbox" checked={filterNull} onChange={(event) => setFilterNull(event.target.checked)} /> NULL</label>
            <button type="submit" disabled={!filterColumn}>Apply filter</button>
            <button type="button" onClick={() => {
              setFilters(initialFilters ?? []);
              setFilterColumn("");
              setFilterText("");
              setFilterNull(false);
              setOffset(0);
            }}>Clear filter</button>
          </form>
        </div>
      )}
      {(error || preview.error) && <div className="table-preview-error" role="alert">{error ?? preview.error}</div>}
      {browsable && reading && <div className="table-preview-loading">Loading…</div>}
      {browsable && !reading && !error && !preview.error && (
        <>
          <ResultGrid result={result} exportData={preview.source && page ? {
            source: preview.source, start: page.start, complete: preview.complete,
          } : undefined} renderRowActions={foreignKeys.length && result
            ? (row) => <RelatedRowActions columns={result.columns} row={row} keys={foreignKeys} onOpen={onOpenRelated} />
            : undefined} />
          <div className="table-preview-pagination">
            <button disabled={offset === 0} onClick={() => setOffset(Math.max(0, offset - PAGE_SIZE))}>Previous</button>
            <span>{rowCount ? `Rows ${offset + 1}–${offset + rowCount}` : "No rows"}</span>
            <button disabled={next == null} onClick={() => { if (next != null) setOffset(next); }}>Next</button>
          </div>
        </>
      )}
    </section>
  );
}
