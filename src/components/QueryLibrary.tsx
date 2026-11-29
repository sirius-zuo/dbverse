import { useEffect, useState, type FormEvent } from "react";
import { extractApiError } from "../api/errors";
import { deleteNamedQuery, readQueryLibrary, saveNamedQuery, subscribeToQueryHistory, type QueryLibraryResult, type SavedQuery } from "../api/queryLibrary";

interface Props {
  profileId: string;
  draft: string;
  onOpen(text: string): void;
}

export function QueryLibrary({ profileId, draft, onOpen }: Props) {
  const [expanded, setExpanded] = useState(false);
  const [search, setSearch] = useState("");
  const [version, setVersion] = useState(0);
  const [entries, setEntries] = useState<QueryLibraryResult | null>(null);
  const [selected, setSelected] = useState<SavedQuery | null>(null);
  const [name, setName] = useState("");
  const [message, setMessage] = useState<string | null>(null);

  useEffect(() => subscribeToQueryHistory(profileId, () => setVersion((value) => value + 1)), [profileId]);

  useEffect(() => {
    if (!expanded) return;
    let cancelled = false;
    const timer = setTimeout(() => {
      readQueryLibrary(profileId, search).then((data) => {
        if (!cancelled) setEntries(data);
      }).catch((error: unknown) => {
        if (!cancelled) setMessage(extractApiError(error, "Could not read query history."));
      });
    }, 150);
    return () => { cancelled = true; clearTimeout(timer); };
  }, [expanded, profileId, search, version]);

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setMessage(null);
    const query = { id: selected?.id ?? crypto.randomUUID(), name, text: draft };
    try {
      await saveNamedQuery(profileId, query);
      setSelected(query);
      setVersion((value) => value + 1);
    } catch (error) {
      setMessage(extractApiError(error, "Could not save the query."));
    }
  }

  async function deleteSelected() {
    if (!selected) return;
    setMessage(null);
    try {
      await deleteNamedQuery(profileId, selected.id);
      setSelected(null);
      setName("");
      setVersion((value) => value + 1);
    } catch (error) {
      setMessage(extractApiError(error, "Could not delete the saved query."));
    }
  }

  return (
    <details className="query-library" onToggle={(event) => setExpanded(event.currentTarget.open)}>
      <summary>History and saved queries</summary>
      {expanded && (
        <>
          <label>Search queries <input type="search" value={search} onChange={(event) => setSearch(event.target.value)} /></label>
          <form onSubmit={save}>
            <label>Query name <input required value={name} onChange={(event) => setName(event.target.value)} /></label>
            <button disabled={!draft.trim()}>{selected ? "Update saved query" : "Save query"}</button>
            {selected && <button type="button" onClick={() => { setSelected(null); setName(""); }}>Save as new</button>}
            {selected && <button type="button" onClick={() => void deleteSelected()}>Delete saved query</button>}
          </form>
          {message && <p role="alert">{message}</p>}
          {entries && (
            <>
              <h3>Saved queries</h3>
              {entries.saved.length === 0 && <p>No saved queries</p>}
              <ul>{entries.saved.map((query) => (
                <li key={query.id}>
                  <button type="button" onClick={() => {
                    setSelected(query);
                    setName(query.name);
                    onOpen(query.text);
                  }}>{query.name}</button>
                </li>
              ))}</ul>
              <h3>History</h3>
              {entries.history.length === 0 && <p>No matching queries</p>}
              <ul>{entries.history.map((entry) => (
                <li key={entry.id}>
                  <button type="button" title={entry.text} onClick={() => {
                    setSelected(null);
                    setName("");
                    onOpen(entry.text);
                  }}>{entry.text.slice(0, 100)}</button>
                  <span>{entry.succeeded ? "Completed" : "Failed"} · {entry.ranAt}</span>
                </li>
              ))}</ul>
            </>
          )}
        </>
      )}
    </details>
  );
}
