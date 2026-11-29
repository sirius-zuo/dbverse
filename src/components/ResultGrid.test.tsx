import "@testing-library/jest-dom";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ResultGrid } from "./ResultGrid";
import type { ResultSet } from "../api/types";

it("displays and copies exact numeric values, distinct from null and unsupported data", () => {
  const decimal = "123456789012345678901234567890.00100";
  const integer = "9007199254740993";
  const result: ResultSet = {
    columns: [
      { name: "decimal", valueType: "decimal", databaseType: "numeric" },
      { name: "integer", valueType: "integer", databaseType: "int8" },
      { name: "unset", valueType: "null", databaseType: "numeric" },
      { name: "unknown", valueType: "databaseSpecific", databaseType: "point" },
    ],
    rows: [[
      { type: "decimal", value: decimal },
      { type: "integerText", value: integer },
      { type: "null" },
      { type: "unsupported", value: "point" },
    ]],
    metadata: { rowCount: 1, elapsedMs: null, operationId: null, notice: null },
  };
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });

  render(<ResultGrid result={result} />);
  expect(screen.getByText("NULL")).toBeInTheDocument();
  expect(screen.getByText("Unsupported type: point")).toBeInTheDocument();
  for (const exact of [decimal, integer]) {
    fireEvent.contextMenu(screen.getByText(exact));
    fireEvent.click(screen.getByRole("button", { name: "Copy" }));
    expect(writeText).toHaveBeenLastCalledWith(exact);
  }
});

it("copies a row or rectangular selection with column headers", () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  render(<ResultGrid result={{
    columns: ["id", "name", "status"].map((name) => ({ name, valueType: "text", databaseType: null })),
    rows: [
      ["1", "Alice", "Ready"], ["2", "Bob", "Queued"],
    ].map((row) => row.map((value) => ({ type: "text", value }))),
    metadata: { rowCount: 2, elapsedMs: null, operationId: null, notice: null },
  }} />);
  fireEvent.click(screen.getByRole("button", { name: "Select row 2" }));
  fireEvent.click(screen.getByRole("button", { name: "Copy selection" }));
  expect(writeText).toHaveBeenLastCalledWith("id\tname\tstatus\n2\tBob\tQueued");
  fireEvent.click(screen.getByText("Alice"));
  fireEvent.click(screen.getByText("Queued"), { shiftKey: true });
  fireEvent.click(screen.getByRole("button", { name: "Copy selection" }));
  expect(writeText).toHaveBeenLastCalledWith("name\tstatus\nAlice\tReady\nBob\tQueued");
});
