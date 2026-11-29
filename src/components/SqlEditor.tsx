import { Compartment, EditorState, type SelectionRange } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { autocompletion, completionKeymap } from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { MariaSQL, MSSQL, MySQL, PostgreSQL, SQLite, sql, type SQLNamespace } from "@codemirror/lang-sql";
import { forwardRef, useImperativeHandle, useLayoutEffect, useRef, useState } from "react";

const dialects = { sqlite: SQLite, postgresql: PostgreSQL, mysql: MySQL, mariadb: MariaSQL, sqlserver: MSSQL };
export type SqlDialect = keyof typeof dialects;
export interface CompletionTable {
  schema: string | null;
  name: string;
  columns: string[];
}

export function buildCompletionSchema(tables: CompletionTable[]): SQLNamespace {
  const namespaces = new Map<string, Record<string, string[]>>();
  const unqualified: Record<string, string[]> = Object.create(null);
  for (const table of tables) {
    if (!table.schema) {
      unqualified[table.name] = table.columns;
      continue;
    }
    let namespace = namespaces.get(table.schema);
    if (!namespace) {
      namespace = Object.create(null) as Record<string, string[]>;
      namespaces.set(table.schema, namespace);
    }
    namespace[table.name] = table.columns;
  }
  return { ...unqualified, ...Object.fromEntries(namespaces) };
}

export function resolveSql(doc: string, selection: Pick<SelectionRange, "from" | "to">, dialect: SqlDialect): string | null {
  if (selection.from !== selection.to) return doc.slice(selection.from, selection.to).trim() || null;
  const parsed = dialects[dialect].language.parser.parse(doc);
  let incomplete = false;
  parsed.iterate({ enter(node) {
    if (node.type.isError) incomplete = true;
    if (node.name === "String") {
      const token = doc.slice(node.from, node.to);
      const delimiter = token.match(/^\$(?:[A-Za-z_][\w]*)?\$/)?.[0];
      if (dialect === "postgresql" && delimiter && (token.length < 2 * delimiter.length || !token.endsWith(delimiter))) {
        incomplete = true;
      }
    }
  }});
  if (incomplete) return null;

  const statements = parsed.topNode.getChildren("Statement");
  const statement = statements.find((range) => range.from <= selection.from && selection.from <= range.to)
    ?? (statements.length === 1 ? statements[0] : undefined);
  if (!statement) return null;

  if (dialect === "sqlite" && statements.some((range) =>
    /^create\s+(?:(?:temp|temporary)\s+)?trigger\b/i.test(doc.slice(range.from, range.to)))) {
    return null;
  }
  return doc.slice(statement.from, statement.to).trim() || null;
}

export interface SqlEditorHandle {
  run(): void;
  currentStatement(): string | null;
}

interface Props {
  text: string;
  onChange(text: string): void;
  onRun(text: string): void;
  dialect: SqlDialect;
  completion?: CompletionTable[];
  defaultSchema?: string;
}

const noCompletions: CompletionTable[] = [];

export const SqlEditor = forwardRef<SqlEditorHandle, Props>(function SqlEditor(
  { text, onChange, onRun, dialect, completion = noCompletions, defaultSchema },
  ref,
) {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const language = useRef(new Compartment());
  const inputs = useRef({ text, onChange, onRun, dialect });
  inputs.current = { text, onChange, onRun, dialect };
  const [error, setError] = useState(false);

  function currentStatement() {
    const editor = view.current;
    if (!editor) return null;
    return resolveSql(editor.state.doc.toString(), editor.state.selection.main, inputs.current.dialect);
  }

  function run() {
    const statement = currentStatement();
    setError(!statement);
    if (statement) inputs.current.onRun(statement);
  }

  useImperativeHandle(ref, () => ({ run, currentStatement }));
  useLayoutEffect(() => {
    const editor = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: inputs.current.text,
        extensions: [
          language.current.of([]),
          EditorView.contentAttributes.of({ "aria-label": "SQL editor", "aria-multiline": "true" }),
          history(),
          autocompletion(),
          keymap.of([{ key: "Mod-Enter", run: () => { run(); return true; } },
            ...completionKeymap, ...defaultKeymap, ...historyKeymap]),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) {
              inputs.current.onChange(update.state.doc.toString());
              setError(false);
            }
          }),
        ],
      }),
    });
    view.current = editor;
    return () => { view.current = null; editor.destroy(); };
  }, []);

  useLayoutEffect(() => {
    view.current?.dispatch({ effects: language.current.reconfigure(sql({
      dialect: dialects[dialect],
      schema: buildCompletionSchema(completion),
      defaultSchema: defaultSchema ?? (dialect === "postgresql" ? "public" : undefined),
    })) });
  }, [dialect, completion, defaultSchema]);

  useLayoutEffect(() => {
    const editor = view.current;
    if (editor && editor.state.doc.toString() !== text) {
      editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: text },
        selection: { anchor: text.length } });
    }
  }, [text]);

  return (
    <>
      <div ref={host} className="query-editor sql-editor" />
      {error && <p className="error-banner" role="alert">Select the SQL statement to run.</p>}
    </>
  );
});
