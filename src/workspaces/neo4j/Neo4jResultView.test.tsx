import { describe, it, expect, vi } from "vitest";
import { act, render, screen, fireEvent, waitFor } from "@testing-library/react";
import { Neo4jResultView } from "./Neo4jResultView";
import type { Neo4jQueryResult } from "../../api/types";

vi.mock("./Neo4jGraphView", () => ({
  Neo4jGraphView: ({ graph }: { graph: { nodes: unknown[] } }) => (
    <div data-testid="graph-view-mock">{graph.nodes.length} nodes</div>
  ),
}));

const capturedPage = vi.fn();
vi.mock("../../api/neo4j", () => ({ neo4jCapturedPage: (...args: unknown[]) => capturedPage(...args) }));
const exportResultMock = vi.fn();
vi.mock("../../api/transfer", () => ({
  chooseExportDestination: vi.fn().mockResolvedValue("/tmp/neo4j-export.csv"),
  exportResult: (...args: unknown[]) => exportResultMock(...args),
  pollExport: vi.fn(),
  releaseExport: vi.fn(),
  cancelExport: vi.fn(),
}));

function resultWithGraph(): Neo4jQueryResult {
  return {
    table: {
      columns: [{ name: "n", valueType: "json", databaseType: null }],
      rows: [[{ type: "json", value: { labels: ["Person"] } }]],
      metadata: { rowCount: 1, elapsedMs: null, operationId: null, notice: null },
    },
    graph: {
      nodes: [{ elementId: "1", labels: ["Person"], properties: {} }],
      relationships: [],
    },
  };
}

function resultWithoutGraph(): Neo4jQueryResult {
  return {
    table: {
      columns: [{ name: "count", valueType: "integer", databaseType: null }],
      rows: [[{ type: "integer", value: 3 }]],
      metadata: { rowCount: 1, elapsedMs: null, operationId: null, notice: null },
    },
    graph: { nodes: [], relationships: [] },
  };
}

describe("Neo4jResultView", () => {
  it("defaults to the Graph tab when nodes are present", () => {
    render(<Neo4jResultView result={resultWithGraph()} />);
    expect(screen.getByTestId("graph-view-mock")).toBeTruthy();
  });

  it("defaults to the Table tab when there are no nodes", () => {
    render(<Neo4jResultView result={resultWithoutGraph()} />);
    expect(screen.getByText("3")).toBeTruthy();
  });

  it("shows 'No rows' on the Table tab when the result is empty", () => {
    render(
      <Neo4jResultView
        result={{
          table: { columns: [], rows: [], metadata: { rowCount: 0, elapsedMs: null, operationId: null, notice: null } },
          graph: { nodes: [], relationships: [] },
        }}
      />
    );
    expect(screen.getByText("No rows")).toBeTruthy();
  });

  it("keeps projection headers and export for a captured result with no rows", () => {
    const result = resultWithoutGraph();
    result.table.rows = [];
    result.table.metadata = { ...result.table.metadata, rowCount: 0, operationId: "empty-capture" };
    render(<Neo4jResultView result={result} captureOwner="owner" />);
    expect(screen.getByRole("columnheader", { name: /count/ })).toBeTruthy();
    expect(screen.getByText("No rows")).toBeTruthy();
    expect(screen.getByText("Export results")).toBeTruthy();
  });

  it("switches to the Graph tab when clicked", () => {
    render(<Neo4jResultView result={resultWithoutGraph()} />);
    fireEvent.click(screen.getByText("Graph"));
    expect(screen.getByText("No graph data")).toBeTruthy();
  });

  it("shows a placeholder before any query has run", () => {
    render(<Neo4jResultView result={null} />);
    expect(screen.getByText("No results yet.")).toBeTruthy();
  });

  it("pages captured results and keeps the original capture id for full export", async () => {
    const firstRows = Array.from({ length: 100 }, (_, index) => [{ type: "integer" as const, value: index + 1 }]);
    const result: Neo4jQueryResult = {
      table: {
        columns: [{ name: "value", valueType: "integer", databaseType: null }],
        rows: firstRows,
        metadata: { rowCount: 105, elapsedMs: null, operationId: "capture-result", notice: null },
      },
      graph: { nodes: [], relationships: [] },
    };
    capturedPage.mockResolvedValueOnce({
      result: { ...result.table, rows: [[{ type: "integer", value: 101 }], [{ type: "integer", value: 102 }],
        [{ type: "integer", value: 103 }], [{ type: "integer", value: 104 }], [{ type: "integer", value: 105 }]] },
      start: 100,
      nextOffset: null,
    });
    render(<Neo4jResultView result={result} captureOwner="owner" />);
    fireEvent.click(screen.getByText("More"));
    expect(await screen.findByText("105")).toBeTruthy();
    expect(capturedPage).toHaveBeenCalledWith("owner", "capture-result", 100, 100);
    fireEvent.click(screen.getByText("Previous"));
    expect(await screen.findByText("1")).toBeTruthy();
    fireEvent.click(screen.getByText("Export results"));
    fireEvent.click(screen.getByText("Export full result"));
    await waitFor(() => expect(exportResultMock).toHaveBeenCalledWith(
      { kind: "capture", owner: "owner", result: "capture-result" },
      { kind: "full" },
      "csv",
      "/tmp/neo4j-export.csv",
    ));
  });

  it("ignores an older capture page after a new result appears", async () => {
    const oldResult = resultWithoutGraph();
    oldResult.table.metadata = { ...oldResult.table.metadata, rowCount: 105, operationId: "old" };
    let completePage!: (page: { result: typeof oldResult.table; nextOffset: null }) => void;
    capturedPage.mockImplementationOnce(() => new Promise((resolve) => { completePage = resolve; }));

    const { rerender } = render(<Neo4jResultView result={oldResult} captureOwner="owner" />);
    fireEvent.click(screen.getByText("More"));
    const newResult = resultWithoutGraph();
    newResult.table.rows = [[{ type: "integer", value: 17 }]];
    rerender(<Neo4jResultView result={newResult} captureOwner="owner" />);
    await act(async () => completePage({ result: oldResult.table, nextOffset: null }));
    expect(screen.getByText("17")).toBeTruthy();
    expect(screen.queryByText("3")).toBeNull();
  });
});
