import { useId, useState } from "react";
import type { RedisChange } from "../../api/redis";
import type { RedisKeyInfo } from "../../api/types";

interface Props {
  info: RedisKeyInfo;
  busy: boolean;
  submit(change: RedisChange, confirmation?: string): void;
}

export function RedisValueEditor({ info, busy, submit }: Props) {
  const { value } = info;
  const [text, setText] = useState(value.kind === "stringVal" ? value.value : "");
  const [target, setTarget] = useState("");
  const [score, setScore] = useState("");
  const [fields, setFields] = useState([{ name: "", value: "" }]);
  const optionsId = useId();
  const hasListIndex = /^\d+$/.test(target) && value.kind === "listVal" && Number(target) < value.items.length;
  let controls;

  const fieldInput = (label: string, options: string[] = []) => (
    <label>{label} <input value={target} list={options.length ? optionsId : undefined}
      onChange={(event) => setTarget(event.target.value)} />
      {options.length > 0 && <datalist id={optionsId}>
        {options.map((option) => <option key={option} value={option} />)}
      </datalist>}
    </label>
  );
  const textInput = <label>Value <textarea value={text} onChange={(event) => setText(event.target.value)} /></label>;

  switch (value.kind) {
    case "stringVal":
      controls = <>{textInput}<button onClick={() => submit({ kind: "setString", value: text })}>Save string</button></>;
      break;
    case "hashVal":
      controls = <>{fieldInput("Field", value.fields.map((field) => field.name))}{textInput}
        <button onClick={() => submit({ kind: "setHashField", field: target, value: text })}>Save field</button>
        <button disabled={!value.fields.some((field) => field.name === target)}
          onClick={() => submit({ kind: "deleteHashField", field: target }, `Delete hash field "${target}"?`)}>Delete field</button></>;
      break;
    case "listVal":
      controls = <><label>Index (from 0) <input type="number" min={0} value={target}
        onChange={(event) => setTarget(event.target.value)} /></label>{textInput}
        <button disabled={!hasListIndex} onClick={() => submit({ kind: "updateListItem", index: Number(target), value: text })}>Update item</button>
        <button onClick={() => submit({ kind: "appendListItem", value: text })}>Append item</button>
        <button disabled={!hasListIndex}
          onClick={() => submit({ kind: "deleteListItem", index: Number(target) }, `Delete list item at index ${target}?`)}>Delete item</button></>;
      break;
    case "setVal":
      controls = <>{fieldInput("Member", value.members)}
        <button onClick={() => submit({ kind: "addSetMember", member: target })}>Add member</button>
        <button disabled={!value.members.includes(target)}
          onClick={() => submit({ kind: "deleteSetMember", member: target }, `Remove member "${target}"?`)}>Remove member</button></>;
      break;
    case "zSetVal":
      controls = <>{fieldInput("Member", value.entries.map((entry) => entry.member))}
        <label>Score <input type="number" step="any" value={score} onChange={(event) => setScore(event.target.value)} /></label>
        <button disabled={!score || !Number.isFinite(Number(score))}
          onClick={() => submit({ kind: "setSortedMember", score: Number(score), member: target })}>Save score</button>
        <button disabled={!value.entries.some((entry) => entry.member === target)}
          onClick={() => submit({ kind: "deleteSortedMember", member: target }, `Remove member "${target}"?`)}>Remove member</button></>;
      break;
    case "streamVal":
      controls = <>
        {fields.map((field, index) => <div className="redis-stream-field" key={index}>
          <label>Field {index + 1} <input value={field.name} onChange={(event) => {
            setFields(fields.map((item, i) => i === index ? { ...item, name: event.target.value } : item));
          }} /></label>
          <label>Value {index + 1} <input value={field.value} onChange={(event) => {
            setFields(fields.map((item, i) => i === index ? { ...item, value: event.target.value } : item));
          }} /></label>
          {fields.length > 1 && <button onClick={() => setFields(fields.filter((_, i) => i !== index))}>Remove field</button>}
        </div>)}
        <button onClick={() => setFields([...fields, { name: "", value: "" }])}>Add field</button>
        <button onClick={() => submit({ kind: "appendStream", fields })}>Append entry</button>
        {fieldInput("Entry ID", value.entries.map((entry) => entry.id))}
        <button disabled={!target}
          onClick={() => submit({ kind: "deleteStream", id: target }, `Delete stream entry ${target}?`)}>Delete entry</button>
      </>;
      break;
    default:
      return null;
  }
  return <fieldset className="redis-key-controls" disabled={busy}><legend>Edit {info.keyType === "zSet" ? "sorted set" : info.keyType}</legend>
    {controls}
  </fieldset>;
}
