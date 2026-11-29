import { useCallback, useEffect, useRef, useState } from "react";
import { releaseCapture } from "../api/transfer";

export function useResultCapture() {
  const latest = useRef<string | null>(null);
  const retained = useRef<string | null>(null);
  const [owner, setOwner] = useState<string | null>(null);

  useEffect(() => () => {
    latest.current = null;
    if (retained.current) void releaseCapture(retained.current).catch(() => {});
    retained.current = null;
  }, []);

  const executeCaptured = useCallback(async <T,>(execute: (owner: string) => Promise<T>): Promise<T | null> => {
    const id = crypto.randomUUID();
    latest.current = id;
    try {
      const result = await execute(id);
      if (latest.current !== id) {
        void releaseCapture(id).catch(() => {});
        return null;
      }
      if (retained.current) void releaseCapture(retained.current).catch(() => {});
      retained.current = id;
      setOwner(id);
      return result;
    } catch (error) {
      void releaseCapture(id).catch(() => {});
      if (latest.current === id) throw error;
      return null;
    }
  }, []);

  return { owner, executeCaptured };
}
