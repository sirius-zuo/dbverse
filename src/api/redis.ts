import { invoke } from "@tauri-apps/api/core";
import type { ConnectionProfile, RedisResponse, RedisScanResult, RedisKeyInfo, RedisKeyType } from "./types";

export type RedisChange =
  | { kind: "setString" | "appendListItem"; value: string }
  | { kind: "setHashField"; field: string; value: string }
  | { kind: "deleteHashField"; field: string }
  | { kind: "updateListItem"; index: number; value: string }
  | { kind: "deleteListItem"; index: number }
  | { kind: "addSetMember" | "deleteSetMember" | "deleteSortedMember"; member: string }
  | { kind: "setSortedMember"; member: string; score: number }
  | { kind: "appendStream"; fields: { name: string; value: string }[] }
  | { kind: "deleteStream"; id: string };

export type RedisEdit =
  | { kind: "change"; change: RedisChange }
  | { kind: "setExpiry"; seconds: number }
  | { kind: "removeExpiry" };

export function redisExecuteCommand(
  profile: ConnectionProfile,
  password: string | null,
  command: string,
): Promise<RedisResponse> {
  return invoke("redis_execute_command", { profile, password, command });
}

export function redisScanKeys(
  profile: ConnectionProfile,
  password: string | null,
  pattern: string,
  cursor: number,
  count: number,
  keyType: RedisKeyType | null = null,
): Promise<RedisScanResult> {
  return invoke("redis_scan_keys", { profile, password, pattern, cursor, count, keyType });
}

export function redisGetKey(
  profile: ConnectionProfile,
  password: string | null,
  key: string,
): Promise<RedisKeyInfo> {
  return invoke("redis_get_key", { profile, password, key });
}

export function redisEditKey(
  profile: ConnectionProfile,
  password: string | null,
  key: string,
  expected: RedisKeyType,
  edit: RedisEdit,
): Promise<{ info: RedisKeyInfo | null; outcome: string; refreshError: string | null }> {
  return invoke("redis_edit_key", { profile, password, key, expected, edit });
}
