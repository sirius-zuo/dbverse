import type { ConnectionProfile, Tab, TableSelection, DatasetSelection } from "../api/types";
import { TabBar } from "./TabBar";
import { WorkspaceRouter } from "./WorkspaceRouter";
import { NewConnectionForm } from "./NewConnectionForm";
import { SaveConnectionModal } from "./SaveConnectionModal";

export interface WorkspaceSelection {
  table?: TableSelection;
  dataset?: DatasetSelection;
  redisKey?: string;
  neo4jQuery?: { cypher: string; nonce: string };
}

interface Props {
  tabs: Tab[];
  activeTabId: string | null;
  pendingSave: { tabId: string; profile: ConnectionProfile; error?: string } | null;
  onActivate(id: string): void;
  onClose(id: string): void;
  onNew(): void;
  onConnectNew(tabId: string, profile: ConnectionProfile, password?: string, sshPassword?: string): void;
  onConnectEdit(tabId: string, profile: ConnectionProfile, sshPassword?: string): void;
  onSave(tabId: string, name: string): void;
  onSkipSave(tabId: string): void;
  onCancelSave(): void;
  selections: Record<string, WorkspaceSelection>;
  onTablePreviewClose(tabId: string): void;
  onInteract?(): void;
}

export function WorkspaceArea({
  tabs,
  activeTabId,
  pendingSave,
  onActivate,
  onClose,
  onNew,
  onConnectNew,
  onConnectEdit,
  onSave,
  onSkipSave,
  onCancelSave,
  selections,
  onTablePreviewClose,
  onInteract,
}: Props) {
  const activeTab = tabs.find((t) => t.id === activeTabId) ?? null;

  function renderContent() {
    if (!activeTab) {
      return (
        <section className="workspace-empty">
          <h2>No connection open</h2>
          <p>Open a saved connection or click + New.</p>
        </section>
      );
    }
    if (activeTab.type === "new-connection") {
      return (
        <NewConnectionForm
          kind={activeTab.kind}
          onConnect={(profile, password, sshPassword) => onConnectNew(activeTab.id, profile, password, sshPassword)}
          onCancel={() => onClose(activeTab.id)}
        />
      );
    }
    if (activeTab.type === "edit-connection") {
      return (
        <NewConnectionForm
          kind={activeTab.profile.kind}
          initialProfile={activeTab.profile}
          onConnect={(profile, _password, sshPassword) => onConnectEdit(activeTab.id, profile, sshPassword)}
          onCancel={() => onClose(activeTab.id)}
        />
      );
    }
    return null;
  }

  return (
    <div className="workspace-area" onClickCapture={onInteract}>
      <TabBar
        tabs={tabs}
        activeTabId={activeTabId}
        onActivate={onActivate}
        onClose={onClose}
        onNew={onNew}
      />
      {renderContent()}
      {tabs.map((tab) => {
        if (tab.type !== "workspace") return null;
        const selection = selections[tab.id];
        return (
          <div key={tab.id} hidden={tab.id !== activeTabId} className="workspace-panel">
            <WorkspaceRouter
              profile={tab.profile}
              tabId={tab.id}
              sessionPassword={tab.sessionPassword}
              selectedTable={selection?.table ?? null}
              selectedDataset={selection?.dataset ?? null}
              selectedRedisKey={selection?.redisKey ?? null}
              selectedNeo4jQuery={selection?.neo4jQuery ?? null}
              onTablePreviewClose={() => onTablePreviewClose(tab.id)}
            />
          </div>
        );
      })}
      {pendingSave && (
        <SaveConnectionModal
          defaultName={pendingSave.profile.displayName}
          error={pendingSave.error}
          onSave={(name) => onSave(pendingSave.tabId, name)}
          onSkip={() => onSkipSave(pendingSave.tabId)}
          onCancel={onCancelSave}
        />
      )}
    </div>
  );
}
