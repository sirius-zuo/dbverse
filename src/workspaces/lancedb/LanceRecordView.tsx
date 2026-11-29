import { useState } from "react";
import type { ComponentProps } from "react";
import { ResultGrid } from "../../components/ResultGrid";
import type { ResultValue } from "../../api/types";

function content(value: ResultValue): string {
  switch (value.type) {
    case "null": return "NULL";
    case "json": return JSON.stringify(value.value, null, 2);
    case "vector": return `[${value.value.join(", ")}]`;
    case "binary": return value.value.map((byte) => byte.toString(16).padStart(2, "0")).join(" ");
    default: return String(value.value);
  }
}

export function LanceRecordView({ result, exportData }: Pick<ComponentProps<typeof ResultGrid>, "result" | "exportData">) {
  const [inspection, setInspection] = useState<{ result: typeof result; row: ResultValue[] } | null>(null);
  const record = inspection?.result === result ? inspection?.row : null;

  return (
    <>
      <ResultGrid result={result} exportData={exportData} rowActionLabel="Record"
        renderRowActions={(row) => <button onClick={() => setInspection({ result, row })}>Inspect record</button>} />
      {result && record && (
        <section className="table-preview" aria-label="Record inspector">
          <div className="table-preview-toolbar">
            <strong>Record inspector</strong>
            <button onClick={() => setInspection(null)}>Close inspector</button>
          </div>
          <dl>
            {result.columns.map((column, index) => (
              <div key={index}>
                <dt>{column.name}</dt>
                <dd><pre>{record[index] ? content(record[index]) : ""}</pre></dd>
              </div>
            ))}
          </dl>
        </section>
      )}
    </>
  );
}
