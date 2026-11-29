import "@testing-library/jest-dom";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { LanceDbWorkspace } from "./LanceDbWorkspace";
import { describeLanceDataset, searchLanceDb } from "../../api/lancedb";
import { embedTextOpenAI } from "../../api/embeddings";
import { capturedPreviewStatus, readCapturedPage, startCapturedPreview } from "../../api/transfer";
import type { ConnectionProfile } from "../../api/types";

vi.mock("../../api/lancedb", () => ({
  queryLanceDbDataset: vi.fn(),
  describeLanceDataset: vi.fn(),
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

vi.mock("../../api/transfer", async (original) => ({
  ...await original<typeof import("../../api/transfer")>(),
  startCapturedPreview: vi.fn(),
  capturedPreviewStatus: vi.fn(),
  readCapturedPage: vi.fn(),
  releaseCapture: vi.fn().mockResolvedValue(undefined),
}));

beforeEach(() => {
  vi.mocked(describeLanceDataset).mockResolvedValue({ fields: [], indexes: [] });
  const totals = new Map<string, number>();
  vi.mocked(startCapturedPreview).mockImplementation(async (owner, _profile, request) => {
    if (request.kind !== "lance") throw new Error("expected a LanceDB dataset");
    totals.set(owner, request.table === "large" ? 101 : request.table === "small" ? 2 : 0);
  });
  vi.mocked(capturedPreviewStatus).mockImplementation(async (owner) => ({
    id: owner, state: "completed", resultId: owner, fetchedRows: totals.get(owner) ?? 0,
    affectedRows: null, elapsedMs: 1, message: null,
  }));
  vi.mocked(readCapturedPage).mockImplementation(async (owner, _result, start, limit) => {
    const total = totals.get(owner) ?? 0;
    const length = Math.max(0, Math.min(limit, total - start));
    return { start, nextOffset: start + length < total ? start + length : null, result: {
      columns: [{ name: "id", valueType: "integer", databaseType: "int64" }],
      rows: Array.from({ length }, (_, index) => [{ type: "integer", value: index + start }]),
      metadata: { rowCount: length, elapsedMs: null, operationId: null, notice: null },
    } };
  });
});

it("restarts browsing at page one when a metadata filter changes", async () => {
  vi.mocked(describeLanceDataset).mockResolvedValue({
    fields: [{ name: "id", dimension: null, databaseType: "int64", filterable: true }],
    indexes: [{ name: "id_idx", kind: "BTree", columns: ["id"] }],
  });
  const user = userEvent.setup();
  render(<LanceDbWorkspace profile={profile} selectedDataset={{ profileId: profile.id, datasetName: "large" }}
    onDatasetPreviewClose={vi.fn()} />);
  await user.click(await screen.findByRole("button", { name: "3" }));
  await screen.findByText("101-101 of 101");
  await user.click(await screen.findByText("Metadata filters"));
  await user.selectOptions(screen.getByLabelText("Field"), "id");
  await user.type(screen.getByLabelText("Value"), "12");
  await user.click(screen.getByRole("button", { name: "Apply filter" }));
  expect(await screen.findByText("1-50 of 101")).toBeInTheDocument();
  expect(startCapturedPreview).toHaveBeenLastCalledWith(expect.any(String), profile,
    { kind: "lance", table: "large", filters: [{ field: "id", operator: "eq", value: "12" }] }, undefined);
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
  expect(startCapturedPreview).toHaveBeenLastCalledWith(expect.any(String), profile, { kind: "lance", table: "small" }, undefined);
  expect(readCapturedPage).toHaveBeenLastCalledWith(expect.any(String), expect.any(String), 0, 50);
  rerender(select("empty"));
  expect(await screen.findByText("0-0 of 0")).toBeInTheDocument();
});

it("selects a vector column from the table schema and searches it", async () => {
  vi.mocked(describeLanceDataset).mockResolvedValue({ fields: [
    { name: "first_vector", dimension: 2, databaseType: "FixedSizeList", filterable: false },
    { name: "second_vector", dimension: 2, databaseType: "FixedSizeList", filterable: false },
  ], indexes: [] });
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
  }, expect.any(String));
});
