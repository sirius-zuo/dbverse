import { SqlResultPanel } from "../../components/SqlResultPanel";
import { useSqlSession } from "../useSqlSession";
import { SqlEditor, type SqlEditorHandle } from "../../components/SqlEditor";
import { useSqlCompletion } from "../../components/useSqlCompletion";
import { QueryLibrary } from "../../components/QueryLibrary";
import { useRef, useState, useEffect } from "react";
import type { ConnectionProfile, TableSchema } from "../../api/types";
import { TablePreview } from "../../components/TablePreview";
import { sqliteGetTableSchema } from "../../api/browse";

interface SQLiteWorkspaceProps {
  profile: ConnectionProfile;
  tabId?: string;
  selectedTable: { tableName: string } | null;
  onTablePreviewClose(): void;
}

export function SQLiteWorkspace({ profile, tabId = profile.id, selectedTable, onTablePreviewClose }: SQLiteWorkspaceProps) {
  const path =
    profile.config.kind === "sqlite" ? profile.config.path : "";
  const editor = useRef<SqlEditorHandle>(null);
  const completion = useSqlCompletion(profile);
  const [sql, setSql] = useState(
    "select name, type from sqlite_master order by type, name;"
  );
  const query = useSqlSession(profile, tabId);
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

  return (
    <section className="workspace sqlite-workspace">
      <header className="workspace-header">
        <div>
          <h2>SQLite Workspace</h2>
          <p>{path || "No file path selected"}</p>
        </div>
        <div className="pg-header-actions">
          <button onClick={() => editor.current?.run()} disabled={!query.session || query.working}>Run</button>
          {query.active && query.working && <button onClick={query.stop}>Stop</button>}
        </div>
      </header>
      <SqlEditor ref={editor} dialect="sqlite" completion={completion}
        text={sql} onChange={setSql} onRun={query.run} />
      <QueryLibrary profileId={profile.id} draft={sql} onOpen={setSql} />
      <SqlResultPanel query={query} />
      {selectedTable && tableError && (
        <div className="table-preview-error">{tableError}</div>
      )}
      {selectedTable && tableSchema && (
        <TablePreview
          key={tableSchema.name}
          profile={profile}
          tableSchema={tableSchema}
          edits={{ apply: query.applyEdits, phase: query.transaction.phase, enabled: !!query.session }}
          onClose={onTablePreviewClose}
        />
      )}
    </section>
  );
}
