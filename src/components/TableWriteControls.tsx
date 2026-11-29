import { useState } from "react";
import type { ObjectDetail, ObjectRef } from "../api/catalog";
import type { ConnectionProfile, ResultSet } from "../api/types";
import { CsvImportDialog } from "./CsvImportDialog";
import { RowEditPanel, type RowChange } from "./RowEditPanel";

export interface TableEditContext {
  apply: (object: ObjectRef, changes: RowChange[]) => Promise<number>;
  phase: string;
  enabled: boolean;
}

interface Props {
  profile: ConnectionProfile;
  object: ObjectRef;
  detail: ObjectDetail;
  password?: string;
  result: ResultSet | null;
  edits?: TableEditContext;
  refresh(): void;
}

export function TableWriteControls({ profile, object, detail, password, result, edits, refresh }: Props) {
  const [editOpen, setEditOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  if (object.kind !== "table" || !detail.editable) return null;
  return <div className="table-write-controls">
    {edits && <button disabled={!edits.enabled} onClick={() => setEditOpen(!editOpen)}>
      {editOpen ? "Hide row changes" : "Edit rows"}
    </button>}
    {detail.columns.some((column) => column.writable) && <button onClick={() => setImportOpen(true)}>Import CSV</button>}
    {edits && <div hidden={!editOpen}><RowEditPanel detail={detail} result={result}
      apply={(changes) => edits.apply(object, changes)} onApplied={refresh} /></div>}
    {importOpen && <CsvImportDialog profile={profile} object={object} detail={detail} password={password}
      onClose={() => setImportOpen(false)} onImported={refresh} />}
  </div>;
}
