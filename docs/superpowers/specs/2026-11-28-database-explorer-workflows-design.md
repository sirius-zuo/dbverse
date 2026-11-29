# DBVerse database explorer workflows

**Design for review · November 28, 2026 · baseline `bcf7cc9`**

## Intent and scope

A developer investigating unfamiliar data should be able to connect, find the right object, inspect accurate values, keep a useful query, stop expensive work, and take results away. A developer maintaining relational data should also be able to review and commit a small correction or a CSV import. The five existing workspaces are SQLite, PostgreSQL, LanceDB, Redis, and Neo4j. The approved expansion adds MySQL, MariaDB, and Microsoft SQL Server.

The user selected one specification and a phased plan covering all findings, including the expansion. The earlier [stage-one design](2026-06-07-dbverse-design.md) deferred grid editing. This design introduces it in the expansion phase. General DBA administration, migrations, schema editing, backup and restore, AI assistance, and team synchronization were competitor context. They have no deliverables here.

## Approaches

| Approach discussed | Consequence |
|---|---|
| Complete the five existing workspaces and document expansion for future planning | Improves current workflows sooner, but leaves write workflows and additional engines without implementation tasks. |
| **Selected: one phased plan, including expansion** | Fixes data and connection correctness first. Shared browsing, session, transfer, and write behavior then provides a contract for the additional engines. Each phase has an independently observable result. |

The sequencing and detailed interaction defaults below are design proposals for review. The choice to include every finding is confirmed.

## Current evidence and intended behavior

### Phase 1 — Establish trustworthy connections and results

| ID | Baseline evidence | Observable acceptance |
|---|---|---|
| C1 · PostgreSQL TLS | The [connector](../../../src-tauri/src/connectors/postgres.rs) builds an SSL mode but connects using `NoTls`. | A TLS-required server opens from a profile. Provide certificate and hostname verification with a configurable trust root. A verified connection rejects a wrong host or untrusted certificate and never retries in plaintext. Preserve the meaning of existing disable/prefer/require profiles and distinguish encryption from verified identity in the UI. |
| C2 · PostgreSQL values and column headers | The [decoder](../../../src-tauri/src/connectors/postgres.rs) tries to read numeric columns as strings, discards conversion errors, and derives columns from the first row. | An exact high-precision decimal, a genuine SQL NULL, and a value with an unsupported decoder are distinguishable. Preserve decimal digits through Rust, IPC, the grid, copy, and export. A query yielding zero rows still shows its column names and types. A conversion failure cannot silently produce NULL. |
| C3 · LanceDB pages | The [connector](../../../src-tauri/src/connectors/lancedb.rs) limits the fetch before counting and applying the offset. | A 101-row dataset at page size 50 reports 101 and displays 50, 50, and 1 distinct rows across successive pages. Changing datasets resets the page. An empty dataset shows zero rows. Determine the total independently of a single page and bound memory during page retrieval. |
| C4 · LanceDB vector column | The [search path](../../../src-tauri/src/connectors/lancedb.rs) interpolates the requested vector field into the notice, but omits it from the nearest-neighbor query. | Choosing differently ranked vector columns in the same dataset yields each column’s expected nearest record. An invalid field or mismatched dimension gives an actionable error. Existing embedding search and top-K remain available. |

### Phase 2 — Complete the daily workflow

| ID | User interaction and acceptance |
|---|---|
| W1 · Remote access | Add TLS for Redis, including certificate validation and an optional trust root. Offer SSH tunnels for remote PostgreSQL, Redis, Neo4j and, when introduced, MySQL/MariaDB and SQL Server. Support direct connections and existing profiles. Tunnel credentials and database credentials remain distinct and absent from the non-secret profile catalog. Verify server/SSH host identities, retain the database hostname for TLS checks, and release tunnel resources on disconnect or failure. |
| W2 · Relational discovery | List accessible PostgreSQL schemas and their tables, views, columns, keys, indexes, and functions. Search the object tree by name, show object DDL, and open the selected schema-qualified relation even when another schema contains the same name. Expose sort and filter in PostgreSQL previews. For SQLite, preserve existing filtering, sorting, and paging, and expose schema SQL and triggers. From a declared foreign key, open the referenced row with its actual key values, including composite keys. Quote identifiers through the dialect and bind data values. |
| W3 · Query workspace | Switching between connection tabs preserves each draft, selection, and most recent result. Keep local searchable execution history and named saved queries across restart. Keep unsaved drafts and result sets in memory for the lifetime of the open tab. SQL supports run selection, run current statement, and schema-aware completion for visible schemas, relations, and columns. Preserve existing write confirmation on every execution path. History and saved queries belong to the local profile; store query text, never the connection password or embedding key. |
| W4 · Execution and transactions | Show running, cancelled, failed, and completed states, elapsed time, and meaningful fetched or affected row counts. Fetch SQL query results in bounded pages with a visible continuation control. Stop targets the running operation; acknowledge cancellation only when confirmed. If the driver cannot interrupt it, show cancellation requested until its actual outcome is known. Give each relational query workspace a persistent session and explicit autocommit/manual, Commit, and Rollback controls. In manual mode subsequent Run actions see the same transaction. Switching tabs preserves it; closing prompts to commit, roll back, or stay. On connection loss report the outcome as unknown when it cannot be established. |
| W5 · Result transfer | In tabular results, select a row or rectangular range and copy it with headers. Offer CSV and JSON export with explicitly labeled current-page and full-result choices. Preserve ordering, filters, column order and type fidelity. Full-result export consumes the original result stream or captured rows; it must never re-execute an arbitrary statement. Report partial exports and discard incomplete output on cancel or failure. Apply to relational results, LanceDB record grids, and Neo4j table results. Redis’s nested command response and graph images keep their own presentation. |

**Transfer defaults.** JSON output is an array of row objects for unique column labels. Disambiguate repeated labels deterministically and expose the resulting headers before export. JSON null represents database NULL; use strings for exact decimals or integers outside JavaScript’s safe range, base64 for binary, and arrays/objects for structured values. CSV uses a header, UTF-8, conventional quoting for commas, quotes and line breaks, and empty fields for NULL. State the CSV ambiguity with an empty string in the export UI. Copy uses tab-separated values with headers. A user can export all matching rows from a table preview even when only its first page has been displayed.

**Current entry points.** [Sidebar discovery](../../../src/components/SidebarTree.tsx) currently restricts PostgreSQL discovery to `public`. [PostgreSQL preview](../../../src/workspaces/postgres/PgTablePreview.tsx) has only pagination. [WorkspaceArea](../../../src/components/WorkspaceArea.tsx) mounts the active tab, while [PostgresWorkspace](../../../src/workspaces/postgres/PostgresWorkspace.tsx) owns the draft. [ResultGrid](../../../src/components/ResultGrid.tsx) copies one cell. The [SQLite command](../../../src-tauri/src/lib.rs) and PostgreSQL connector open a connection per execution. A capability flag alone does not demonstrate a user workflow.

### Phase 3 — Finish engine-specific exploration

| ID | Existing behavior | Observable acceptance |
|---|---|---|
| E1 · PostgreSQL plans | Users can type EXPLAIN in the editor. | An Explain action displays an estimated plan with operations, relationships and costs for the current read query. It does not execute the query to collect actual timings. SQLite DDL/trigger inspection and PostgreSQL schema discovery are covered by W2. |
| E2 · LanceDB inspection | Dataset schema, previews and natural-language vector search exist. The grid truncates vectors. | Open a record to inspect its complete vector and structured fields. Show available field/index metadata and expose scalar metadata filters in browsing and vector search. A filtered nearest-neighbor query omits excluded records and returns up to top-K eligible records. |
| E3 · Redis key exploration and editing | The sidebar scans a fixed wildcard. Key previews display type and TTL. | Search by key pattern and type with cursor-based loading; changing either resets the cursor. Edit strings, hash fields, list elements, set members and sorted-set members/scores with type-specific controls. For streams, append or delete entries by ID and show server outcomes. Set, change or remove expiry explicitly; editing a value preserves its current expiry unless expiry itself was changed. Require confirmation for destructive changes. |
| E4 · Neo4j neighbors | Graph/table views and a node/relationship property inspector already exist. | Expand a selected node’s incoming and outgoing neighbors in the current graph, retaining existing selections and deduplicating nodes and relationships by stable identity. Bound each fetch and offer continuation for high-degree nodes. Collapsing an expansion preserves nodes/edges still required by another expansion or the initial query. |

### Phase 4 — Edit relational rows and import CSV

| ID | Observable acceptance |
|---|---|
| M1 · Editable table grids | For SQLite and PostgreSQL, stage inserts, updates and deletions on base tables. Display the pending changes before apply, allow discard without a database write, and apply as one transaction. Update/delete require a stable declared primary key or a non-null unique key. Detect stale edits using the original values and report conflicts without partially committing. Arbitrary query results, joins, and ambiguous row identities remain viewable. Honor existing manual transaction ownership so Apply never commits unrelated work. |
| M2 · CSV import | Import into an existing writable table. Show a preview, choose header handling, map source columns to destination columns, and distinguish configured NULL values from empty strings. Handle quoted delimiters, doubled quotes, embedded newlines and UTF-8. Validate types and required fields, then show the target and mapping before confirmation. Process bounded batches inside one import transaction. On malformed input, constraint error, or cancellation, roll back the import and report the source record and reason when available. |

### Phase 5 — Expand relational engine coverage

| ID | Observable acceptance |
|---|---|
| X1 · MySQL and MariaDB | Provide profiles for both products, reusing a driver/workspace where compatible. Exercise each against a real server independently. Support password authentication, verified TLS and SSH, database/object browsing, schema-aware SQL, bounded results and Stop, transactions, preview sorting/filtering, DDL and foreign-key navigation, export, grid editing and CSV import. Preserve dialect differences in identifiers, metadata and pagination. |
| X2 · Microsoft SQL Server | Provide a SQL Server profile with host, port, database, and SQL authentication. Exercise the same relational workflow as X1 against a real SQL Server, including same-named tables in different schemas, exact decimals, Unicode text, and identity columns. Support verified TLS and SSH. Integrated Windows authentication and cloud identity are separate product decisions. |

## Architecture and failure handling

Rust continues to own drivers, credentials, transport, capability reporting, query execution, result serialization, and file I/O. React owns workspace interaction and tab presentation. Add shared logical handles for sessions, operations and tabular result cursors at the Tauri boundary. Scope handles to their owning connection and tab, invalidate them after close/reconnect, and discard stale responses when the user starts another operation. Query history and saved query text have a persistence path separate from non-secret connection profiles. Existing JSON profiles load without an upgrade prompt. The existing specialized workspaces remain first-class.

Use native result metadata before reading rows. Preserve exact numbers across the serialized boundary. Retain or spool result pages as needed to support full export of an already executed statement without keeping the whole result in RAM. Release cursors and temporary output when a session or export ends. A preview rebuilt by the user may deliberately issue a fresh read. Bulk import owns a separate transaction so rollback cannot discard earlier console work. Connector-specific capabilities govern actions such as Explain, cancellation, safe editing, and neighbor expansion; expose a reason when a requested action cannot run.

The implementation planner may choose driver libraries, cache/spool strategy, editor component, limits and fetch sizes. The plan must name choices that affect interoperability and cover them with a check from the normal UI entry point. On user-visible changes update the README’s supported-engine and feature descriptions, including the existing Neo4j workspace.

## Research informing the scope

JetBrains’ 2025 survey of its own database-tool users found that 97% write or execute queries, 90% browse objects, 83% create connections, and 76% export data. Database Star’s 2024 survey of 483 subscribers identified SSMS, Oracle SQL Developer, MySQL Workbench, VS Code, DBeaver, and pgAdmin among commonly selected tools. The samples support the choice of workflows and comparators; neither measures global market share. [JetBrains survey](https://blog.jetbrains.com/datagrip/2025/08/04/datagrip-and-database-tools-ux-survey-2-results/) · [Database Star survey](https://www.databasestar.com/database_tool_survey_2024/)

| Comparison group | Relevant evidence |
|---|---|
| Multi-engine desktop | Object navigation, completion, history, export, transactions, edit review and SSH recur across products and editions. [DBeaver](https://dbeaver.com/docs/dbeaver/Auto-and-Manual-Commit-Modes/) · [DataGrip](https://www.jetbrains.com/help/datagrip/explore-data-in-data-editor.html) · [TablePlus](https://tableplus.com/docs/getting-started) · [Beekeeper Studio](https://docs.beekeeperstudio.io/user_guide/sql_editor/saving_queries/) · [Navicat](https://www.navicat.com/en/products/navicat-premium-feature-matrix) · [DbVisualizer](https://www.dbvis.com/pricing/) · [HeidiSQL](https://www.heidisql.com/) · [DbGate](https://docs.dbgate.io/dbgate/) |
| Relational specialists | DDL, editable rows, import/export and query plans connect exploration to the underlying engine. [DB Browser for SQLite](https://sqlitebrowser.org/index.html) · [Letos, formerly SQLiteStudio](https://letos.org/news/) · [Postico](https://eggerapps.at/postico2/) · [pgAdmin](https://www.pgadmin.org/docs/pgadmin4/latest/query_tool_toolbar.html) · [MySQL Workbench](https://www.mysql.com/products/workbench/) · [SSMS](https://learn.microsoft.com/en-us/sql/relational-databases/performance/compare-execution-plans?view=sql-server-ver17) |
| Non-relational specialists | Native representations make key/type filtering, vector inspection and graph expansion meaningful. [Redis Insight](https://redis.io/docs/latest/develop/tools/insight/) · [Lance Data Viewer](https://www.lancedb.com/blog/lance-data-viewer) · [Neo4j Browser](https://neo4j.com/docs/browser/operations/result-frames/) |
| Additional comparisons | Worksheets, structured document views, web import and query history provide adjacent examples. [Oracle SQL Developer](https://www.oracle.com/database/sqldeveloper/) · [MongoDB Compass](https://www.mongodb.com/docs/compass/collections/) · [phpMyAdmin](https://www.phpmyadmin.net/) · [VS Code SQLTools](https://marketplace.visualstudio.com/items?itemName=mtxr.sqltools) |

## Acceptance evidence and handoff

Each numbered row defines a deliverable for the implementation plan. Each must map to named tasks, a user-visible outcome, and evidence from the owning layer. Use temporary SQLite and LanceDB datasets, configured disposable database servers for network engines, and UI tests for user interactions. A mocked driver cannot establish TLS negotiation, transaction behavior, type decoding, or dialect compatibility. Record what was actually exercised. Reuse valid evidence, review the collected results together, and limit rechecks to findings and their direct effects. This document requests a plan; implementation starts on separate authorization.
