import { ExportControls } from "./ExportControls";
import type { ExportSource } from "../api/transfer";
import { useEffect, useState, type ReactNode } from "react";
import type { ResultValue, ResultSet } from "../api/types";

interface ResultGridProps {
  result: ResultSet | null;
  exportData?: { source: ExportSource; start: number; complete: boolean };
  renderRowActions?(row: ResultValue[]): ReactNode;
  rowActionLabel?: string;
}

function renderValue(value: ResultValue): string {
  if (value.type === "null") return "NULL";
  if (value.type === "unsupported") return `Unsupported type: ${value.value}`;
  if (value.type === "undecodable") return `Could not decode: ${value.value}`;
  if (value.type === "json") return JSON.stringify(value.value);
  if (value.type === "binary") return `<${value.value.length} bytes>`;
  if (value.type === "vector")
    return `[${value.value.slice(0, 4).join(", ")}${
      value.value.length > 4 ? ", ..." : ""
    }]`;
  return String(value.value);
}

function clipboardValue(value: ResultValue): string {
  if (value.type === "vector") return JSON.stringify(value.value);
  if (value.type === "binary") {
    let bytes = "";
    for (let index = 0; index < value.value.length; index += 8192) {
      bytes += String.fromCharCode(...value.value.slice(index, index + 8192));
    }
    return btoa(bytes);
  }
  return renderValue(value);
}

interface Cell { row: number; col: number }
interface Selection { from: Cell; to: Cell }

function bounds(selection: Selection) {
  return {
    rowStart: Math.min(selection.from.row, selection.to.row),
    rowEnd: Math.max(selection.from.row, selection.to.row),
    colStart: Math.min(selection.from.col, selection.to.col),
    colEnd: Math.max(selection.from.col, selection.to.col),
  };
}

function copySelection(result: ResultSet, selection: Selection): string {
  const { rowStart, rowEnd, colStart, colEnd } = bounds(selection);
  const field = (value: string) => /[\t\r\n"]/.test(value) ? `"${value.replace(/"/g, '""')}"` : value;
  const rows = [
    result.columns.slice(colStart, colEnd + 1).map((column) => column.name),
    ...result.rows.slice(rowStart, rowEnd + 1).map((row) => row.slice(colStart, colEnd + 1).map(clipboardValue)),
  ];
  return rows.map((row) => row.map(field).join("\t")).join("\n");
}

export function ResultGrid({ result, exportData, renderRowActions, rowActionLabel = "Related rows" }: ResultGridProps) {
  const [contextMenu, setContextMenu] = useState<{ x: number; y: number; value: ResultValue } | null>(null);
  const [highlighted, setHighlighted] = useState<Selection | null>(null);
  const [copyError, setCopyError] = useState(false);
  useEffect(() => { setHighlighted(null); setContextMenu(null); setCopyError(false); }, [result]);

  function copy(text: string) {
    void navigator.clipboard.writeText(text).then(() => setCopyError(false), () => setCopyError(true));
  }

  // Close context menu on click outside
  useEffect(() => {
    function handleClick() {
      setContextMenu(null);
    }
    if (contextMenu) {
      document.addEventListener("click", handleClick, { once: true });
      return () => document.removeEventListener("click", handleClick);
    }
  }, [contextMenu]);

  // Highlight on left click
  function handleCellClick(e: React.MouseEvent, rowIndex: number, columnIndex: number) {
    e.stopPropagation();
    const point = { row: rowIndex, col: columnIndex };
    setHighlighted((previous) => ({ from: e.shiftKey && previous ? previous.from : point, to: point }));
  }

  function handleCellContextMenu(
    e: React.MouseEvent,
    rowIndex: number,
    columnIndex: number,
    value: ResultValue
  ) {
    e.preventDefault();
    const point = { row: rowIndex, col: columnIndex };
    setHighlighted({ from: point, to: point });
    setContextMenu({ x: e.clientX, y: e.clientY, value });
  }

  function handleCopy(e: React.MouseEvent) {
    e.stopPropagation();
    if (contextMenu?.value) {
      copy(clipboardValue(contextMenu.value));
    }
    setContextMenu(null);
  }

  if (!result) {
    return <div className="result-empty">No results yet.</div>;
  }

  const range = highlighted ? bounds(highlighted) : null;
  return (
    <div className="result-surface">
      <div className="result-toolbar">
        <button disabled={!highlighted} onClick={() => highlighted && copy(copySelection(result, highlighted))}>
          Copy selection
        </button>
        {exportData && <ExportControls source={exportData.source} complete={exportData.complete}
          start={exportData.start} length={result.rows.length} headers={result.columns.map((column) => column.name)} />}
        {copyError && <span role="alert">Could not copy the selection.</span>}
      </div>
      <div className="result-grid" role="table" onClick={() => setHighlighted(null)}>
      <div className="result-row result-header" role="row">
        <div className="result-cell result-row-number" role="columnheader">Row</div>
        {result.columns.map((column, index) => (
          <div key={index} className="result-cell" role="columnheader">
            {column.name}
            <small>{column.databaseType ?? column.valueType}</small>
          </div>
        ))}
        {renderRowActions && <div className="result-cell" role="columnheader">{rowActionLabel}</div>}
      </div>
      {result.rows.map((row, rowIndex) => (
        <div key={rowIndex} className="result-row" role="row">
          <div className="result-cell result-row-number" role="cell">
            <button aria-label={`Select row ${rowIndex + 1}`} onClick={(event) => {
              event.stopPropagation();
              const start = { row: rowIndex, col: 0 };
              setHighlighted((previous) => ({
                from: { row: event.shiftKey && previous ? previous.from.row : start.row, col: 0 },
                to: { row: rowIndex, col: result.columns.length - 1 },
              }));
            }}>{rowIndex + 1}</button>
          </div>
          {row.map((value, columnIndex) => (
            <div
              key={columnIndex}
              className={`result-cell ${
                range && rowIndex >= range.rowStart && rowIndex <= range.rowEnd &&
                columnIndex >= range.colStart && columnIndex <= range.colEnd
                  ? "result-cell-highlight"
                  : ""
              }`}
              role="cell"
              onClick={(e) => handleCellClick(e, rowIndex, columnIndex)}
              onContextMenu={(e) => {
                e.stopPropagation();
                handleCellContextMenu(e, rowIndex, columnIndex, value);
              }}
            >
              {renderValue(value)}
            </div>
          ))}
          {renderRowActions && <div className="result-cell" role="cell">{renderRowActions(row)}</div>}
        </div>
      ))}
      {contextMenu && (
        <div
          className="result-context-menu"
          style={{
            position: "fixed",
            left: contextMenu.x,
            top: contextMenu.y,
            zIndex: 1000,
          }}
        >
          <button className="result-context-menu-item" onClick={handleCopy}>
            Copy
          </button>
        </div>
      )}
      </div>
    </div>
  );
}
