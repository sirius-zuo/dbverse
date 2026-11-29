import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { ConnectionProfile, DatabaseKind, Neo4jScheme, PostgresSslMode, SshConfig } from "../api/types";
import { remoteSqlKind } from "../api/databaseKinds";

interface Props {
  kind: DatabaseKind;
  initialProfile?: ConnectionProfile;
  onConnect(profile: ConnectionProfile, password?: string, sshPassword?: string): void;
  onCancel(): void;
}

export function NewConnectionForm({ kind, initialProfile, onConnect, onCancel }: Props) {
  const initCfg = initialProfile?.config;
  const additionalSql = remoteSqlKind(kind);
  const sqlConfig = initCfg && "host" in initCfg && "database" in initCfg && initCfg.kind !== "neo4j"
    ? initCfg : undefined;
  const initTls = sqlConfig?.kind !== "postgresql" ? sqlConfig?.tls : undefined;

  const [path, setPath] = useState(
    initCfg?.kind === "sqlite" || initCfg?.kind === "lancedb" ? initCfg.path : ""
  );
  const [host, setHost] = useState(
    sqlConfig?.host ?? "localhost"
  );
  const [port, setPort] = useState(
    sqlConfig ? String(sqlConfig.port) : kind === "sqlserver" ? "1433" : additionalSql ? "3306" : "5432"
  );
  const [database, setDatabase] = useState(
    sqlConfig?.database ?? (kind === "sqlserver" ? "master" : additionalSql ? "" : "postgres")
  );
  const [username, setUsername] = useState(
    sqlConfig?.username ?? (kind === "sqlserver" ? "sa" : additionalSql ? "root" : "postgres")
  );
  const [sslMode, setSslMode] = useState<PostgresSslMode>(
    initCfg?.kind === "postgresql" ? initCfg.sslMode : "prefer"
  );
  const [tlsRootCertificate, setTlsRootCertificate] = useState(
    initCfg?.kind === "postgresql" ? initCfg.tlsRootCertificate ?? "" : initTls?.rootCertificate ?? ""
  );
  const [verifyServer, setVerifyServer] = useState(initialProfile ? !!initTls : true);
  const [pgPassword, setPgPassword] = useState("");
  const [redisHost, setRedisHost] = useState(
    initCfg?.kind === "redis" ? initCfg.host : "127.0.0.1"
  );
  const [redisPort, setRedisPort] = useState(
    initCfg?.kind === "redis" ? String(initCfg.port) : "6379"
  );
  const [redisDb, setRedisDb] = useState(
    initCfg?.kind === "redis" ? String(initCfg.db) : "0"
  );
  const [redisUsername, setRedisUsername] = useState(
    initCfg?.kind === "redis" ? (initCfg.username ?? "") : ""
  );
  const [redisPassword, setRedisPassword] = useState("");
  const [redisTls, setRedisTls] = useState(initCfg?.kind === "redis" && !!initCfg.tls);
  const [redisRoot, setRedisRoot] = useState(initCfg?.kind === "redis" ? initCfg.tls?.rootCertificate ?? "" : "");
  const [redisSeparator, setRedisSeparator] = useState(
    initCfg?.kind === "redis" ? initCfg.keySeparator : ":"
  );
  const [neo4jHost, setNeo4jHost] = useState(
    initCfg?.kind === "neo4j" ? initCfg.host : "localhost"
  );
  const [neo4jPort, setNeo4jPort] = useState(
    initCfg?.kind === "neo4j" ? String(initCfg.port) : "7687"
  );
  const [neo4jScheme, setNeo4jScheme] = useState<Neo4jScheme>(
    initCfg?.kind === "neo4j" ? initCfg.scheme : "bolt"
  );
  const [neo4jUsername, setNeo4jUsername] = useState(
    initCfg?.kind === "neo4j" ? initCfg.username : "neo4j"
  );
  const [neo4jDatabase, setNeo4jDatabase] = useState(
    initCfg?.kind === "neo4j" ? initCfg.database : "neo4j"
  );
  const [neo4jPassword, setNeo4jPassword] = useState("");
  const [ssh, setSsh] = useState<SshConfig | null>(initialProfile?.ssh ?? null);
  const [sshPassword, setSshPassword] = useState("");
  const [error, setError] = useState<string | null>(null);

  function buildProfile(): ConnectionProfile | null {
    if (kind === "sqlite" || kind === "lancedb") {
      if (!path.trim()) { setError("Path is required."); return null; }
      return {
        id: initialProfile?.id ?? crypto.randomUUID(),
        displayName: path.trim(),
        kind,
        config: { kind, path: path.trim() },
        secretRefs: initialProfile?.secretRefs ?? [],
        lastUsedAt: null,
      };
    }
    // postgresql
    if (kind === "postgresql" || additionalSql) {
      if (!host.trim()) { setError("Host is required."); return null; }
      const portNum = Number(port);
      if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
        setError("Port must be between 1 and 65535.");
        return null;
      }
      if (!database.trim()) { setError("Database is required."); return null; }
      if (!username.trim()) { setError("Username is required."); return null; }
      const connection = {
        host: host.trim(), port: portNum, database: database.trim(), username: username.trim(),
      };
      return {
        id: initialProfile?.id ?? crypto.randomUUID(),
        displayName: `${username.trim()}@${host.trim()}/${database.trim()}`,
        kind,
        config: kind === "postgresql" ? {
          kind, ...connection,
          sslMode,
          ...(sslMode === "verifyFull" && tlsRootCertificate.trim()
            ? { tlsRootCertificate: tlsRootCertificate.trim() }
            : {}),
        } : {
          kind, ...connection,
          ...(verifyServer ? { tls: { rootCertificate: tlsRootCertificate.trim() || null } } : {}),
        },
        secretRefs: initialProfile?.secretRefs ?? [],
        lastUsedAt: null,
      };
    }
    // redis
    if (kind === "redis") {
      if (!redisHost.trim()) { setError("Host is required."); return null; }
      const rPortNum = parseInt(redisPort, 10);
      if (!redisPort.trim() || isNaN(rPortNum)) { setError("Port must be a number."); return null; }
      const dbNum = parseInt(redisDb, 10);
      if (!redisDb.trim() || isNaN(dbNum) || dbNum < 0 || dbNum > 15) {
        setError("Database must be 0–15."); return null;
      }
      return {
        id: initialProfile?.id ?? crypto.randomUUID(),
        displayName: `${redisHost.trim()}:${rPortNum}/${dbNum}`,
        kind: "redis" as const,
        config: {
          kind: "redis" as const,
          host: redisHost.trim(),
          port: rPortNum,
          username: redisUsername.trim() || null,
          db: dbNum,
          keySeparator: redisSeparator || ":",
          ...(redisTls ? { tls: { rootCertificate: redisRoot.trim() || null } } : {}),
        },
        secretRefs: initialProfile?.secretRefs ?? [],
        lastUsedAt: null,
      };
    }
    if (kind === "neo4j") {
      if (!neo4jHost.trim()) { setError("Host is required."); return null; }
      const portNum = parseInt(neo4jPort, 10);
      if (!neo4jPort.trim() || isNaN(portNum)) { setError("Port must be a number."); return null; }
      if (!neo4jUsername.trim()) { setError("Username is required."); return null; }
      if (!neo4jDatabase.trim()) { setError("Database is required."); return null; }
      return {
        id: initialProfile?.id ?? crypto.randomUUID(),
        displayName: `${neo4jUsername.trim()}@${neo4jHost.trim()}:${portNum}/${neo4jDatabase.trim()}`,
        kind: "neo4j" as const,
        config: {
          kind: "neo4j" as const,
          host: neo4jHost.trim(),
          port: portNum,
          scheme: neo4jScheme,
          username: neo4jUsername.trim(),
          database: neo4jDatabase.trim(),
        },
        secretRefs: initialProfile?.secretRefs ?? [],
        lastUsedAt: null,
      };
    }
    return null;
  }

  async function handleBrowseFile() {
    try {
      const selected = await invoke<string | null>(kind === "lancedb" ? "select_directory" : "select_file");
      if (selected !== null) {
        setPath(selected);
      }
    } catch (err) {
      setError(`Failed to open file dialog: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  function handleConnect() {
    setError(null);
    const profile = buildProfile();
    if (!profile) return;
    const password =
      kind === "postgresql" ? pgPassword || undefined :
      additionalSql ? pgPassword :
      kind === "redis" ? redisPassword :
      kind === "neo4j" ? neo4jPassword :
      undefined;
    if (!ssh) {
      onConnect(profile, password);
      return;
    }
    const fingerprint = ssh.fingerprint.trim();
    if (!ssh.host.trim() || !ssh.username.trim() || !Number.isInteger(ssh.port) || ssh.port < 1 || ssh.port > 65535) {
      setError("Enter an SSH host, username and port between 1 and 65535.");
      return;
    }
    if (!/^SHA256:[A-Za-z0-9+/]{43}$/.test(fingerprint)) {
      setError("Enter the bastion’s SHA256 host key fingerprint.");
      return;
    }
    if (!initialProfile && !sshPassword) {
      setError("Enter the SSH password.");
      return;
    }
    onConnect({
      ...profile,
      ssh: { ...ssh, host: ssh.host.trim(), username: ssh.username.trim(), fingerprint },
    }, password, sshPassword || undefined);
  }

  return (
    <section className="workspace new-connection-form">
      <header className="workspace-header">
        <div>
          <h2>{initialProfile ? "Edit Connection" : "New Connection"}</h2>
        </div>
      </header>

      {(kind === "sqlite" || kind === "lancedb") && (
        <label className="field-label field-label-with-button">
          <span className="field-label-text">Path</span>
          <div className="field-input-row">
            <input
              id="field-path"
              aria-label="Path"
              value={path}
              onChange={(e) => setPath(e.target.value)}
              placeholder={kind === "lancedb" ? "/path/to/lancedb/database" : "/path/to/database.db"}
            />
            <button type="button" className="field-browse-btn" onClick={handleBrowseFile}>
              Browse…
            </button>
          </div>
        </label>
      )}

      {(kind === "postgresql" || additionalSql) && (
        <>
          <label className="field-label">
            Host
            <input aria-label="Host" value={host} onChange={(e) => setHost(e.target.value)} />
          </label>
          <label className="field-label">
            Port
            <input aria-label="Port" type="number" value={port} onChange={(e) => setPort(e.target.value)} />
          </label>
          <label className="field-label">
            Database
            <input aria-label="Database" value={database} onChange={(e) => setDatabase(e.target.value)} />
          </label>
          <label className="field-label">
            Username
            <input aria-label="Username" value={username} onChange={(e) => setUsername(e.target.value)} />
          </label>
          <label className="field-label">
            Password
            <input
              type="password"
              aria-label="Password"
              value={pgPassword}
              onChange={(e) => setPgPassword(e.target.value)}
              placeholder="Leave blank if no password"
            />
          </label>
          {kind === "postgresql" ? <label className="field-label">
            SSL Mode
            <select
              aria-label="SSL Mode"
              value={sslMode}
              onChange={(e) => setSslMode(e.target.value as PostgresSslMode)}
            >
              <option value="disable">Disable TLS</option>
              <option value="prefer">Prefer TLS (identity unverified)</option>
              <option value="require">Require TLS (identity unverified)</option>
              <option value="verifyFull">Require TLS and verify server identity</option>
            </select>
          </label> : <label className="field-label">
            <input type="checkbox" checked={verifyServer} onChange={(event) => setVerifyServer(event.target.checked)} />
            Require TLS and verify server identity
          </label>}
          {(kind === "postgresql" ? sslMode === "verifyFull" : verifyServer) && (
            <label className="field-label">
              CA certificate path
              <input
                value={tlsRootCertificate}
                onChange={(event) => setTlsRootCertificate(event.target.value)}
                placeholder="Optional PEM file"
              />
            </label>
          )}
        </>
      )}

      {kind === "redis" && (
        <>
          <label className="field-label">
            Host
            <input aria-label="Host" value={redisHost} onChange={(e) => setRedisHost(e.target.value)} />
          </label>
          <label className="field-label">
            Port
            <input aria-label="Port" type="number" value={redisPort} onChange={(e) => setRedisPort(e.target.value)} />
          </label>
          <label className="field-label">
            Database (0–15)
            <input aria-label="Database" type="number" min={0} max={15} value={redisDb} onChange={(e) => setRedisDb(e.target.value)} />
          </label>
          <label className="field-label">
            Username
            <input aria-label="Username" value={redisUsername} onChange={(e) => setRedisUsername(e.target.value)} placeholder="(optional, for ACL auth)" />
          </label>
          <label className="field-label">
            Password
            <input type="password" aria-label="Password" value={redisPassword} onChange={(e) => setRedisPassword(e.target.value)} placeholder="Leave blank if no password" />
          </label>
          <label className="field-label">
            Key separator
            <input aria-label="Key separator" value={redisSeparator} onChange={(e) => setRedisSeparator(e.target.value)} placeholder=":" />
          </label>
        </>
      )}

      {kind === "neo4j" && (
        <>
          <label className="field-label">
            Host
            <input aria-label="Host" value={neo4jHost} onChange={(e) => setNeo4jHost(e.target.value)} />
          </label>
          <label className="field-label">
            Port
            <input aria-label="Port" type="number" value={neo4jPort} onChange={(e) => setNeo4jPort(e.target.value)} />
          </label>
          <label className="field-label">
            Scheme
            <select aria-label="Scheme" value={neo4jScheme} onChange={(e) => setNeo4jScheme(e.target.value as Neo4jScheme)}>
              <option value="bolt">bolt</option>
              <option value="boltSecure">bolt+s</option>
              <option value="neo4jRouting">neo4j</option>
              <option value="neo4jRoutingSecure">neo4j+s</option>
            </select>
          </label>
          <label className="field-label">
            Username
            <input aria-label="Username" value={neo4jUsername} onChange={(e) => setNeo4jUsername(e.target.value)} />
          </label>
          <label className="field-label">
            Database
            <input aria-label="Database" value={neo4jDatabase} onChange={(e) => setNeo4jDatabase(e.target.value)} />
          </label>
          <label className="field-label">
            Password
            <input
              type="password"
              aria-label="Password"
              value={neo4jPassword}
              onChange={(e) => setNeo4jPassword(e.target.value)}
              placeholder="Leave blank if no password"
            />
          </label>
        </>
      )}

      {kind === "redis" && (
        <>
          <label className="field-label">
            <input type="checkbox" checked={redisTls} onChange={(event) => setRedisTls(event.target.checked)} />
            Require TLS and verify server identity
          </label>
          {redisTls && (
            <label className="field-label">
              Redis CA certificate path
              <input value={redisRoot} onChange={(event) => setRedisRoot(event.target.value)} placeholder="Optional PEM file" />
            </label>
          )}
        </>
      )}
      {kind !== "sqlite" && kind !== "lancedb" && (
        <>
          <label className="field-label">
            <input type="checkbox" checked={ssh !== null} onChange={(event) => {
              setSsh(event.target.checked ? { host: "", port: 22, username: "", fingerprint: "" } : null);
              setSshPassword("");
            }} />
            Use SSH tunnel
          </label>
          {ssh && (
            <fieldset>
              <legend>SSH bastion</legend>
              <label className="field-label">SSH host
                <input value={ssh.host} onChange={(event) => setSsh({ ...ssh, host: event.target.value })} />
              </label>
              <label className="field-label">SSH port
                <input type="number" min={1} max={65535} value={ssh.port || ""}
                  onChange={(event) => setSsh({ ...ssh, port: Number(event.target.value) })} />
              </label>
              <label className="field-label">SSH username
                <input value={ssh.username} onChange={(event) => setSsh({ ...ssh, username: event.target.value })} />
              </label>
              <label className="field-label">SSH host key fingerprint
                <input value={ssh.fingerprint} onChange={(event) => setSsh({ ...ssh, fingerprint: event.target.value })}
                  placeholder="SHA256:… from your bastion administrator" />
              </label>
              <label className="field-label">SSH password
                <input type="password" value={sshPassword} onChange={(event) => setSshPassword(event.target.value)} />
              </label>
            </fieldset>
          )}
        </>
      )}
      {error && <div className="error-banner">{error}</div>}

      <div className="form-actions">
        <button onClick={handleConnect}>Connect</button>
        <button onClick={onCancel}>Cancel</button>
      </div>
    </section>
  );
}
