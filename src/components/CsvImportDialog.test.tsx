import { describe, it, expect, vi, beforeEach } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { CsvImportDialog } from "./CsvImportDialog";
import {
  chooseCsvSource,
  previewCsv,
  startCsvImport,
  pollCsvImport,
  stopCsvImport,
  releaseCsvImport,
} from "../api/csvImport";
import type { ConnectionProfile } from "../api/types";
import type { ObjectDetail, ObjectRef } from "../api/catalog";

vi.mock("../api/csvImport", () => ({
  chooseCsvSource: vi.fn(),
  previewCsv: vi.fn(),
  startCsvImport: vi.fn(),
  pollCsvImport: vi.fn(),
  stopCsvImport: vi.fn(),
  releaseCsvImport: vi.fn(),
}));

const profile: ConnectionProfile = {
  id: "pg", displayName: "Warehouse", kind: "postgresql",
  config: { kind: "postgresql", host: "localhost", port: 5432, database: "analytics", username: "app", sslMode: "disable" },
  secretRefs: [], lastUsedAt: null,
};
const object: ObjectRef = { catalog: "analytics", schema: "public", name: "people", kind: "table", identity: null };
const detail: ObjectDetail = {
  ddl: null,
  columns: [
    { name: "name", databaseType: "text", nullable: false, defaultExpression: null, primaryKeyPosition: null, writable: true },
    { name: "note", databaseType: "text", nullable: true, defaultExpression: null, primaryKeyPosition: null, writable: true },
    { name: "id", databaseType: "integer", nullable: false, defaultExpression: "generated", primaryKeyPosition: 1, writable: false },
  ],
  indexes: [], triggers: [], foreignKeys: [],
};

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(chooseCsvSource).mockResolvedValue("/data/people.csv");
  vi.mocked(previewCsv).mockResolvedValue({ fields: ["name", "note", "extra"], sample: [["Ada", "", "ignored value"]] });
  vi.mocked(startCsvImport).mockResolvedValue("operation-1");
  vi.mocked(pollCsvImport).mockResolvedValue({ id: "operation-1", state: "completed", resultId: null, elapsedMs: 4, fetchedRows: 1, affectedRows: 1, message: null });
  vi.mocked(stopCsvImport).mockResolvedValue(undefined);
  vi.mocked(releaseCsvImport).mockResolvedValue(undefined);
});

describe("CsvImportDialog", () => {
  it("validates mapped sample values before enabling confirmation", async () => {
    const column = { ...detail.columns[0], databaseType: "integer" };
    vi.mocked(previewCsv).mockResolvedValue({ fields: ["name"], sample: [["not an integer"]] });
    render(<CsvImportDialog profile={profile} object={object}
      detail={{ ...detail, columns: [column] }} onClose={vi.fn()} onImported={vi.fn()} />);
    await userEvent.click(screen.getByRole("button", { name: /choose csv/i }));
    expect(await screen.findByRole("alert")).toHaveTextContent("CSV record 2");
    expect(screen.getByRole("checkbox", { name: /i confirm importing these fields/i })).toBeDisabled();
  });

  it("previews the chosen file and displays a bounded sample and destination", async () => {
    const user = userEvent.setup();
    render(<CsvImportDialog profile={profile} password="secret" object={object} detail={detail} onClose={vi.fn()} onImported={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: /choose csv/i }));
    expect(await screen.findByText("/data/people.csv")).toBeTruthy();
    expect(screen.getByText("Ada")).toBeTruthy();
    expect(screen.getAllByText(/analytics\.public\.people/).length).toBeGreaterThan(0);
    expect(screen.getAllByText(/generated/i).length).toBeGreaterThan(0);
  });

  it("starts only after confirmation and submits explicit mappings including an empty NULL token", async () => {
    const user = userEvent.setup();
    render(<CsvImportDialog profile={profile} object={object} detail={detail} onClose={vi.fn()} onImported={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: /choose csv/i }));
    await screen.findByText("Ada");
    expect(startCsvImport).not.toHaveBeenCalled();
    await user.click(screen.getByRole("checkbox", { name: /first row has headers/i }));
    await user.click(screen.getByRole("checkbox", { name: /treat token as null/i }));
    fireEvent.change(screen.getByLabelText(/null token/i), { target: { value: "" } });
    await user.click(screen.getByRole("checkbox", { name: /i confirm importing these fields/i }));
    await user.click(screen.getByRole("button", { name: /start import/i }));
    expect(startCsvImport).toHaveBeenCalledWith(profile, null, object, "/data/people.csv", {
      hasHeader: false, nullToken: "",
    }, [
      { sourceIndex: 0, column: "name" },
      { sourceIndex: 1, column: "note" },
    ]);
    expect(await screen.findByText(/import completed/i)).toBeTruthy();
  });

  it("allows ignored columns, stops an active import, and stays open for terminal status", async () => {
    const user = userEvent.setup();
    vi.mocked(pollCsvImport).mockImplementation(() => new Promise(() => {}));
    const onClose = vi.fn();
    render(<CsvImportDialog profile={profile} object={object} detail={detail} onClose={onClose} onImported={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: /choose csv/i }));
    await screen.findByText("Ada");
    const mapping = screen.getByLabelText("Map extra");
    await user.selectOptions(mapping, "");
    await user.click(screen.getByRole("checkbox", { name: /i confirm importing these fields/i }));
    await user.click(screen.getByRole("button", { name: /start import/i }));
    expect(await screen.findByRole("button", { name: /stop import/i })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: /stop import/i }));
    expect(stopCsvImport).toHaveBeenCalledWith("operation-1");
    expect(onClose).not.toHaveBeenCalled();
  });

  it("renders failed and cancelled terminal outcomes", async () => {
    const user = userEvent.setup();
    vi.mocked(pollCsvImport).mockResolvedValue({ id: "operation-1", state: "failed", resultId: null, elapsedMs: 4, fetchedRows: 0, affectedRows: null, message: "constraint rejected row 3" });
    render(<CsvImportDialog profile={profile} object={object} detail={detail} onClose={vi.fn()} onImported={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: /choose csv/i }));
    await screen.findByText("Ada");
    await user.click(screen.getByRole("checkbox", { name: /i confirm importing these fields/i }));
    await user.click(screen.getByRole("button", { name: /start import/i }));
    expect(await screen.findByText(/import failed: constraint rejected row 3/i)).toBeTruthy();

    vi.mocked(pollCsvImport).mockResolvedValue({ id: "operation-1", state: "cancelled", resultId: null, elapsedMs: 4, fetchedRows: 0, affectedRows: null, message: null });
    cleanup();
    render(<CsvImportDialog profile={profile} object={object} detail={detail} onClose={vi.fn()} onImported={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: /choose csv/i }));
    await screen.findByText("Ada");
    await user.click(screen.getByRole("checkbox", { name: /i confirm importing these fields/i }));
    await user.click(screen.getByRole("button", { name: /start import/i }));
    expect(await screen.findByText(/import cancelled\. the transaction was rolled back/i)).toBeTruthy();
  });

  it("reports an unknown terminal outcome without claiming success", async () => {
    const user = userEvent.setup();
    vi.mocked(pollCsvImport).mockResolvedValue({ id: "operation-1", state: "unknown", resultId: null, elapsedMs: 4, fetchedRows: 0, affectedRows: null, message: "Commit acknowledgement lost" });
    const onImported = vi.fn();
    render(<CsvImportDialog profile={profile} object={object} detail={detail} onClose={vi.fn()} onImported={onImported} />);
    await user.click(screen.getByRole("button", { name: /choose csv/i }));
    await screen.findByText("Ada");
    await user.click(screen.getByRole("checkbox", { name: /i confirm importing these fields/i }));
    await user.click(screen.getByRole("button", { name: /start import/i }));
    expect(await screen.findByText(/outcome is uncertain/i)).toBeTruthy();
    expect(onImported).not.toHaveBeenCalled();
  });
});
