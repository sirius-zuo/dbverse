import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ObjectDetail } from "../api/catalog";
import type { ResultSet } from "../api/types";
import { RowEditPanel, type RowChange } from "./RowEditPanel";

const detail: ObjectDetail = {
  ddl: null,
  columns: [
    { name: "id", databaseType: "INTEGER", nullable: false, defaultExpression: null, primaryKeyPosition: 1, writable: false },
    { name: "name", databaseType: "TEXT", nullable: false, defaultExpression: null, primaryKeyPosition: null, writable: true },
    { name: "note", databaseType: "TEXT", nullable: true, defaultExpression: null, primaryKeyPosition: null, writable: true },
  ],
  indexes: [], triggers: [], foreignKeys: [], editable: true, identityColumns: ["id"],
};

const result: ResultSet = {
  columns: [
    { name: "id", valueType: "integer", databaseType: "INTEGER" },
    { name: "name", valueType: "text", databaseType: "TEXT" },
    { name: "note", valueType: "text", databaseType: "TEXT" },
  ],
  rows: [
    [{ type: "integer", value: 7 }, { type: "text", value: "before" }, { type: "null" }],
  ],
  metadata: { rowCount: 1, elapsedMs: 1, operationId: "query", notice: null },
};

function setup(apply = vi.fn<(...args: [RowChange[]]) => Promise<number>>().mockResolvedValue(1)) {
  const onApplied = vi.fn();
  render(<RowEditPanel detail={detail} result={result} apply={apply} onApplied={onApplied} />);
  return { apply, onApplied };
}

describe("RowEditPanel", () => {
  beforeEach(() => vi.clearAllMocks());

  it("stages an update with exact text and keeps it when apply reports a conflict", async () => {
    const apply = vi.fn<(...args: [RowChange[]]) => Promise<number>>().mockRejectedValue(new Error("Row changed"));
    setup(apply);

    fireEvent.change(screen.getByLabelText("Updated name"), { target: { value: "  exact value  " } });
    fireEvent.click(screen.getByRole("button", { name: "Stage update" }));
    expect(screen.getByText(/1 pending change/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Apply changes" }));

    await screen.findByRole("alert");
    expect(apply).toHaveBeenCalledWith([{
      kind: "update",
      original: { id: { type: "integer", value: 7 }, name: { type: "text", value: "before" }, note: { type: "null" } },
      values: { name: "  exact value  " },
    }]);
    expect(screen.getByText(/1 pending change/)).toBeTruthy();
    expect(screen.getByRole("listitem").textContent).toContain('name: "  exact value  "');
  });

  it("allows discarding staged changes without applying them", () => {
    const { apply } = setup();
    fireEvent.change(screen.getByLabelText("Updated name"), { target: { value: "after" } });
    fireEvent.click(screen.getByRole("button", { name: "Stage update" }));
    fireEvent.click(screen.getByRole("button", { name: "Discard pending changes" }));
    expect(screen.getByText(/No pending changes/)).toBeTruthy();
    expect(apply).not.toHaveBeenCalled();
  });

  it("stages insert, delete, and nullable values while omitting defaulted fields", () => {
    setup();
    fireEvent.change(screen.getByLabelText("New name"), { target: { value: "new row" } });
    fireEvent.click(screen.getByRole("button", { name: "Stage insert" }));
    expect(screen.getByText(/1 pending change/)).toBeTruthy();
    fireEvent.change(screen.getByLabelText("New name"), { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: /Use database default for name/ }));
    fireEvent.click(screen.getByRole("button", { name: "Stage insert" }));
    expect(screen.getByText(/2 pending changes/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Stage delete for row 1" }));
    expect(screen.getByText(/3 pending changes/)).toBeTruthy();
  });
});
