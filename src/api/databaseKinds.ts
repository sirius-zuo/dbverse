import type { DatabaseKind, RemoteSqlKind } from "./types";

export const remoteSqlLabels: Record<RemoteSqlKind, string> = {
  mysql: "MySQL",
  mariadb: "MariaDB",
  sqlserver: "SQL Server",
};

export function remoteSqlKind(kind: DatabaseKind): kind is RemoteSqlKind {
  return kind === "mysql" || kind === "mariadb" || kind === "sqlserver";
}

export function usesSqlSession(kind: DatabaseKind): boolean {
  return kind === "sqlite" || kind === "postgresql" || remoteSqlKind(kind);
}
