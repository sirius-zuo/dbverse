import { describe, it, expect, vi } from "vitest";
import { act, render, screen, fireEvent, waitFor } from "@testing-library/react";
import { Neo4jGraphView } from "./Neo4jGraphView";
import type { Neo4jGraphData } from "../../api/types";

vi.mock("react-force-graph-2d", () => ({
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  default: (props: any) => (
    <button
      data-testid="force-graph-mock"
      data-nodes={props.graphData.nodes.length}
      data-links={props.graphData.links.length}
      onClick={(event) => props.onNodeClick(props.graphData.nodes[event.shiftKey ? 1 : 0])}
    />
  ),
}));

function sampleGraph(): Neo4jGraphData {
  return {
    nodes: [
      { elementId: "1", labels: ["Person"], properties: { name: "Alice" } },
      { elementId: "2", labels: ["Person"], properties: { name: "Bob" } },
    ],
    relationships: [
      { elementId: "10", relType: "KNOWS", startNodeElementId: "1", endNodeElementId: "2", properties: {} },
    ],
  };
}

describe("Neo4jGraphView", () => {
  it("deduplicates pages and retains shared edges and the selected node on collapse", async () => {
    const graph = sampleGraph();
    const shared = { elementId: "3", labels: ["Person"], properties: { name: "Carol" } };
    const extra = { elementId: "4", labels: ["Person"], properties: {} };
    const edges = [
      { elementId: "11", relType: "KNOWS", startNodeElementId: "1", endNodeElementId: "3", properties: {} },
      { elementId: "12", relType: "KNOWS", startNodeElementId: "2", endNodeElementId: "3", properties: {} },
    ];
    const expand = vi.fn()
      .mockResolvedValueOnce({ nodes: [shared], relationships: [edges[0]], nextCursor: "11" })
      .mockResolvedValueOnce({ nodes: [shared, extra], relationships: edges, nextCursor: null })
      .mockResolvedValueOnce({ nodes: [shared], relationships: [edges[1]], nextCursor: null });
    render(<Neo4jGraphView graph={graph} expand={expand} />);
    const canvas = screen.getByTestId("force-graph-mock");
    fireEvent.click(canvas);
    fireEvent.click(screen.getByRole("button", { name: "Expand neighbors" }));
    fireEvent.click(await screen.findByRole("button", { name: "Load more neighbors" }));
    await waitFor(() => expect(canvas).toHaveAttribute("data-nodes", "4"));
    expect(canvas).toHaveAttribute("data-links", "3");
    expect(expand).toHaveBeenNthCalledWith(2, "1", "11");
    fireEvent.click(canvas, { shiftKey: true });
    fireEvent.click(screen.getByRole("button", { name: "Expand neighbors" }));
    await screen.findByRole("button", { name: "Collapse neighbors" });
    fireEvent.click(canvas);
    fireEvent.click(screen.getByRole("button", { name: "Collapse neighbors" }));
    expect(screen.getByText("Alice")).toBeVisible();
    expect(canvas).toHaveAttribute("data-nodes", "3");
    expect(canvas).toHaveAttribute("data-links", "2");
  });

  it("ignores an expansion response after a new query replaces the graph", async () => {
    let respond!: (value: Neo4jGraphData & { nextCursor: string | null }) => void;
    const expand = vi.fn(() => new Promise<Neo4jGraphData & { nextCursor: string | null }>((resolve) => { respond = resolve; }));
    const view = render(<Neo4jGraphView graph={sampleGraph()} expand={expand} />);
    fireEvent.click(screen.getByTestId("force-graph-mock"));
    fireEvent.click(screen.getByRole("button", { name: "Expand neighbors" }));
    view.rerender(<Neo4jGraphView graph={{ nodes: [{ elementId: "5", labels: [], properties: {} }], relationships: [] }} expand={expand} />);
    await act(async () => respond({ ...sampleGraph(), nextCursor: null }));
    expect(screen.getByTestId("force-graph-mock")).toHaveAttribute("data-nodes", "1");
    expect(screen.queryByText("Alice")).not.toBeInTheDocument();
  });

  it("passes node and edge counts to the graph library", () => {
    render(<Neo4jGraphView graph={sampleGraph()} />);
    const mock = screen.getByTestId("force-graph-mock");
    expect(mock.getAttribute("data-nodes")).toBe("2");
    expect(mock.getAttribute("data-links")).toBe("1");
  });

  it("shows 'No graph data' when there are no nodes", () => {
    render(<Neo4jGraphView graph={{ nodes: [], relationships: [] }} />);
    expect(screen.getByText("No graph data")).toBeTruthy();
  });

  it("opens the inspector when a node is clicked", () => {
    render(<Neo4jGraphView graph={sampleGraph()} />);
    fireEvent.click(screen.getByTestId("force-graph-mock"));
    expect(screen.getByText("Alice")).toBeTruthy();
  });
});
