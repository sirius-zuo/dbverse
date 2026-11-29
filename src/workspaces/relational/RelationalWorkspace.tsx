import { useRef, useState } from "react";
import { objectKey, type ObjectRef } from "../../api/catalog";
import { remoteSqlLabels } from "../../api/databaseKinds";
import type { ConnectionProfile, RemoteSqlKind } from "../../api/types";
import { CatalogTablePreview } from "../../components/CatalogTablePreview";
import { QueryLibrary } from "../../components/QueryLibrary";
import { SqlEditor, type SqlEditorHandle } from "../../components/SqlEditor";
import { SqlResultPanel } from "../../components/SqlResultPanel";
import { useSqlCompletion } from "../../components/useSqlCompletion";
import { useSqlSession } from "../useSqlSession";

interface Props {
  profile: ConnectionProfile;
  dialect: RemoteSqlKind;
  tabId?: string;
  initialPassword?: string;
  selectedTable: ObjectRef | null;
  onTablePreviewClose(): void;
}

export function RelationalWorkspace({
  profile, dialect, tabId = profile.id, initialPassword, selectedTable, onTablePreviewClose,
}: Props) {
  const editor = useRef<SqlEditorHandle>(null);
  const query = useSqlSession(profile, tabId, initialPassword);
  const completion = useSqlCompletion(profile, initialPassword);
  const [sql, setSql] = useState(dialect === "sqlserver" ? "SELECT DB_NAME();" : "SELECT DATABASE();");
  const status = query.opening ? "testing" : query.session ? "ok" : "error";
  const statusLabel = query.opening ? "Connecting…" : query.session ? "Connected" : "Connection failed";

  return <section className="workspace relational-workspace">
    <header className="workspace-header">
      <div><h2>{remoteSqlLabels[dialect]} Workspace</h2><p>{profile.displayName}</p></div>
      <div className="pg-header-actions">
        <span className={`pg-conn-status pg-conn-status-${status}`}>{statusLabel}</span>
        <button onClick={() => editor.current?.run()} disabled={!query.session || query.working}>Run</button>
        {query.active && query.working && <button onClick={query.stop}>Stop</button>}
      </div>
    </header>
    <SqlEditor ref={editor} dialect={dialect} completion={completion}
      defaultSchema={dialect === "sqlserver" ? "dbo" : "database" in profile.config ? profile.config.database : undefined}
      text={sql} onChange={setSql} onRun={(statement) => void query.run(statement)} />
    <QueryLibrary profileId={profile.id} draft={sql} onOpen={setSql} />
    <SqlResultPanel query={query} />
    {selectedTable && <CatalogTablePreview key={objectKey(selectedTable)} profile={profile}
      object={selectedTable} password={initialPassword} onClose={onTablePreviewClose}
      edits={{ apply: query.applyEdits, phase: query.transaction.phase, enabled: !!query.session }} />}
  </section>;
}
