import "@testing-library/jest-dom";
import { act, render, screen, within } from "@testing-library/react";
import { EditorView } from "@codemirror/view";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { deleteConnection, listConnections } from "./api/profiles";
import { closeSqlSession, finishTransaction, pollOperation, readPage, startSql, tabTransaction, type OperationStatus } from "./api/session";
import type { ConnectionProfile } from "./api/types";

vi.mock("./api/tauri", () => ({
  appVersion: () => Promise.resolve("0.1.0"),
  classifyStatement: () => Promise.resolve({ safety: "readOnly", reason: "SELECT" }),
}));
vi.mock("./api/profiles", () => ({
  listConnections: vi.fn().mockResolvedValue([]),
  saveConnection: (p: unknown) => Promise.resolve([p]),
  deleteConnection: vi.fn().mockResolvedValue([]),
}));
vi.mock("./api/session", async (original) => ({
  ...await original<typeof import("./api/session")>(),
  openSqlSession: vi.fn(async (profile: ConnectionProfile) => profile.id),
  startSql: vi.fn().mockResolvedValue("operation"),
  pollOperation: vi.fn(),
  readPage: vi.fn(),
  closeSqlSession: vi.fn().mockResolvedValue(undefined),
  tabTransaction: vi.fn().mockResolvedValue(null),
  sessionTransaction: vi.fn().mockResolvedValue({ mode: "auto", phase: "idle" }),
  finishTransaction: vi.fn().mockResolvedValue({ mode: "manual", phase: "idle" }),
}));

describe("App", () => {
  it("shows the db type picker on cold start", () => {
    render(<App />);
    expect(screen.getByText("dbverse")).toBeInTheDocument();
    expect(screen.getByText("SQLite")).toBeInTheDocument();
  });

  it("transitions to sidebar after picking a db type", async () => {
    render(<App />);
    await userEvent.click(screen.getByText("SQLite"));
    expect(screen.getByText("dbverse")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /sqlite/i })).toBeInTheDocument();
  });

  it("keeps a tab's draft, selection and late result when switching connections", async () => {
    const profile = (name: string): ConnectionProfile => ({
      id: name, kind: "sqlite", displayName: name,
      config: { kind: "sqlite", path: `/tmp/${name}.db` }, secretRefs: [], lastUsedAt: null,
    });
    let finish!: (status: OperationStatus) => void;
    vi.mocked(listConnections).mockResolvedValueOnce([profile("First"), profile("Second")]);
    vi.mocked(pollOperation).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    vi.mocked(readPage).mockResolvedValueOnce({
      start: 0, nextOffset: null,
      result: {
        columns: [{ name: "answer", valueType: "text", databaseType: null }],
        rows: [[{ type: "text", value: "first result" }]],
        metadata: { rowCount: 1, elapsedMs: null, operationId: null, notice: null },
      },
    });
    const user = userEvent.setup();
    render(<App />);
    await user.click(screen.getByText("SQLite"));
    await user.click(screen.getByRole("button", { name: "Open..." }));
    await user.click(await screen.findByRole("button", { name: "First" }));
    const getEditor = () => EditorView.findFromDOM(screen.getByRole("textbox", { name: "SQL editor" }))!;
    const firstEditor = getEditor();
    act(() => firstEditor.dispatch({ changes: { from: 0, to: firstEditor.state.doc.length, insert: "select 'first'" } }));
    await user.click(screen.getByRole("button", { name: "Run" }));
    expect(startSql).toHaveBeenCalledWith("First", "select 'first'");
    act(() => firstEditor.dispatch({ selection: { anchor: 0, head: 6 } }));
    await user.click(screen.getByRole("button", { name: "Open..." }));
    await user.click(screen.getByRole("button", { name: "Second" }));
    const secondEditor = getEditor();
    act(() => secondEditor.dispatch({ changes: { from: 0, to: secondEditor.state.doc.length, insert: "select 'second'" } }));
    finish({ id: "operation", state: "completed", resultId: "result", elapsedMs: 3,
      fetchedRows: 1, affectedRows: null, message: null });
    expect(screen.queryByRole("cell", { name: "first result" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "First" }));
    expect(getEditor().state.doc.toString()).toBe("select 'first'");
    expect(getEditor().state.selection.main.to).toBe(6);
    expect(await screen.findByRole("cell", { name: "first result" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Close First" }));
    await user.click(screen.getByRole("button", { name: "Open..." }));
    await user.click(screen.getByRole("button", { name: "First" }));
    expect(getEditor().state.doc.toString()).not.toBe("select 'first'");
  });

  it.each([["Commit", "commit"], ["Roll Back", "rollback"]] as const)(
    "offers Stay and %s before closing a pending session",
    async (label, action) => {
      vi.mocked(finishTransaction).mockClear();
      const profile: ConnectionProfile = {
        id: "manual", kind: "sqlite", displayName: "Pending changes",
        config: { kind: "sqlite", path: "/tmp/manual.db" }, secretRefs: [], lastUsedAt: null,
      };
      vi.mocked(listConnections).mockResolvedValueOnce([profile]);
      vi.mocked(tabTransaction).mockResolvedValueOnce(["session", { mode: "manual", phase: "pending" }])
        .mockResolvedValueOnce(["session", { mode: "manual", phase: "pending" }]);
      const user = userEvent.setup();
      render(<App />);
      await user.click(screen.getByText("SQLite"));
      await user.click(screen.getByRole("button", { name: "Open..." }));
      await user.click(await screen.findByRole("button", { name: "Pending changes" }));
      const close = () => screen.getByRole("button", { name: "Close Pending changes" });
      await user.click(close());
      const first = await screen.findByRole("dialog", { name: "Close SQL tab" });
      await user.click(within(first).getByRole("button", { name: "Stay" }));
      expect(close()).toBeInTheDocument();
      expect(finishTransaction).not.toHaveBeenCalled();
      await user.click(close());
      const second = await screen.findByRole("dialog", { name: "Close SQL tab" });
      await user.click(within(second).getByRole("button", { name: label }));
      expect(finishTransaction).toHaveBeenCalledWith("session", action);
      expect(screen.queryByRole("button", { name: "Close Pending changes" })).not.toBeInTheDocument();
    },
  );

  it("resolves a pending SQL transaction before deleting its saved profile", async () => {
    vi.mocked(deleteConnection).mockClear();
    vi.mocked(finishTransaction).mockClear();
    vi.mocked(closeSqlSession).mockClear();
    const profile: ConnectionProfile = {
      id: "saved-pending", kind: "sqlite", displayName: "Saved pending",
      config: { kind: "sqlite", path: "/tmp/saved-pending.db" }, secretRefs: [], lastUsedAt: null,
    };
    vi.mocked(listConnections).mockResolvedValueOnce([profile]);
    const transaction = ["saved-session", { mode: "manual", phase: "pending" }] as const;
    vi.mocked(tabTransaction).mockResolvedValueOnce([...transaction]).mockResolvedValueOnce([...transaction]);
    const user = userEvent.setup();
    render(<App />);
    await user.click(screen.getByText("SQLite"));
    const openMenu = () => user.click(screen.getByRole("button", { name: "Open..." }));
    await openMenu();
    await user.click(await screen.findByRole("button", { name: "Saved pending" }));
    await openMenu();
    await user.click(screen.getByTitle("Delete"));
    await user.click(within(await screen.findByRole("dialog", { name: "Delete connection" }))
      .getByRole("button", { name: "Stay" }));
    expect(deleteConnection).not.toHaveBeenCalled();
    expect(finishTransaction).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Close Saved pending" })).toBeInTheDocument();

    await openMenu();
    await user.click(screen.getByTitle("Delete"));
    await user.click(within(await screen.findByRole("dialog", { name: "Delete connection" }))
      .getByRole("button", { name: "Roll Back" }));
    expect(finishTransaction).toHaveBeenCalledWith("saved-session", "rollback");
    expect(closeSqlSession).toHaveBeenCalledWith("saved-session");
    expect(deleteConnection).toHaveBeenCalledWith(profile.id);
    expect(vi.mocked(closeSqlSession).mock.invocationCallOrder[0]).toBeLessThan(
      vi.mocked(deleteConnection).mock.invocationCallOrder[0],
    );
    expect(screen.queryByRole("button", { name: "Close Saved pending" })).not.toBeInTheDocument();
  });
});
