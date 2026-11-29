# dbverse

A fast, cross-platform desktop database explorer built with Rust and Tauri. Connect to SQLite, PostgreSQL, LanceDB (vector embeddings), Redis, and Neo4j from one interface.

## Features

- **Multi-database support** — SQLite, PostgreSQL, LanceDB, Redis, and Neo4j
- **SQL safety guards** — Automatic statement classification (read-only, mutating, ambiguous) before execution
- **Vector search** — Embed natural language queries with OpenAI and search LanceDB with nearest-neighbor indexing
- **Redis browser** — Key pattern and type search, type-specific value editors, expiry controls, and command editor
- **Table browsing** — Paginated data preview with sort, column filter, and global search for SQLite tables
- **Connection profiles** — Save and manage database connections locally with JSON persistence
- **Cross-platform** — macOS, Windows, and Linux via Tauri
- **Shared connector trait** — Extend with new databases by implementing a single Rust trait

## Tech Stack

| Layer | Technology |
|-------|-----------|
| **Backend** | Rust, Tauri 2, tokio, serde, thiserror, async-trait |
| **Frontend** | React 18, TypeScript 5, Vite 5, Vitest |
| **Databases** | SQLite (rusqlite), PostgreSQL (tokio-postgres), LanceDB (lancedb SDK), Redis (redis 0.27) |

## Getting Started

### Prerequisites

- [Node.js](https://nodejs.org/) 20 or newer
- [Rust](https://www.rust-lang.org/) stable toolchain
- Tauri system prerequisites for your platform ([macOS](https://tauri.app/v1/guides/getting-started/prerequisites#set-up-on-macos) · [Windows](https://tauri.app/v1/guides/getting-started/prerequisites#set-up-on-windows))

### Install

```bash
npm install
```

### Run

```bash
npm run tauri:dev
```

This starts the Tauri dev server, which launches the Vite dev server on port `1420` and the Rust backend in parallel.

### Build

```bash
npm run build              # Frontend only (TypeScript + Vite)
npm run tauri:build        # Full Tauri release build (creates native app bundle)
```

### Verify

```bash
npm run check              # Runs all tests, frontend build, and Rust tests
npm test                   # Vitest frontend tests only
cargo test                 # Rust unit tests only
```

## Project Structure

```
├── src-tauri/              # Rust backend
│   ├── src/
│   │   ├── lib.rs          # Module registration + Tauri command handlers
│   │   ├── main.rs         # Tauri entry point
│   │   ├── domain.rs       # Shared types (DatabaseKind, ConnectionProfile)
│   │   ├── errors.rs       # Error model (AppError, AppErrorCategory)
│   │   ├── result_model.rs # Query result model (ResultSet, Value)
│   │   ├── redis_model.rs  # Redis response/key types (RedisResponse, RedisKeyInfo)
│   │   ├── query_safety.rs # SQL statement classifier
│   │   ├── embeddings.rs   # OpenAI embedding provider
│   │   ├── profiles.rs     # Connection profile catalog (JSON persistence)
│   │   ├── sqlite_schema.rs# SQLite schema helpers (tables, views, indexes, pagination)
│   │   └── connectors/     # Database connectors
│   │       ├── mod.rs      # DatabaseConnector trait + ConnectorRegistry
│   │       ├── sqlite.rs   # SQLite connector (query, schema, entity preview)
│   │       ├── postgres.rs # PostgreSQL connector (async query)
│   │       ├── lancedb.rs  # LanceDB connector (vector search)
│   │       └── redis_connector.rs # Redis connector (SCAN, key fetch, command exec)
│   ├── Cargo.toml
│   └── tauri.conf.json
├── src/                    # React frontend
│   ├── api/                # Tauri command wrappers + TypeScript contracts
│   ├── components/         # Shared UI primitives
│   ├── workspaces/         # Database-specific workspaces
│   │   ├── sqlite/         # SQLite workspace + browse tests
│   │   ├── postgres/       # PostgreSQL workspace
│   │   ├── lancedb/        # LanceDB workspace
│   │   └── redis/          # Redis workspace, result view, key preview
│   ├── App.tsx             # Shell layout (sidebar + workspace)
│   └── main.tsx            # Entry point
└── docs/                   # Development guides and plans
```

## Architecture

```
┌──────────────────────────────────────────────────────────────┐
│                        React Frontend                         │
│  ┌──────────────┐  ┌──────────────┐  ┌────────────────────┐ │
│  │ ConnectionMgr│  │ ResultGrid   │  │ SidebarTree        │ │
│  └──────────────┘  └──────────────┘  │ (namespace browser)│ │
│  ┌────────────────────────────────┐   └────────────────────┘ │
│  │        Workspace Router        │                           │
│  │  ┌────────┐ ┌────────┐        │                           │
│  │  │ SQLite │ │Postgres│        │                           │
│  │  ├────────┤ ├────────┤        │                           │
│  │  │LanceDB │ │ Redis  │        │                           │
│  │  └────────┘ └────────┘        │                           │
│  └────────────────────────────────┘                           │
├──────────────────────────────────────────────────────────────┤
│                      Tauri Commands                           │
│  classifyStatement  │ listConnections  │ embedText            │
│  sqliteExecuteFile  │ postgresExecute  │ searchLanceDB        │
│  redisScanKeys      │ redisGetKey      │ redisExecuteCommand  │
├──────────────────────────────────────────────────────────────┤
│                       Rust Backend                            │
│  ┌──────────────┐  ┌──────────────┐  ┌──────────────┐       │
│  │ Domain Types │  │ Error Model  │  │ Profiles     │       │
│  └──────────────┘  └──────────────┘  └──────────────┘       │
│  ┌──────────────┐  ┌──────────────┐  ┌──────────────┐       │
│  │ SQLite Conn  │  │Postgres Conn │  │ LanceDB Conn │       │
│  └──────────────┘  └──────────────┘  └──────────────┘       │
│  ┌──────────────┐  ┌──────────────┐  ┌──────────────┐       │
│  │ Redis Conn   │  │ SQL Safety   │  │ Embeddings   │       │
│  └──────────────┘  └──────────────┘  └──────────────┘       │
└──────────────────────────────────────────────────────────────┘
```

## Supported Databases

| Database | Connector | Features |
|----------|-----------|----------|
| **SQLite** | `rusqlite` | Query execution, paginated table and view browsing with sort and filter, table definitions, triggers, and foreign-key navigation |
| **PostgreSQL** | `tokio-postgres` | Schema-qualified browsing, sortable and filterable previews, definitions and foreign-key navigation, verified TLS, exact numeric results and estimated execution plans |
| **LanceDB** | `lancedb` | Paginated dataset browsing, field and index metadata, full record and vector inspection, scalar filters, and nearest-neighbor search on the selected vector field |
| **Redis** | `redis 0.27` | Namespace tree with pattern and type filters, typed editors for strings, hashes, lists, sets, sorted sets and streams, and separate expiry controls |
| **Neo4j** | `neo4rs` | Cypher editor, table and graph results, node and relationship inspector, and paged neighbor expansion |

For PostgreSQL, select **Require TLS and verify server identity** to verify the hostname and certificate. Enter a CA certificate path to trust a private CA, or leave it blank to use system trust roots.

Redis also offers verified TLS with an optional CA file. For an SSH bastion, enable **Use SSH tunnel** and enter the bastion host, port, username and its trusted SHA256 host-key fingerprint. Enter the SSH password separately from the database password when opening the profile. The database host is resolved from the bastion and remains the identity checked by verified TLS.

SQLite, PostgreSQL, and Neo4j retain the editor and latest result while you switch tabs. Open **History and saved queries** to search execution history or save a named query. In SQL editors, **Run** or Ctrl/Cmd+Enter executes the selection or the statement at the cursor. Completion uses the connected database's visible catalog.

SQLite and PostgreSQL use one SQL session per open tab. Use **Stop** to request database-side cancellation or **More** to read the next page of the original query result. The result status shows elapsed time and the number of rows fetched or affected.

Open a writable table preview to stage and review inserts, updates, or deletes. Updates and deletes require a declared primary or non-null unique key. In manual mode, applied changes remain pending until you commit. Use **Import CSV** to preview a file, map fields, and confirm an import in a separate transaction.

Choose **Manual** transaction mode to run successive statements in one transaction. Use **Commit** or **Roll Back** when ready. Closing a tab with a pending transaction offers both actions and the option to stay in the tab.

Use the row number to select a row, or Shift-click a second cell to select a range. **Copy selection** includes column headers. **Export results** saves the current page or the full captured result as CSV or JSON. Table previews keep the same captured rows and ordering as you page through or export them.

## Extending dbverse

Adding a new database requires two things:

1. **Rust connector** — Implement the `DatabaseConnector` trait in `src-tauri/src/connectors/` and register a Tauri command in `lib.rs`
2. **React workspace** — Create a component in `src/workspaces/` that displays connection controls, query editor, and result grid

## Testing

dbverse maintains 48+ tests across Rust and TypeScript:

- **48 Rust unit tests** — connectors, profiles, error handling, query safety, embeddings, SQLite schema, Redis URL builder
- **30+ frontend tests** — type synchronization, workspace routing, SidebarTree, TablePreview, RedisResultView, RedisKeyPreview

Run all tests at once:

```bash
npm run check
```

To run the PostgreSQL Phase 1 integration cases, set `DBVERSE_TEST_PG_URL` to a disposable TLS-only PostgreSQL instance with a certificate matching its URL hostname. Set `DBVERSE_TEST_PG_CA` to its private CA PEM file and `DBVERSE_TEST_PG_PLAIN_URL` to a separate disposable PostgreSQL instance with TLS disabled. Then run `cargo test --manifest-path src-tauri/Cargo.toml --lib pg_ -- --include-ignored`.

## License

MIT
