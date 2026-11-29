import { useEffect, useRef, useState } from "react";
import { extractApiError } from "../api/errors";
import { recordExecutedQuery } from "../api/queryLibrary";
import {
  closeSqlSession, isTerminal, openSqlSession, pollOperation, readPage, startSql, stopOperation,
  finishTransaction, sessionTransaction, setTransactionMode, applyRowEdits,
  type OperationStatus, type ResultPage, type TransactionAction, type TransactionMode, type TransactionState,
} from "../api/session";
import { classifyStatement } from "../api/tauri";
import type { ConnectionProfile } from "../api/types";
import type { ObjectRef } from "../api/catalog";
import type { RowChange } from "../components/RowEditPanel";

const PAGE_SIZE = 100;

interface Run {
  session: string;
  operation: string;
  sql: string;
  profileId: string;
}

export function useSqlSession(profile: ConnectionProfile, tabId: string, password?: string) {
  const [session, setSession] = useState<string | null>(null);
  const generation = useRef(0);
  const submitting = useRef(false);
  const [opening, setOpening] = useState(true);
  const [working, setWorking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [active, setActive] = useState<Run | null>(null);
  const [status, setStatus] = useState<OperationStatus | null>(null);
  const [page, setPage] = useState<ResultPage | null>(null);
  const [offset, setOffset] = useState(0);
  const [transaction, setTransaction] = useState<TransactionState>({ mode: "auto", phase: "idle" });

  useEffect(() => {
    const version = ++generation.current;
    let opened: string | null = null;
    setOpening(true);
    submitting.current = false;
    setWorking(false);
    setActive(null);
    setSession(null);
    setStatus(null);
    setPage(null);
    setTransaction({ mode: "auto", phase: "idle" });
    setError(null);
    openSqlSession(profile, tabId, password ?? null).then((sessionId) => {
      if (version !== generation.current) {
        void closeSqlSession(sessionId).catch(() => {});
        return;
      }
      opened = sessionId;
      setSession(sessionId);
    }).catch((failure: unknown) => {
      if (version === generation.current) setError(extractApiError(failure, "Could not open the database."));
    }).finally(() => {
      if (version === generation.current) setOpening(false);
    });
    return () => {
      generation.current += 1;
      if (opened) void closeSqlSession(opened).catch(() => {});
    };
  }, [profile, tabId, password]);

  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;

    async function poll(run: Run) {
      try {
        const report = await pollOperation(run.session, run.operation);
        if (cancelled) return;
        setStatus(report);
        if (isTerminal(report.state)) {
          if (!report.resultId) setPage(null);
          void sessionTransaction(run.session).then((state) => {
            if (!cancelled) setTransaction(state);
          }).catch(() => {});
          setWorking(false);
          submitting.current = false;
          void recordExecutedQuery(run.profileId, run.sql, report.state === "completed").catch(() => {});
        } else {
          timer = setTimeout(() => void poll(run), 100);
        }
      } catch (failure) {
        if (!cancelled) {
          setError(extractApiError(failure, "Could not check the query status."));
          setWorking(false);
          submitting.current = false;
        }
      }
    }

    void poll(active);
    return () => { cancelled = true; clearTimeout(timer); };
  }, [active]);

  const resultId = status?.resultId;
  const canLoad = !!status && (isTerminal(status.state) || status.fetchedRows >= offset + PAGE_SIZE);
  useEffect(() => {
    if (!active || !resultId || !canLoad) return;
    let cancelled = false;
    readPage(active.session, resultId, offset, PAGE_SIZE)
      .then((result) => { if (!cancelled) setPage(result); })
      .catch((failure: unknown) => {
        if (!cancelled) setError(extractApiError(failure, "Could not open the result page."));
      });
    return () => { cancelled = true; };
  }, [active, resultId, canLoad, offset]);

  async function run(sql: string) {
    if (!session || submitting.current) return;
    const version = generation.current;
    submitting.current = true;
    setWorking(true);
    setError(null);
    let handedOff = false;
    try {
      const classification = await classifyStatement(sql);
      if (version !== generation.current || classification.safety === "empty") return;
      if ((classification.safety === "mutating" || classification.safety === "ambiguous")
        && !window.confirm(`${classification.reason}\n\nRun this SQL statement anyway?`)) return;
      const operation = await startSql(session, sql);
      if (version !== generation.current) return;
      setStatus(null);
      setPage(null);
      setOffset(0);
      setActive({ session, operation, sql, profileId: profile.id });
      handedOff = true;
    } catch (failure) {
      if (version === generation.current) setError(extractApiError(failure, "Could not run the query."));
    } finally {
      if (!handedOff && version === generation.current) {
        submitting.current = false;
        setWorking(false);
      }
    }
  }

  async function stop() {
    if (!active) return;
    try {
      await stopOperation(active.session, active.operation);
    } catch (failure) {
      setError(extractApiError(failure, "Could not stop the query."));
    }
  }

  async function updateTransaction(update: (session: string) => Promise<TransactionState>) {
    if (!session || submitting.current) return;
    const version = generation.current;
    submitting.current = true;
    setWorking(true);
    setError(null);
    try {
      const state = await update(session);
      if (version === generation.current) setTransaction(state);
    } catch (failure) {
      if (version === generation.current) {
        setError(extractApiError(failure, "Could not update the transaction."));
        const state = await sessionTransaction(session).catch(() => null);
        if (state && version === generation.current) setTransaction(state);
      }
    } finally {
      if (version === generation.current) {
        submitting.current = false;
        setWorking(false);
      }
    }
  }

  const next = page && status && (page.nextOffset ?? (
    status.fetchedRows > page.start + page.result.rows.length ? page.start + page.result.rows.length : null
  ));
  async function applyEdits(object: ObjectRef, changes: RowChange[]) {
    if (!session || submitting.current) throw new Error("Wait for the current SQL operation to finish.");
    const id = session;
    const version = generation.current;
    submitting.current = true;
    setWorking(true);
    try {
      return await applyRowEdits(id, object, changes);
    } catch (failure) {
      throw new Error(extractApiError(failure, "Could not apply row changes."));
    } finally {
      const updated = await sessionTransaction(id).catch(() => null);
      if (version === generation.current) {
        if (updated) setTransaction(updated);
        submitting.current = false;
        setWorking(false);
      }
    }
  }
  return {
    session, opening, working, active: !!active, error, status, page, run, stop,
    transaction, applyEdits,
    setMode: (mode: TransactionMode) => updateTransaction((id) => setTransactionMode(id, mode)),
    finish: (action: TransactionAction) => updateTransaction((id) => finishTransaction(id, action)),
    hasPrevious: offset > 0,
    hasNext: next != null,
    previous: () => setOffset((offset) => Math.max(0, offset - PAGE_SIZE)),
    more: () => { if (next != null) setOffset(next); },
  };
}
