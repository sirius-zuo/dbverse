import { useState } from "react";
import type { ObjectDetail } from "../api/catalog";
import type { ResultSet, ResultValue } from "../api/types";

export type RowChange =
  | { kind: "insert"; values: Record<string, string | null> }
  | { kind: "update"; original: Record<string, ResultValue>; values: Record<string, string | null> }
  | { kind: "delete"; original: Record<string, ResultValue> };

export interface RowEditPanelProps {
  detail: ObjectDetail;
  result: ResultSet | null;
  apply(changes: RowChange[]): Promise<number>;
  onApplied(): void;
}

function displayValue(value: ResultValue | undefined): string {
  if (!value || value.type === "null") return "";
  if (value.type === "binary") return `\\x${value.value.map((byte) => byte.toString(16).padStart(2, "0")).join("")}`;
  return typeof value.value === "string" ? value.value : JSON.stringify(value.value);
}

function rowSnapshot(result: ResultSet, rowIndex: number): Record<string, ResultValue> {
  const row = result.rows[rowIndex];
  return Object.fromEntries(result.columns.map((column, index) => [column.name, row[index] ?? { type: "null" }]));
}

export function RowEditPanel({ detail, result, apply, onApplied }: RowEditPanelProps) {
  const writableColumns = detail.columns.filter((column) => column.writable === true);
  const canInsert = detail.editable === true;
  const identities = detail.identityColumns ?? [];
  const resultColumnNames = new Set(result?.columns.map((column) => column.name) ?? []);
  const canModifyRows = detail.editable === true && identities.length > 0 && identities.every((name) => resultColumnNames.has(name));
  const selectableRows = result?.rows ?? [];
  const [selectedRow, setSelectedRow] = useState(0);
  const [updateValues, setUpdateValues] = useState<Record<string, string | null>>({});
  const [insertValues, setInsertValues] = useState<Record<string, string | null>>({});
  const [insertDefaults, setInsertDefaults] = useState<Record<string, boolean>>({});
  const [pending, setPending] = useState<RowChange[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [applying, setApplying] = useState(false);
  const [visibleResult, setVisibleResult] = useState(result);
  if (visibleResult !== result) {
    setVisibleResult(result);
    setSelectedRow(0);
    setUpdateValues({});
  }
  const selectedIndex = Math.min(selectedRow, Math.max(0, selectableRows.length - 1));
  const hasSelectedRow = Boolean(result && result.rows[selectedIndex]);

  function stageUpdate() {
    if (!result || !hasSelectedRow) return;
    const original = rowSnapshot(result, selectedIndex);
    const values = Object.fromEntries(Object.entries(updateValues).filter(([name, value]) => {
      const previous = original[name];
      return writableColumns.some((column) => column.name === name)
        && value !== (previous?.type === "null" ? null : displayValue(previous));
    }));
    if (Object.keys(values).length === 0) return;
    setPending((changes) => [...changes, { kind: "update", original, values }]);
    setUpdateValues({});
    setError(null);
  }

  function stageInsert() {
    if (!canInsert) return;
    const values: Record<string, string | null> = {};
    for (const column of writableColumns) {
      if (insertDefaults[column.name]) continue;
      const value = insertValues[column.name];
      if (value !== undefined) values[column.name] = value;
    }
    setPending((changes) => [...changes, { kind: "insert", values }]);
    setInsertValues({});
    setInsertDefaults({});
    setError(null);
  }

  async function applyPending() {
    if (!pending.length || applying) return;
    setApplying(true);
    setError(null);
    try {
      await apply(pending);
      setPending([]);
      setUpdateValues({});
      setInsertValues({});
      setInsertDefaults({});
      onApplied();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not apply row changes. Review the pending changes and try again.");
    } finally {
      setApplying(false);
    }
  }

  return (
    <section className="row-edit-panel" aria-label="Row changes">
      <h3>Row changes</h3>
      {!detail.editable && <p>Editing is unavailable for this object.</p>}
      {detail.editable && canModifyRows && (
        <fieldset disabled={applying}>
          <legend>Update or delete a preview row</legend>
          {selectableRows.length === 0 ? <p>Run a query with rows to stage an update or delete.</p> : <>
            <label>
              Preview row
              <select aria-label="Preview row" value={selectedIndex} onChange={(event) => {
                const index = Number(event.target.value);
                setSelectedRow(index);
                setUpdateValues({});
              }}>
                {selectableRows.map((_, index) => <option key={index} value={index}>Row {index + 1}</option>)}
              </select>
            </label>
            <div className="row-edit-fields">
              {writableColumns.map((column) => {
                const original = rowSnapshot(result!, selectedIndex)[column.name];
                const value = Object.prototype.hasOwnProperty.call(updateValues, column.name) ? updateValues[column.name] ?? "" : displayValue(original);
                return <label key={column.name}>
                  Updated {column.name}
                  <input value={value} onChange={(event) => setUpdateValues((fields) => ({ ...fields, [column.name]: event.target.value }))} />
                  {column.nullable && <button type="button" onClick={() => setUpdateValues((fields) => ({ ...fields, [column.name]: null }))}>Set {column.name} to NULL</button>}
                </label>;
              })}
            </div>
            <button type="button" onClick={stageUpdate} disabled={Object.keys(updateValues).length === 0}>Stage update</button>
            <button type="button" onClick={() => {
              if (result && hasSelectedRow) setPending((changes) => [...changes, { kind: "delete", original: rowSnapshot(result, selectedIndex) }]);
              setError(null);
            }}>Stage delete for row {selectedIndex + 1}</button>
          </>}
        </fieldset>
      )}
      {canInsert && <fieldset disabled={applying}>
        <legend>Insert a row</legend>
        <div className="row-edit-fields">
          {writableColumns.map((column) => <label key={column.name}>
            New {column.name}
            <input value={insertValues[column.name] ?? ""} disabled={insertDefaults[column.name]} onChange={(event) => setInsertValues((fields) => ({ ...fields, [column.name]: event.target.value }))} />
            <button type="button" aria-label={`Use database default for ${column.name}`} onClick={() => setInsertDefaults((fields) => ({ ...fields, [column.name]: !fields[column.name] }))}>
              {insertDefaults[column.name] ? `Set ${column.name} explicitly` : `Use database default for ${column.name}`}
            </button>
            {column.nullable && <button type="button" onClick={() => setInsertValues((fields) => ({ ...fields, [column.name]: null }))}>Set {column.name} to NULL</button>}
          </label>)}
        </div>
        <button type="button" onClick={stageInsert}>Stage insert</button>
      </fieldset>}
      <section aria-label="Pending changes">
        <h4>Pending changes</h4>
        {pending.length === 0 ? <p>No pending changes.</p> : <>
          <p>{pending.length} pending {pending.length === 1 ? "change" : "changes"}</p>
          <ol>{pending.map((change, index) => {
            const values = change.kind === "delete" ? [] : Object.entries(change.values).map(([name, value]) => `${name}: ${value === null ? "NULL" : JSON.stringify(value)}`);
            return <li key={index}>{change.kind}{values.length > 0 && ` — ${values.join(", ")}`}</li>;
          })}</ol>
          <button type="button" disabled={applying} onClick={() => { setPending([]); setError(null); }}>Discard pending changes</button>
          <button type="button" onClick={() => void applyPending()} disabled={applying}>{applying ? "Applying…" : "Apply changes"}</button>
        </>}
        {error && <p role="alert">{error}</p>}
      </section>
    </section>
  );
}
