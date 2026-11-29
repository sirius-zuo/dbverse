import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import type { ConnectionProfile } from "../api/types";
import type { CompletionTable } from "./SqlEditor";

export function useSqlCompletion(profile: ConnectionProfile, password?: string): CompletionTable[] {
  const [tables, setTables] = useState<CompletionTable[]>([]);
  useEffect(() => {
    let cancelled = false;
    setTables([]);
    invoke<CompletionTable[]>("catalog_completions", { profile, password: password ?? null })
      .then((rows) => { if (!cancelled) setTables(rows); })
      .catch(() => {});
    return () => { cancelled = true; };
  }, [profile, password]);
  return tables;
}
