import "@testing-library/jest-dom";
import { render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { PgExplainView } from "./PgExplainView";

it("renders estimated costs and the child operations of a plan", () => {
  render(<PgExplainView plan={{
    operation: "Nested Loop", relation: null, startupCost: 0, totalCost: 2,
    estimatedRows: 1, children: [{
      operation: "Seq Scan", relation: "fixture", startupCost: 0,
      totalCost: 1, estimatedRows: 1, children: [],
    }],
  }} />);
  expect(screen.getByText("Nested Loop")).toBeVisible();
  expect(screen.getByText("Seq Scan")).toBeVisible();
  expect(screen.getByText(/fixture/)).toBeVisible();
  expect(screen.getByText(/Cost 0–2/)).toBeVisible();
});
