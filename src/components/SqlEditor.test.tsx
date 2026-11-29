import "@testing-library/jest-dom";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { EditorView } from "@codemirror/view";
import { expect, it, vi } from "vitest";
import { buildCompletionSchema, resolveSql, SqlEditor } from "./SqlEditor";

it("runs an explicit selection or resolves the current statement across comments and quoted semicolons", () => {
  const doc = "select 'first;literal'; -- comment ;\nselect $tag$pg;literal$tag$;\nselect 3;";
  expect(resolveSql(doc, { from: doc.indexOf("select 3"), to: doc.length }, "postgresql")).toBe("select 3;");
  const second = doc.indexOf("pg;literal");
  expect(resolveSql(doc, { from: second, to: second }, "postgresql")).toBe("select $tag$pg;literal$tag$;");
  const incomplete = "select $tag$incomplete;";
  expect(resolveSql(incomplete, { from: incomplete.length, to: incomplete.length }, "postgresql")).toBeNull();
});

it("builds completion from the supplied visible catalog", () => {
  expect(buildCompletionSchema([
    { schema: "analytics", name: "events", columns: ["created_at"] },
    { schema: "public", name: "accounts", columns: ["id"] },
  ])).toEqual({ analytics: { events: ["created_at"] }, public: { accounts: ["id"] } });
});

it("sends selection and current statement through the same execution callback", () => {
  const onRun = vi.fn();
  const doc = "select 1;\nupdate fixture set value = 2;";
  render(<SqlEditor text={doc} onChange={vi.fn()} onRun={onRun} dialect="sqlite" />);
  const editor = screen.getByRole("textbox", { name: "SQL editor" });
  const view = EditorView.findFromDOM(editor)!;
  act(() => view.dispatch({ selection: { anchor: 0, head: 9 } }));
  fireEvent.keyDown(editor, { key: "Enter", ctrlKey: true });
  act(() => view.dispatch({ selection: { anchor: doc.length } }));
  fireEvent.keyDown(editor, { key: "Enter", ctrlKey: true });
  expect(onRun.mock.calls).toEqual([["select 1;"], ["update fixture set value = 2;"]]);
});
