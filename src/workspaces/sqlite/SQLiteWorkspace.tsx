import { SqlEditor, type SqlEditorHandle } from "../../components/SqlEditor";
import { useSqlCompletion } from "../../components/useSqlCompletion";
import { QueryLibrary } from "../../components/QueryLibrary";
import { recordExecutedQuery } from "../../api/queryLibrary";
import { useRef, useState, useEffect } from "react";
import type { ConnectionProfile, ResultSet, TableSchema } from "../../api/types";
import { classifyStatement } from "../../api/tauri";
import { sqliteExecuteFileQuery } from "../../api/sqlite";
import { ResultGrid } from "../../components/ResultGrid";
import { TablePreview } from "../../components/TablePreview";
import { sqliteGetTableSchema } from "../../api/browse";

interface SQLiteWorkspaceProps {
  profile: ConnectionProfile;
  selectedTable: { tableName: string } | null;
  onTablePreviewClose(): void;
}

export function SQLiteWorkspace({ profile, selectedTable, onTablePreviewClose }: SQLiteWorkspaceProps) {
  const path =
    profile.config.kind === "sqlite" ? profile.config.path : "";
  const editor = useRef<SqlEditorHandle>(null);
  const completion = useSqlCompletion(profile);
  const [sql, setSql] = useState(
    "select name, type from sqlite_master order by type, name;"
  );
  const [result, setResult] = useState<ResultSet | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [tableSchema, setTableSchema] = useState<TableSchema | null>(null);
  const [tableError, setTableError] = useState<string | null>(null);

  // Load table schema when selectedTable changes
  useEffect(() => {
    if (!path || !selectedTable) {
      setTableSchema(null);
      setTableError(null);
      return;
    }
    const tableName = selectedTable.tableName;
    sqliteGetTableSchema(path, tableName)
      .then((schema) => {
        setTableSchema(schema);
        setTableError(null);
      })
      .catch((e) => {
        setTableError(e instanceof Error ? e.message : "Failed to load table schema");
        setTableSchema(null);
      });
  }, [path, selectedTable]);

  async function runQuery(statement: string) {
    setMessage(null);
    const classification = await classifyStatement(statement);
    if (
      classification.safety === "mutating" ||
      classification.safety === "ambiguous"
    ) {
      const confirmed = window.confirm(
        `${classification.reason}\n\nRun this SQLite statement anyway?`
      );
      if (!confirmed) return;
    }

    try {
      setResult(await sqliteExecuteFileQuery(path, statement));
      void recordExecutedQuery(profile.id, statement, true).catch(() => {});
    } catch (error) {
      void recordExecutedQuery(profile.id, statement, false).catch(() => {});
      setMessage(
        error instanceof Error ? error.message : "SQLite query failed."
      );
    }
  }

  return (
    <section className="workspace sqlite-workspace">
      <header className="workspace-header">
        <div>
          <h2>SQLite Workspace</h2>
          <p>{path || "No file path selected"}</p>
        </div>
        <button onClick={() => editor.current?.run()} disabled={!path.trim()}>
          Run
        </button>
      </header>
      <SqlEditor ref={editor} dialect="sqlite" completion={completion}
        text={sql} onChange={setSql} onRun={runQuery} />
      {message ? (
        <div className="error-banner">{message}</div>
      ) : null}
      <QueryLibrary profileId={profile.id} draft={sql} onOpen={setSql} />
      <ResultGrid result={result} />
      {selectedTable && tableError && (
        <div className="table-preview-error">{tableError}</div>
      )}
      {selectedTable && tableSchema && (
        <TablePreview
          key={tableSchema.name}
          profile={profile}
          tableSchema={tableSchema}
          onClose={onTablePreviewClose}
        />
      )}
    </section>
  );
}
