import type { BrowseSpec, ForeignKey, ObjectDetail } from "../api/catalog";
import type { ResultColumn, ResultValue } from "../api/types";

export function CatalogDetails({ detail }: { detail: ObjectDetail | null }) {
  if (!detail) return null;
  return (
    <div className="catalog-details">
      {detail.ddl && <details><summary>Definition</summary><pre>{detail.ddl}</pre></details>}
      {detail.columns.length > 0 && (
        <details>
          <summary>Columns and keys</summary>
          <ul>
            {detail.columns.map((column) => (
              <li key={column.name}>
                {column.name} · {column.databaseType}
                {column.primaryKeyPosition !== null && " · Primary key"}
                {!column.nullable && " · Required"}
              </li>
            ))}
          </ul>
        </details>
      )}
      {detail.indexes.map((index) => (
        <details key={index.name}><summary>{index.name} (index)</summary><pre>{index.ddl}</pre></details>
      ))}
      {detail.triggers.map((trigger) => (
        <details key={trigger.name}><summary>{trigger.name} (trigger)</summary><pre>{trigger.ddl}</pre></details>
      ))}
      {detail.foreignKeys.length > 0 && (
        <details>
          <summary>Foreign keys</summary>
          <ul>
            {detail.foreignKeys.map((key) => (
              <li key={key.name}>
                {key.name} · ({key.columns.join(", ")}) → {key.target.schema && `${key.target.schema}.`}
                {key.target.name} ({key.targetColumns.join(", ")})
              </li>
            ))}
          </ul>
        </details>
      )}
    </div>
  );
}

export function RelatedRowActions({
  columns, row, keys, onOpen,
}: {
  columns: ResultColumn[];
  row: ResultValue[];
  keys: ForeignKey[];
  onOpen(spec: BrowseSpec): void;
}) {
  return keys.map((key) => {
    const values = key.columns.map((name) => row[columns.findIndex((column) => column.name === name)]);
    if (values.some((value) => !value || value.type === "null" || value.type === "unsupported" || value.type === "undecodable")) {
      return null;
    }
    const filters = key.targetColumns.map((column, index) => ({ column, value: values[index] }));
    return (
      <button type="button" key={key.name}
        title={key.name}
        onClick={() => onOpen({ object: key.target, sort: [], filters })}>
        Open {key.target.name}
      </button>
    );
  });
}
