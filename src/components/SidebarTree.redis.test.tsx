import { describe, it, expect, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { redisScanKeys } from "../api/redis";
import { parseRedisKeys, SidebarTree } from "./SidebarTree";
import type { ConnectionProfile, RedisScanResult } from "../api/types";
import type { NamespaceNode } from "./SidebarTree";

vi.mock("../api/redis", () => ({ redisScanKeys: vi.fn() }));

describe("parseRedisKeys", () => {
  it("flat key with no separator becomes single leaf", () => {
    const root = parseRedisKeys(["mykey"], ":");
    expect(root.children.size).toBe(1);
    expect(root.children.get("mykey")?.fullKey).toBe("mykey");
  });

  it("groups keys sharing a namespace prefix", () => {
    const root = parseRedisKeys(["user:1:name", "user:1:email", "user:2:name"], ":");
    expect(root.children.size).toBe(1);
    const user = root.children.get("user")!;
    expect(user.fullKey).toBeNull();
    expect(user.children.size).toBe(2);
    expect(user.children.get("1")?.children.get("name")?.fullKey).toBe("user:1:name");
  });

  it("respects custom separator", () => {
    const root = parseRedisKeys(["cache/sessions", "cache/tokens"], "/");
    expect(root.children.get("cache")?.children.size).toBe(2);
  });

  it("empty keys array returns empty root", () => {
    const root = parseRedisKeys([], ":");
    expect(root.children.size).toBe(0);
  });
});

it("continues an empty scan page and ignores stale results after either filter changes", async () => {
  const profile: ConnectionProfile = {
    id: "redis", displayName: "Redis", kind: "redis",
    config: { kind: "redis", host: "localhost", port: 6379, username: null, db: 0, keySeparator: ":" },
    secretRefs: [], lastUsedAt: null,
  };
  const scan = vi.mocked(redisScanKeys);
  let resolveOld!: (value: RedisScanResult) => void;
  let resolvePattern!: (value: RedisScanResult) => void;
  scan.mockResolvedValueOnce({ keys: [], nextCursor: 42 })
    .mockImplementationOnce(() => new Promise((resolve) => { resolveOld = resolve; }))
    .mockImplementationOnce(() => new Promise((resolve) => { resolvePattern = resolve; }))
    .mockResolvedValueOnce({ keys: ["fresh"], nextCursor: 0 });
  render(<SidebarTree profile={profile} sessionPassword="" selectedTable={null}
    onTableSelect={vi.fn()} onDatasetSelect={vi.fn()} onRedisKeySelect={vi.fn()} onNeo4jQuerySelect={vi.fn()} />);
  fireEvent.click(await screen.findByRole("button", { name: "Load more keys" }));
  expect(scan).toHaveBeenLastCalledWith(profile, null, "*", 42, 200, null);
  fireEvent.change(screen.getByLabelText("Key pattern"), { target: { value: "fresh*" } });
  expect(scan).toHaveBeenLastCalledWith(profile, null, "fresh*", 0, 200, null);
  fireEvent.change(screen.getByLabelText("Key type"), { target: { value: "hash" } });
  expect(scan).toHaveBeenLastCalledWith(profile, null, "fresh*", 0, 200, "hash");
  await act(async () => {
    resolveOld({ keys: ["stale-page"], nextCursor: 81 });
    resolvePattern({ keys: ["stale-pattern"], nextCursor: 0 });
  });
  expect(screen.getByText("fresh")).toBeVisible();
  expect(screen.queryByText(/stale-/)).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Load more keys" })).not.toBeInTheDocument();
});
