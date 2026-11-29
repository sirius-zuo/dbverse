import { useEffect, useRef, useState } from "react";
import { isTerminal } from "../api/session";
import { cancelExport, chooseExportDestination, exportResult, pollExport, releaseExport,
  type ExportFormat, type ExportSource, type ExportStatus } from "../api/transfer";
import { extractApiError } from "../api/errors";

export function exportedHeaders(names: string[]): string[] {
  const reserved = new Set(names);
  const used = new Set<string>();
  return names.map((name) => {
    let key = name;
    let suffix = 2;
    while (used.has(key) || (key !== name && reserved.has(key))) key = `${name}_${suffix++}`;
    used.add(key);
    return key;
  });
}

interface Props {
  source: ExportSource;
  headers: string[];
  start: number;
  length: number;
  complete: boolean;
}

export function ExportControls({ source, headers, start, length, complete }: Props) {
  const [format, setFormat] = useState<ExportFormat>("csv");
  const [job, setJob] = useState<string | null>(null);
  const [status, setStatus] = useState<ExportStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [choosing, setChoosing] = useState(false);
  const mounted = useRef(true);
  const active = !!job && (!status || !isTerminal(status.state));

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  useEffect(() => {
    if (!job) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function request(jobId: string) {
      try {
        const current = await pollExport(jobId);
        if (cancelled) return;
        setStatus(current);
        if (!isTerminal(current.state)) timer = setTimeout(() => void request(jobId), 100);
      } catch (failure) {
        if (!cancelled) setError(extractApiError(failure, "Could not read export status."));
      }
    }
    void request(job);
    return () => {
      cancelled = true;
      clearTimeout(timer);
      void releaseExport(job).catch(() => {});
    };
  }, [job]);

  async function startExport(full: boolean) {
    if (choosing || active) return;
    setChoosing(true);
    setError(null);
    try {
      const destination = await chooseExportDestination(format);
      if (!destination || !mounted.current) return;
      const id = await exportResult(source, full ? { kind: "full" } : { kind: "page", start, length }, format, destination);
      if (!mounted.current) {
        void releaseExport(id).catch(() => {});
        return;
      }
      setStatus(null);
      setJob(id);
    } catch (failure) {
      setError(extractApiError(failure, "Could not start export."));
    } finally {
      setChoosing(false);
    }
  }

  return (
    <details className="result-export">
      <summary>Export results</summary>
      <label>Format
        <select value={format} disabled={active || choosing}
          onChange={(event) => setFormat(event.target.value === "json" ? "json" : "csv")}>
          <option value="csv">CSV</option>
          <option value="json">JSON</option>
        </select>
      </label>
      {format === "csv" ? <small>CSV uses an empty field for both NULL and an empty string.</small>
        : <small>JSON fields in order: {exportedHeaders(headers).join(", ")}</small>}
      <button disabled={active || choosing} onClick={() => void startExport(false)}>Export current page</button>
      <button disabled={active || choosing || !complete} onClick={() => void startExport(true)}>Export full result</button>
      {active && job && <button onClick={() => void cancelExport(job)}>Cancel export</button>}
      {status && <span role="status">{status.rowsWritten} rows · {status.message ?? status.state}</span>}
      {error && <span role="alert">{error}</span>}
    </details>
  );
}
