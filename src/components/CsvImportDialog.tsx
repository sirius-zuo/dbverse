import { useEffect, useId, useMemo, useState } from "react";
import type { ConnectionProfile } from "../api/types";
import type { ObjectDetail, ObjectRef } from "../api/catalog";
import type { OperationStatus } from "../api/session";
import { extractApiError } from "../api/errors";
import {
  chooseCsvSource,
  pollCsvImport,
  previewCsv,
  releaseCsvImport,
  startCsvImport,
  stopCsvImport,
  type CsvColumnMapping,
  type CsvImportOptions,
  type CsvPreview,
} from "../api/csvImport";

interface Props {
  profile: ConnectionProfile;
  password?: string;
  object: ObjectRef;
  detail: ObjectDetail;
  onClose(): void;
  onImported(): void;
}

const POLL_INTERVAL_MS = 500;

function destinationLabel(object: ObjectRef): string {
  return [object.catalog, object.schema, object.name].filter(Boolean).join(".");
}

function isGenerated(detail: ObjectDetail["columns"][number]): boolean {
  return detail.writable === false;
}

function outcomeLabel(status: OperationStatus): string {
  switch (status.state) {
    case "completed": return "Import completed";
    case "failed": return `Import failed${status.message ? `: ${status.message}` : "."}`;
    case "cancelled": return "Import cancelled. The transaction was rolled back.";
    case "unknown": return `Import outcome is uncertain${status.message ? `: ${status.message}` : "."}`;
    default: return "Import is running";
  }
}

function sampleIssue(
  preview: CsvPreview | null, mapping: CsvColumnMapping[], detail: ObjectDetail, hasHeader: boolean,
): string | null {
  if (!preview) return null;
  const mapped = mapping.map((entry) => ({
    ...entry, detail: detail.columns.find((column) => column.name === entry.column),
  }));
  for (const [index, row] of preview.sample.entries()) {
    for (const entry of mapped) {
      if (!entry.detail) continue;
      const value = row[entry.sourceIndex];
      const type = entry.detail.databaseType.toLowerCase().match(/^[a-z]+/)?.[0] ?? "";
      const prefix = `CSV record ${index + (hasHeader ? 2 : 1)}. Column ${entry.column}`;
      if (value === null) {
        if (!entry.detail.nullable) return `${prefix} requires a non-NULL value.`;
      } else if (value !== undefined) {
        if (/^(?:tinyint|smallint|mediumint|int|integer|bigint|int2|int4|int8)$/.test(type)
          && !/^[+-]?\d+$/.test(value.trim())) return `${prefix} requires an integer.`;
        if (/^(?:decimal|numeric|real|float|double)$/.test(type)
          && !/^[+-]?(?:(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?|nan|infinity)$/i.test(value.trim())) {
          return `${prefix} requires a number.`;
        }
      }
    }
  }
  return null;
}

export function CsvImportDialog({ profile, password, object, detail, onClose, onImported }: Props) {
  const title = useId();
  const [path, setPath] = useState<string | null>(null);
  const [hasHeader, setHasHeader] = useState(true);
  const [nullEnabled, setNullEnabled] = useState(false);
  const [nullValue, setNullValue] = useState("");
  const [preview, setPreview] = useState<CsvPreview | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [mappings, setMappings] = useState<Record<number, string>>({});
  const [confirmed, setConfirmed] = useState(false);
  const [operation, setOperation] = useState<string | null>(null);
  const [status, setStatus] = useState<OperationStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [stopError, setStopError] = useState<string | null>(null);

  const options: CsvImportOptions = { hasHeader, nullToken: nullEnabled ? nullValue : null };
  const writableColumns = useMemo(() => detail.columns.filter((column) => !isGenerated(column)), [detail.columns]);
  const mapping: CsvColumnMapping[] = preview?.fields.flatMap((field, sourceIndex) => {
    const column = mappings[sourceIndex] ?? writableColumns.find((candidate) => candidate.name.toLocaleLowerCase() === field.toLocaleLowerCase())?.name ?? "";
    return column ? [{ sourceIndex, column }] : [];
  }) ?? [];
  const mappedColumns = new Set(mapping.map(({ column }) => column));
  const missing = writableColumns.find((column) => !column.nullable && !column.defaultExpression && !mappedColumns.has(column.name));
  const mappingError = mapping.length !== mappedColumns.size ? "Map each destination column only once."
    : missing ? `Map required column ${missing.name}.` : sampleIssue(preview, mapping, detail, hasHeader);
  const active = operation !== null && (status === null || status.state === "running" || status.state === "cancellationRequested");

  useEffect(() => {
    if (!path) return;
    let current = true;
    setPreview(null);
    setPreviewError(null);
    setMappings({});
    setConfirmed(false);
    previewCsv(path, options).then((result) => {
      if (current) setPreview(result);
    }).catch((error: unknown) => {
      if (current) setPreviewError(extractApiError(error, "Could not preview the CSV file."));
    });
    return () => { current = false; };
  }, [path, hasHeader, nullEnabled, nullValue]);

  useEffect(() => {
    if (!operation || status && status.state !== "running" && status.state !== "cancellationRequested") return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        const next = await pollCsvImport(operation);
        if (cancelled) return;
        setStatus(next);
        if (next.state === "completed") onImported();
        if (next.state !== "running" && next.state !== "cancellationRequested") {
          await releaseCsvImport(operation).catch(() => {});
          return;
        }
      } catch (error) {
        if (cancelled) return;
        setStatus({ id: operation, state: "unknown", resultId: null, elapsedMs: 0, fetchedRows: 0, affectedRows: null,
          message: extractApiError(error, "Could not check the import status.") });
        await releaseCsvImport(operation).catch(() => {});
        return;
      }
      timer = setTimeout(poll, POLL_INTERVAL_MS);
    };
    timer = setTimeout(poll, POLL_INTERVAL_MS);
    return () => { cancelled = true; if (timer) clearTimeout(timer); };
  }, [operation, status?.state]);

  const pickSource = async () => {
    try {
      const selected = await chooseCsvSource();
      if (selected) setPath(selected);
    } catch (error) {
      setPreviewError(extractApiError(error, "Could not open the file picker."));
    }
  };

  const beginImport = async () => {
    if (!path || !confirmed || mapping.length === 0 || mappingError || busy) return;
    setBusy(true);
    setStatus(null);
    try {
      const id = await startCsvImport(profile, password ?? null, object, path, options, mapping);
      setOperation(id);
    } catch (error) {
      setStatus({ id: "", state: "failed", resultId: null, elapsedMs: 0, fetchedRows: 0, affectedRows: null,
        message: extractApiError(error, "Could not start the import.") });
    } finally {
      setBusy(false);
    }
  };

  const stopImport = async () => {
    if (!operation || !active || busy) return;
    setBusy(true);
    setStopError(null);
    try {
      await stopCsvImport(operation);
    } catch (error) {
      setStopError(extractApiError(error, "Could not request cancellation."));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="csv-import-dialog" role="dialog" aria-labelledby={title}>
      <header className="csv-import-header">
        <h2 id={title}>Import CSV</h2>
        <button type="button" title="Close" aria-label="Close CSV import" disabled={active || busy} onClick={onClose}>✕</button>
      </header>
      <p>Destination: <strong>{destinationLabel(object)}</strong></p>
      <div className="csv-import-source">
        <button type="button" onClick={pickSource} disabled={active || busy}>Choose CSV file</button>
        <span>{path ?? "No file selected"}</span>
      </div>

      <fieldset disabled={active || busy}>
        <label>
          <input type="checkbox" aria-label="First row has headers" checked={hasHeader} onChange={(event) => setHasHeader(event.target.checked)} />
          First row has headers
        </label>
        <label>
          <input type="checkbox" aria-label="Treat token as NULL" checked={nullEnabled} onChange={(event) => setNullEnabled(event.target.checked)} />
          Treat token as NULL
        </label>
        <label>
          NULL token (empty text is allowed)
          <input aria-label="NULL token" value={nullValue} disabled={!nullEnabled} onChange={(event) => setNullValue(event.target.value)} />
        </label>
      </fieldset>

      {previewError && <p role="alert">{previewError}</p>}
      {path && !preview && !previewError && <p role="status">Loading CSV preview…</p>}
      {preview && (
        <div className="csv-import-preview">
          <h3>Sample preview</h3>
          <p>{preview.sample.length} sample rows</p>
          <table>
            <thead><tr>{preview.fields.map((field, index) => <th key={`${field}-${index}`}>{field}</th>)}</tr></thead>
            <tbody>{preview.sample.map((row, rowIndex) => (
              <tr key={rowIndex}>{preview.fields.map((_, columnIndex) => <td key={columnIndex}>{row[columnIndex] === null ? "NULL" : row[columnIndex] ?? ""}</td>)}</tr>
            ))}</tbody>
          </table>
          <h3>Map CSV fields to destination columns</h3>
          {preview.fields.map((field, sourceIndex) => {
            const selected = mappings[sourceIndex] ?? writableColumns.find((candidate) => candidate.name.toLocaleLowerCase() === field.toLocaleLowerCase())?.name ?? "";
            return (
              <label className="csv-import-mapping" key={`${field}-${sourceIndex}`}>
                <span>{field}</span>
                <select aria-label={`Map ${field}`} disabled={active || busy} value={selected}
                  onChange={(event) => {
                    setMappings((current) => ({ ...current, [sourceIndex]: event.target.value }));
                    setConfirmed(false);
                  }}>
                  <option value="">Ignore this field</option>
                  {detail.columns.map((column) => <option key={column.name} value={column.name} disabled={isGenerated(column)}>
                    {column.name}{isGenerated(column) ? " (generated)" : ""}
                  </option>)}
                </select>
              </label>
            );
          })}
          <p>Generated columns: {detail.columns.filter(isGenerated).map((column) => column.name).join(", ") || "None"}</p>
          {mappingError && <p role="alert">{mappingError}</p>}
          <label>
            <input type="checkbox" checked={confirmed} disabled={active || busy || mapping.length === 0 || !!mappingError}
              onChange={(event) => setConfirmed(event.target.checked)} />
            I confirm importing these fields into {destinationLabel(object)}
          </label>
        </div>
      )}

      {active && <p role="status">Importing… {status?.fetchedRows ?? 0} rows processed.</p>}
      {status && !active && <p role="status">{outcomeLabel(status)}{status.affectedRows === null ? "" : ` (${status.affectedRows} rows)`}</p>}
      {stopError && <p role="alert">Could not stop import: {stopError}</p>}
      <footer>
        {active ? <button type="button" disabled={busy} onClick={stopImport}>{busy ? "Stopping…" : "Stop import"}</button> : (
          <button type="button" disabled={!path || !preview || !confirmed || mapping.length === 0 || !!mappingError || busy || Boolean(status)} onClick={beginImport}>
            {busy ? "Starting…" : "Start import"}
          </button>
        )}
      </footer>
    </section>
  );
}
