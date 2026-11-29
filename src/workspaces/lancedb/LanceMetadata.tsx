import { useEffect, useState, type FormEvent } from "react";
import {
  describeLanceDataset, type LanceDatasetDetails, type LanceFilter, type LanceFilterOp,
} from "../../api/lancedb";
import { extractApiError } from "../../api/errors";

export function useLanceMetadata(path: string, table: string) {
  const [state, setState] = useState<{
    path: string; table: string; details: LanceDatasetDetails | null; error: string | null;
  } | null>(null);
  useEffect(() => {
    if (!path || !table) return;
    let cancelled = false;
    const timer = setTimeout(() => {
      describeLanceDataset(path, table).then((details) => {
        if (!cancelled) setState({ path, table, details, error: null });
      }).catch((error: unknown) => {
        if (!cancelled) setState({ path, table, details: null, error: extractApiError(error, "Could not read the dataset schema.") });
      });
    }, 150);
    return () => { cancelled = true; clearTimeout(timer); };
  }, [path, table]);
  return state?.path === path && state.table === table ? state : null;
}

const operators: Record<LanceFilterOp, string> = {
  eq: "Equals", ne: "Does not equal", lt: "Less than", le: "At most",
  gt: "Greater than", ge: "At least", isNull: "Is NULL", isNotNull: "Is not NULL",
};

export function LanceMetadata({ details, filters, onChange }: {
  details: LanceDatasetDetails | null;
  filters: LanceFilter[];
  onChange(filters: LanceFilter[]): void;
}) {
  const [field, setField] = useState("");
  const [operator, setOperator] = useState<LanceFilterOp>("eq");
  const [value, setValue] = useState("");
  if (!details) return null;
  const scalarFields = details.fields.filter((field) => field.filterable);

  function add(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (scalarFields.some((column) => column.name === field)) {
      onChange([...filters, { field, operator, value }]);
      setValue("");
    }
  }

  return (
    <>
      <details className="catalog-details">
        <summary>Fields and indexes</summary>
        <ul>{details.fields.map((column) => (
          <li key={column.name}>{column.name} · {column.databaseType}</li>
        ))}</ul>
        {details.indexes.length > 0 && (
          <ul>{details.indexes.map((index) => (
            <li key={index.name}>{index.name} · {index.kind} · {index.columns.join(", ")}</li>
          ))}</ul>
        )}
      </details>
      {scalarFields.length > 0 && (
        <details className="catalog-details">
          <summary>Metadata filters{filters.length ? ` (${filters.length})` : ""}</summary>
          <form onSubmit={add}>
            <label>Field
              <select value={field} onChange={(event) => setField(event.target.value)}>
                <option value="">Choose a field</option>
                {scalarFields.map((field) => <option key={field.name}>{field.name}</option>)}
              </select>
            </label>
            <label>Operator
              <select value={operator} onChange={(event) => setOperator(event.target.value as LanceFilterOp)}>
                {(Object.keys(operators) as LanceFilterOp[]).map((operator) => (
                  <option key={operator} value={operator}>{operators[operator]}</option>
                ))}
              </select>
            </label>
            {!["isNull", "isNotNull"].includes(operator) && (
              <label>Value <input value={value} onChange={(event) => setValue(event.target.value)} /></label>
            )}
            <button disabled={!field}>Apply filter</button>
          </form>
          <ul>{filters.map((filter, index) => (
            <li key={index}>{filter.field} {operators[filter.operator]} {filter.value}
              <button onClick={() => onChange(filters.filter((_, position) => position !== index))}>
                Remove {filter.field} filter
              </button>
            </li>
          ))}</ul>
        </details>
      )}
    </>
  );
}
