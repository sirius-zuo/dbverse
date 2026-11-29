import "@testing-library/jest-dom";
import { render, screen, fireEvent, within } from "@testing-library/react";
import { expect, it } from "vitest";
import { LanceRecordView } from "./LanceRecordView";

it("inspects every vector coordinate and nested field", () => {
  render(<LanceRecordView result={{
    columns: [
      { name: "vector", valueType: "vector", databaseType: "FixedSizeList" },
      { name: "data", valueType: "json", databaseType: "Struct" },
    ],
    rows: [[{ type: "vector", value: [1, 2, 3, 4, 5, 6] },
      { type: "json", value: { label: "nested value", active: true } }]],
    metadata: { rowCount: 1, elapsedMs: null, operationId: null, notice: null },
  }} />);
  fireEvent.click(screen.getByRole("button", { name: "Inspect record" }));
  const inspection = within(screen.getByRole("region", { name: "Record inspector" }));
  expect(inspection.getByText("[1, 2, 3, 4, 5, 6]")).toBeVisible();
  expect(inspection.getByText(/nested value/)).toBeVisible();
});
