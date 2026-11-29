import { useEffect, useState } from "react";
import { extractApiError } from "../api/errors";
import { isTerminal, type OperationStatus, type ResultPage } from "../api/session";
import { capturedPreviewStatus, readCapturedPage, releaseCapture, startCapturedPreview, type ExportSource, type PreviewRequest } from "../api/transfer";
import type { ConnectionProfile } from "../api/types";

export function useCapturedPreview(
  profile: ConnectionProfile, request: PreviewRequest | null, start: number, limit: number, password?: string,
  transactionPhase?: string,
) {
  const [revision, setRevision] = useState(0);
  const [owner, setOwner] = useState<string | null>(null);
  const [status, setStatus] = useState<OperationStatus | null>(null);
  const [page, setPage] = useState<ResultPage | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setPage(null);
    setStatus(null);
    setOwner(null);
    setError(null);
    if (!request) return;
    const id = crypto.randomUUID();
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function poll() {
      try {
        const report = await capturedPreviewStatus(id);
        if (cancelled) return;
        setStatus(report);
        if (report.state === "failed") setError(report.message ?? "Could not read the table.");
        if (!isTerminal(report.state)) timer = setTimeout(() => void poll(), 100);
      } catch (failure) {
        if (!cancelled) setError(extractApiError(failure, "Could not read the preview status."));
      }
    }
    startCapturedPreview(id, profile, request, password).then(() => {
      if (cancelled) {
        void releaseCapture(id).catch(() => {});
      } else {
        setOwner(id);
        void poll();
      }
    }).catch((failure: unknown) => {
      if (!cancelled) setError(extractApiError(failure, "Could not start browsing."));
    });
    return () => {
      cancelled = true;
      clearTimeout(timer);
      void releaseCapture(id).catch(() => {});
    };
  }, [profile, request, password, revision, transactionPhase]);

  const resultId = status?.resultId;
  const ready = !!status && (status.state === "completed" || status.fetchedRows >= start + limit);
  useEffect(() => {
    if (!owner || !resultId || !ready) return;
    let cancelled = false;
    readCapturedPage(owner, resultId, start, limit)
      .then((value) => { if (!cancelled) setPage(value); })
      .catch((failure: unknown) => {
        if (!cancelled) setError(extractApiError(failure, "Could not read the preview page."));
      });
    return () => { cancelled = true; };
  }, [owner, resultId, ready, start, limit]);

  const currentPage = page?.start === start ? page : null;
  const source: ExportSource | null = owner && resultId ? { kind: "capture", owner, result: resultId } : null;
  return { page: currentPage, source, error, refresh: () => setRevision((value) => value + 1),
    loading: !!request && !error && !currentPage,
    complete: status?.state === "completed",
    fetched: status?.fetchedRows ?? 0,
  };
}
