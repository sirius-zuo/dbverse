import { SqlResultPanel } from "../../components/SqlResultPanel";
import { useSqlSession } from "../useSqlSession";
import { SqlEditor, type SqlEditorHandle } from "../../components/SqlEditor";
import { useSqlCompletion } from "../../components/useSqlCompletion";
import { QueryLibrary } from "../../components/QueryLibrary";
import { useRef, useState } from "react";
import type { ConnectionProfile } from "../../api/types";
import { CatalogTablePreview } from "../../components/CatalogTablePreview";
import { objectKey, type ObjectRef } from "../../api/catalog";
import { explainRead, type PlanNode } from "../../api/session";
import { extractApiError } from "../../api/errors";
import { PgExplainView } from "./PgExplainView";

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
  const [plan, setPlan] = useState<PlanNode | null>(null);
  const [explainError, setExplainError] = useState<string | null>(null);
  const [explaining, setExplaining] = useState(false);
  const connStatus = query.opening ? "testing" : query.session ? "ok" : "error";
  const statusLabel = query.opening ? "Connecting…" : query.session ? "Connected" : "Connection failed";

  async function explain() {
    const statement = editor.current?.currentStatement();
    if (!query.session || explaining || query.working) return;
    setPlan(null);
    setExplainError(null);
    if (!statement) {
      setExplainError("Select one read query to explain.");
      return;
    }
    setExplaining(true);
    try {
      setPlan(await explainRead(query.session, statement));
    } catch (error) {
      setExplainError(extractApiError(error, "Could not get an estimated plan."));
    } finally {
      setExplaining(false);
    }
  }
  return (
    <section className="workspace postgres-workspace">
      <header className="workspace-header">
        <div>
          <h2>PostgreSQL Workspace</h2>
          <p>{profile.displayName}</p>
        </div>
        <div className="pg-header-actions">
          <span className={`pg-conn-status pg-conn-status-${connStatus}`}>{statusLabel}</span>
          <button onClick={() => editor.current?.run()} disabled={!query.session || query.working || explaining}>Run</button>
          <button onClick={() => void explain()} disabled={!query.session || query.working || explaining}>Explain</button>
          {query.active && query.working && <button onClick={query.stop}>Stop</button>}
        </div>
      </header>
      <SqlEditor ref={editor} dialect="postgresql" completion={completion}
        text={sql} onChange={setSql} onRun={(statement) => { if (!explaining) void query.run(statement); }} />
      <QueryLibrary profileId={profile.id} draft={sql} onOpen={setSql} />
      <SqlResultPanel query={query} />
      {explainError && <p className="error-banner" role="alert">{explainError}</p>}
      {plan && <PgExplainView plan={plan} />}
      {selectedTable && (
        <CatalogTablePreview
          key={objectKey(selectedTable)}
          profile={profile}
          object={selectedTable}
          password={initialPassword}
          edits={{ apply: query.applyEdits, phase: query.transaction.phase, enabled: !!query.session }}
          onClose={onTablePreviewClose}
        />
      )}
    </section>
  );
}
