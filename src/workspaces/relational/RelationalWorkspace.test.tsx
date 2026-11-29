import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { beforeEach, expect, it, vi } from "vitest";
import type { ObjectDetail, ObjectRef } from "../../api/catalog";
import type { ConnectionProfile, RemoteSqlKind } from "../../api/types";
import { WorkspaceRouter } from "../../components/WorkspaceRouter";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const invokeMock = vi.mocked(invoke);
const column = { name: "amount", valueType: "decimal", databaseType: "decimal" };
const status = { elapsedMs: 3, fetchedRows: 1, affectedRows: null, message: null, state: "completed" };
const result = {
  columns: [column], rows: [[{ type: "decimal", value: "1234567890123456789012345678.1234567890" }]],
  metadata: { elapsedMs: 3, rowCount: 1 },
};

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (command) => {
    switch (command) {
      case "open_session": return "connection";
      case "start_sql": return "operation";
      case "poll_operation": return { ...status, id: "operation", resultId: "result" };
      case "session_transaction": return { mode: "auto", phase: "idle" };
      case "read_page": return { result, start: 0, nextOffset: null };
      case "catalog_completions": return [{ name: "items", schema: "fixture", columns: ["amount"] }];
      case "classify_sql_statement": return { safety: "readOnly", reason: "" };
      case "describe_catalog_object": return {
        ddl: "CREATE TABLE items (amount DECIMAL(38,10) NOT NULL)",
        columns: [{ name: "amount", databaseType: "decimal", nullable: false, defaultExpression: null,
          primaryKeyPosition: 1, writable: true }],
        foreignKeys: [], editable: true, identityColumns: ["amount"], indexes: [], triggers: [],
      } satisfies ObjectDetail;
      case "captured_preview_status": return { ...status, id: "capture", resultId: "preview-result" };
      case "captured_preview_page": return { result, start: 0, nextOffset: null };
      case "apply_row_edits": return 1;
      case "get_draft": return null;
      default: return [];
    }
  });
});

it.each([["mysql", "MySQL"], ["mariadb", "MariaDB"], ["sqlserver", "SQL Server"]] as const)(
  "runs SQL and opens write controls for a saved %s profile", async (kind: RemoteSqlKind, label) => {
    const object: ObjectRef = { catalog: "fixture", schema: kind === "sqlserver" ? "dbo" : "fixture",
      name: "items", kind: "table", identity: null };
    const profile: ConnectionProfile = { id: "profile", kind, displayName: "Fixture", secretRefs: [], lastUsedAt: null,
      config: { kind, host: "localhost", port: kind === "sqlserver" ? 1433 : 3306, database: "fixture",
        username: "fixture_user", tls: { rootCertificate: null } } };
    render(<WorkspaceRouter profile={profile} tabId="tab" sessionPassword="temporary" selectedDataset={null}
      selectedTable={{ profileId: profile.id, tableName: object.name, object }} onTablePreviewClose={vi.fn()} />);
    expect(screen.getByRole("heading", { name: `${label} Workspace` })).toBeVisible();
    await waitFor(() => expect(screen.getByRole("button", { name: "Run" })).toBeEnabled());
    expect(invokeMock).toHaveBeenCalledWith("open_session", { profile, tabId: "tab", password: "temporary" });
    expect(invokeMock).toHaveBeenCalledWith("catalog_completions", { profile, password: "temporary" });
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("start_sql", {
      session: "connection", sql: kind === "sqlserver" ? "SELECT DB_NAME();" : "SELECT DATABASE();",
    }));
    expect(await screen.findByRole("status")).toHaveTextContent("Completed");
    expect(await screen.findByRole("button", { name: "Import CSV" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "Edit rows" }));
    expect(screen.getByRole("region", { name: "Row changes" })).toBeVisible();
    expect(screen.getAllByText("1234567890123456789012345678.1234567890").length).toBeGreaterThan(0);
  },
);
