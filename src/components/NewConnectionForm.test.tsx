import "@testing-library/jest-dom";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi, beforeEach } from "vitest";
import { NewConnectionForm } from "./NewConnectionForm";
import type { ConnectionProfile } from "../api/types";

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

// After vi.mock is set up, import to get the mocked invoke
import * as tauriCore from "@tauri-apps/api/core";

const invokeMock = tauriCore.invoke as ReturnType<typeof vi.fn>;

beforeEach(() => {
  invokeMock.mockReset();
});

describe("NewConnectionForm — sqlite", () => {
  it("renders a Path field and Connect button", () => {
    render(<NewConnectionForm kind="sqlite" onConnect={vi.fn()} onCancel={vi.fn()} />);
    expect(screen.getByLabelText("Path")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /connect/i })).toBeInTheDocument();
  });

  it("shows error when Connect clicked with empty path", async () => {
    render(<NewConnectionForm kind="sqlite" onConnect={vi.fn()} onCancel={vi.fn()} />);
    await userEvent.click(screen.getByRole("button", { name: /connect/i }));
    expect(screen.getByText(/path is required/i)).toBeInTheDocument();
  });

  it("calls onConnect with the built profile when path is filled in", async () => {
    const onConnect = vi.fn();
    render(<NewConnectionForm kind="sqlite" onConnect={onConnect} onCancel={vi.fn()} />);
    await userEvent.type(screen.getByLabelText("Path"), "/tmp/test.db");
    await userEvent.click(screen.getByRole("button", { name: /connect/i }));
    expect(onConnect).toHaveBeenCalledWith(
      expect.objectContaining({
        kind: "sqlite",
        config: { kind: "sqlite", path: "/tmp/test.db" },
      }),
      undefined
    );
  });

  it("calls onCancel when Cancel is clicked", async () => {
    const onCancel = vi.fn();
    render(<NewConnectionForm kind="sqlite" onConnect={vi.fn()} onCancel={onCancel} />);
    await userEvent.click(screen.getByRole("button", { name: /cancel/i }));
    expect(onCancel).toHaveBeenCalled();
  });

  it("pre-fills path from initialProfile for edit mode", () => {
    const profile: ConnectionProfile = {
      id: "existing-id",
      displayName: "My DB",
      kind: "sqlite",
      config: { kind: "sqlite", path: "/data/my.db" },
      secretRefs: [],
      lastUsedAt: null,
    };
    render(
      <NewConnectionForm kind="sqlite" initialProfile={profile} onConnect={vi.fn()} onCancel={vi.fn()} />
    );
    expect(screen.getByLabelText("Path")).toHaveValue("/data/my.db");
  });

  it("preserves the profile id when editing", async () => {
    const profile: ConnectionProfile = {
      id: "existing-id",
      displayName: "My DB",
      kind: "sqlite",
      config: { kind: "sqlite", path: "/data/my.db" },
      secretRefs: [],
      lastUsedAt: null,
    };
    const onConnect = vi.fn();
    render(
      <NewConnectionForm kind="sqlite" initialProfile={profile} onConnect={onConnect} onCancel={vi.fn()} />
    );
    await userEvent.click(screen.getByRole("button", { name: /connect/i }));
    expect(onConnect).toHaveBeenCalledWith(
      expect.objectContaining({ id: "existing-id" }),
      undefined
    );
  });
});

describe("NewConnectionForm — postgresql", () => {
  it("keeps the bastion password out of the saved connection profile", async () => {
    const onConnect = vi.fn();
    render(<NewConnectionForm kind="postgresql" onConnect={onConnect} onCancel={vi.fn()} />);
    await userEvent.click(screen.getByLabelText("Use SSH tunnel"));
    await userEvent.type(screen.getByLabelText("SSH host"), "bastion.example");
    await userEvent.type(screen.getByLabelText("SSH username"), "operator");
    await userEvent.type(screen.getByLabelText("SSH host key fingerprint"), "SHA256:".concat("A".repeat(43)));
    await userEvent.type(screen.getByLabelText("SSH password"), "tunnel secret");
    await userEvent.type(screen.getByLabelText("Password"), "database secret");
    await userEvent.click(screen.getByRole("button", { name: /connect/i }));
    const [profile, databasePassword, sshPassword] = onConnect.mock.calls[0];
    expect(profile.ssh).toEqual({
      host: "bastion.example", port: 22, username: "operator", fingerprint: `SHA256:${"A".repeat(43)}`,
    });
    expect(JSON.stringify(profile)).not.toMatch(/(?:tunnel|database) secret/);
    expect([databasePassword, sshPassword]).toEqual(["database secret", "tunnel secret"]);
  });

  it("saves a verified TLS profile with its optional trust root", async () => {
    const onConnect = vi.fn();
    render(<NewConnectionForm kind="postgresql" onConnect={onConnect} onCancel={vi.fn()} />);
    await userEvent.selectOptions(screen.getByLabelText("SSL Mode"), "verifyFull");
    await userEvent.type(screen.getByLabelText("CA certificate path"), "/tmp/db-ca.pem");
    await userEvent.click(screen.getByRole("button", { name: /connect/i }));
    expect(onConnect).toHaveBeenCalledWith(expect.objectContaining({
      config: expect.objectContaining({ sslMode: "verifyFull", tlsRootCertificate: "/tmp/db-ca.pem" }),
    }), undefined);
  });

  it("renders host, port, database, username, password, and ssl mode fields", () => {
    render(<NewConnectionForm kind="postgresql" onConnect={vi.fn()} onCancel={vi.fn()} />);
    expect(screen.getByLabelText("Host")).toBeInTheDocument();
    expect(screen.getByLabelText("Port")).toBeInTheDocument();
    expect(screen.getByLabelText("Database")).toBeInTheDocument();
    expect(screen.getByLabelText("Username")).toBeInTheDocument();
    expect(screen.getByLabelText("Password")).toBeInTheDocument();
    expect(screen.getByLabelText("SSL Mode")).toBeInTheDocument();
  });

  it("shows error when Connect clicked with empty host", async () => {
    render(<NewConnectionForm kind="postgresql" onConnect={vi.fn()} onCancel={vi.fn()} />);
    await userEvent.clear(screen.getByLabelText("Host"));
    await userEvent.click(screen.getByRole("button", { name: /connect/i }));
    expect(screen.getByText(/host is required/i)).toBeInTheDocument();
  });
});

describe("NewConnectionForm — lancedb", () => {
  it("renders a Path field", () => {
    render(<NewConnectionForm kind="lancedb" onConnect={vi.fn()} onCancel={vi.fn()} />);
    expect(screen.getByLabelText("Path")).toBeInTheDocument();
  });
});

describe("NewConnectionForm — browse button", () => {
  it("shows a Browse button for SQLite", () => {
    render(<NewConnectionForm kind="sqlite" onConnect={vi.fn()} onCancel={vi.fn()} />);
    expect(screen.getByRole("button", { name: /browse/i })).toBeInTheDocument();
  });

  it("shows a Browse button for LanceDB", () => {
    render(<NewConnectionForm kind="lancedb" onConnect={vi.fn()} onCancel={vi.fn()} />);
    expect(screen.getByRole("button", { name: /browse/i })).toBeInTheDocument();
  });

  it("fills path from invoke for SQLite (select_file)", async () => {
    invokeMock.mockResolvedValue("/tmp/test.db");
    render(<NewConnectionForm kind="sqlite" onConnect={vi.fn()} onCancel={vi.fn()} />);
    await userEvent.click(screen.getByRole("button", { name: /browse/i }));
    await waitFor(() => expect(screen.getByLabelText("Path")).toHaveValue("/tmp/test.db"));
  });

  it("fills path from invoke for LanceDB (select_directory)", async () => {
    invokeMock.mockResolvedValue("/tmp/lancedb-data");
    render(<NewConnectionForm kind="lancedb" onConnect={vi.fn()} onCancel={vi.fn()} />);
    await userEvent.click(screen.getByRole("button", { name: /browse/i }));
    await waitFor(() => expect(screen.getByLabelText("Path")).toHaveValue("/tmp/lancedb-data"));
  });

  it("calls select_file for SQLite", async () => {
    invokeMock.mockResolvedValue("/tmp/test.db");
    render(<NewConnectionForm kind="sqlite" onConnect={vi.fn()} onCancel={vi.fn()} />);
    await userEvent.click(screen.getByRole("button", { name: /browse/i }));
    expect(invokeMock).toHaveBeenCalledWith("select_file");
  });

  it("calls select_directory for LanceDB", async () => {
    invokeMock.mockResolvedValue("/tmp/lancedb-data");
    render(<NewConnectionForm kind="lancedb" onConnect={vi.fn()} onCancel={vi.fn()} />);
    await userEvent.click(screen.getByRole("button", { name: /browse/i }));
    expect(invokeMock).toHaveBeenCalledWith("select_directory");
  });
});

it.each([["mysql", 3306, "root"], ["mariadb", 3306, "root"], ["sqlserver", 1433, "sa"]] as const)(
  "builds a %s profile with verified TLS and a separate password", async (kind, port, username) => {
    const onConnect = vi.fn();
    const view = render(<NewConnectionForm kind={kind} onConnect={onConnect} onCancel={vi.fn()} />);
    expect(screen.getByLabelText("Port")).toHaveValue(port);
    expect(screen.getByLabelText("Require TLS and verify server identity")).toBeChecked();
    await userEvent.clear(screen.getByLabelText("Database"));
    await userEvent.type(screen.getByLabelText("Database"), "fixture");
    await userEvent.type(screen.getByLabelText("CA certificate path"), "/fixtures/private-ca.pem");
    await userEvent.type(screen.getByLabelText("Password"), "ephemeral password");
    await userEvent.click(screen.getByRole("button", { name: /connect/i }));
    const profile = onConnect.mock.calls[0][0] as ConnectionProfile;
    expect(profile.config).toEqual({ kind, host: "localhost", port, username, database: "fixture",
      tls: { rootCertificate: "/fixtures/private-ca.pem" } });
    expect(onConnect.mock.calls[0][1]).toBe("ephemeral password");
    view.unmount();
    render(<NewConnectionForm kind={kind} initialProfile={profile} onConnect={onConnect} onCancel={vi.fn()} />);
    expect(screen.getByLabelText("CA certificate path")).toHaveValue("/fixtures/private-ca.pem");
    expect(screen.getByLabelText("Password")).toHaveValue("");
  },
);
