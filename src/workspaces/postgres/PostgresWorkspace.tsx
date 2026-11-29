import { SqlResultPanel } from "../../components/SqlResultPanel";
import { useSqlSession } from "../useSqlSession";
import { SqlEditor, type SqlEditorHandle } from "../../components/SqlEditor";
import { useSqlCompletion } from "../../components/useSqlCompletion";
import { QueryLibrary } from "../../components/QueryLibrary";
import { useRef, useState } from "react";
import type { ConnectionProfile } from "../../api/types";
import { CatalogTablePreview } from "../../components/CatalogTablePreview";
import { objectKey, type ObjectRef } from "../../api/catalog";

interface PostgresWorkspaceProps {
  profile: ConnectionProfile;
  tabId?: string;
  initialPassword?: string;
  selectedTable?: ObjectRef | null;
  onTablePreviewClose(): void;
}

export function PostgresWorkspace({ profile, tabId = profile.id, initialPassword, selectedTable, onTablePreviewClose }: PostgresWorkspaceProps) {
  const editor = useRef<SqlEditorHandle>(null);
  const completion = useSqlCompletion(profile, initialPassword);
  const [sql, setSql] = useState("select current_database(), current_schema();");
  const query = useSqlSession(profile, tabId, initialPassword);
  const connStatus = query.opening ? "testing" : query.session ? "ok" : "error";
  const statusLabel = query.opening ? "Connecting…" : query.session ? "Connected" : "Connection failed";
  return (
    <section className="workspace postgres-workspace">
      <header className="workspace-header">
        <div>
          <h2>PostgreSQL Workspace</h2>
          <p>{profile.displayName}</p>
        </div>
        <div className="pg-header-actions">
          <span className={`pg-conn-status pg-conn-status-${connStatus}`}>{statusLabel}</span>
          <button onClick={() => editor.current?.run()} disabled={!query.session || query.working}>Run</button>
          {query.active && query.working && <button onClick={query.stop}>Stop</button>}
        </div>
      </header>
      <SqlEditor ref={editor} dialect="postgresql" completion={completion}
        text={sql} onChange={setSql} onRun={query.run} />
      <QueryLibrary profileId={profile.id} draft={sql} onOpen={setSql} />
      <SqlResultPanel query={query} />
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
