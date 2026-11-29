import "@testing-library/jest-dom";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { LanceDbWorkspace } from "./LanceDbWorkspace";
import { describeLanceDbVectors, queryLanceDbDataset, searchLanceDb } from "../../api/lancedb";
import { embedTextOpenAI } from "../../api/embeddings";
import type { ConnectionProfile } from "../../api/types";

vi.mock("../../api/lancedb", () => ({
  queryLanceDbDataset: vi.fn(),
  describeLanceDbVectors: vi.fn(),
  searchLanceDb: vi.fn(),
}));

vi.mock("../../api/embeddings", () => ({ embedTextOpenAI: vi.fn() }));

const profile: ConnectionProfile = {
  id: "lance",
  displayName: "Fixture",
  kind: "lancedb",
  config: { kind: "lancedb", path: "/test" },
  secretRefs: [],
  lastUsedAt: null,
};

beforeEach(() => {
  vi.mocked(queryLanceDbDataset).mockImplementation(async ({ table, offset, limit }) => {
    const rowCount = table === "large" ? 101 : table === "small" ? 2 : 0;
    const columns = [{ name: "id", valueType: "integer" as const, databaseType: "int64" }];
    const length = Math.max(0, Math.min(limit, rowCount - offset));
    return [
      { name: table, columnNames: ["id"], columnTypes: ["int64"], rowCount },
      {
        columns,
        rows: Array.from({ length }, (_, index) => [{ type: "integer", value: index + offset }]),
        metadata: { rowCount: length, elapsedMs: null, operationId: null, notice: null },
      },
    ];
  });
});

it("pages beyond the first batch and resets on switching datasets", async () => {
  const close = vi.fn();
  const select = (datasetName: string) => (
    <LanceDbWorkspace profile={profile} selectedDataset={{ profileId: profile.id, datasetName }}
      onDatasetPreviewClose={close} />
  );
  const { rerender } = render(select("large"));
  expect(await screen.findByText("1-50 of 101")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "3" }));
  expect(await screen.findByText("101-101 of 101")).toBeInTheDocument();
  rerender(select("small"));
  expect(await screen.findByText("1-2 of 2")).toBeInTheDocument();
  expect(queryLanceDbDataset).toHaveBeenLastCalledWith(expect.objectContaining({ table: "small", offset: 0 }));
  rerender(select("empty"));
  expect(await screen.findByText("0-0 of 0")).toBeInTheDocument();
});

it("selects a vector column from the table schema and searches it", async () => {
  vi.mocked(describeLanceDbVectors).mockResolvedValue([
    { name: "first_vector", dimension: 2 },
    { name: "second_vector", dimension: 2 },
  ]);
  vi.mocked(embedTextOpenAI).mockResolvedValue({ vector: [0, 0], dimensions: 2, model: "text-embedding-3-small" });
  vi.mocked(searchLanceDb).mockResolvedValue({
    columns: [],
    rows: [],
    metadata: { rowCount: 0, elapsedMs: null, operationId: null, notice: null },
  });
  render(<LanceDbWorkspace profile={profile} selectedDataset={null} onDatasetPreviewClose={vi.fn()} />);
  await userEvent.type(screen.getByLabelText("Table"), "vectors");
  await screen.findByRole("option", { name: "second_vector" });
  await userEvent.selectOptions(screen.getByLabelText("Vector field"), "second_vector");
  await userEvent.type(screen.getByLabelText("Query"), "fixture");
  await userEvent.click(screen.getByRole("button", { name: "Embed + Search" }));
  expect(searchLanceDb).toHaveBeenCalledWith({
    path: "/test", table: "vectors", vectorField: "second_vector", vector: [0, 0], topK: 10,
  });
});
