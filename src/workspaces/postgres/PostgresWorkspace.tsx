import { SqlEditor, type SqlEditorHandle } from "../../components/SqlEditor";
import { useSqlCompletion } from "../../components/useSqlCompletion";
import { QueryLibrary } from "../../components/QueryLibrary";
import { recordExecutedQuery } from "../../api/queryLibrary";
import { useRef, useState, useEffect, useCallback } from "react";
import type { ConnectionProfile, ResultSet } from "../../api/types";
import { classifyStatement } from "../../api/tauri";
import { postgresExecuteQuery } from "../../api/postgres";
import { ResultGrid } from "../../components/ResultGrid";
import { CatalogTablePreview } from "../../components/CatalogTablePreview";
import { objectKey, type ObjectRef } from "../../api/catalog";

interface PostgresWorkspaceProps {
  profile: ConnectionProfile;
  initialPassword?: string;
  selectedTable?: ObjectRef | null;
  onTablePreviewClose(): void;
}

// Tauri rejects with a serialized AppError object, not a JS Error instance.
function extractError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error !== null) {
    const e = error as Record<string, unknown>;
    const message = typeof e.message === "string" ? e.message : "PostgreSQL query failed.";
    const details = typeof e.technicalDetails === "string" ? e.technicalDetails : null;
    return details ? `${message}: ${details}` : message;
  }
  return "PostgreSQL query failed.";
}

export function PostgresWorkspace({ profile, initialPassword, selectedTable, onTablePreviewClose }: PostgresWorkspaceProps) {
  const editor = useRef<SqlEditorHandle>(null);
  const completion = useSqlCompletion(profile, initialPassword);
  const [sql, setSql] = useState("select current_database(), current_schema();");
  const [result, setResult] = useState<ResultSet | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  const [connStatus, setConnStatus] = useState<"testing" | "ok" | "error">("testing");

  // Test the connection on mount using whatever password was provided.
  useEffect(() => {
    postgresExecuteQuery(profile, initialPassword || null, "SELECT 1")
      .then(() => setConnStatus("ok"))
      .catch((err) => {
        setConnStatus("error");
        setMessage(extractError(err));
      });
  // profile and initialPassword are fixed for the lifetime of this workspace instance.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const runQuery = useCallback(async (statement: string) => {
    if (running) return;
    setMessage(null);
    setRunning(true);
    try {
      const classification = await classifyStatement(statement);
      if (
        classification.safety === "mutating" ||
        classification.safety === "ambiguous"
      ) {
        const confirmed = window.confirm(
          `${classification.reason}\n\nRun this PostgreSQL statement anyway?`
        );
        if (!confirmed) return;
      }
      const res = await postgresExecuteQuery(profile, initialPassword || null, statement);
      setResult(res);
      void recordExecutedQuery(profile.id, statement, true).catch(() => {});
      setConnStatus("ok");
    } catch (error) {
      void recordExecutedQuery(profile.id, statement, false).catch(() => {});
      setMessage(extractError(error));
      setConnStatus("error");
    } finally {
      setRunning(false);
    }
  }, [profile, initialPassword, running]);

  const statusLabel =
    connStatus === "testing" ? "Testing…" :
    connStatus === "ok" ? "Connected" :
    "Connection failed";

  return (
    <section className="workspace postgres-workspace">
      <header className="workspace-header">
        <div>
          <h2>PostgreSQL Workspace</h2>
          <p>{profile.displayName}</p>
        </div>
        <div className="pg-header-actions">
          <span className={`pg-conn-status pg-conn-status-${connStatus}`}>{statusLabel}</span>
          <button onClick={() => editor.current?.run()} disabled={running}>{running ? "Running…" : "Run"}</button>
        </div>
      </header>
      <SqlEditor ref={editor} dialect="postgresql" completion={completion}
        text={sql} onChange={setSql} onRun={runQuery} />
      {message ? <div className="error-banner">{message}</div> : null}
      <QueryLibrary profileId={profile.id} draft={sql} onOpen={setSql} />
      <ResultGrid result={result} />
      {selectedTable && (
        <CatalogTablePreview
          key={objectKey(selectedTable)}
          profile={profile}
          object={selectedTable}
          password={initialPassword}
          onClose={onTablePreviewClose}
        />
      )}
    </section>
  );
}
