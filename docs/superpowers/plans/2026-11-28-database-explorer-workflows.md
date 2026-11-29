# Database Explorer Workflows Implementation Plan

> **For agentic workers:** After execution is authorized, use superpowers:subagent-driven-development or superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax for tracking. Use the project's consolidated review, batch repair, evidence reuse and final independent signoff rules.

**Goal:** Deliver the 17 approved outcomes in five phases, from trustworthy PostgreSQL and LanceDB results to editable relational data and three additional database products.

**Architecture:** Keep network transport, driver sessions, pagination, transaction ownership, typed values and file writes in Rust. React owns the tab, editor, grid and engine-specific views. Carry opaque handles over Tauri so switching tabs, fetching another page or exporting cannot accidentally reconnect or execute a statement again.

**Tech stack:** Tauri 2, Tokio, rusqlite, tokio-postgres, LanceDB 0.30, redis and neo4rs on the existing backend, React 18, TypeScript and Vitest in the UI. Planned additions are CodeMirror 6 with SQL dialect support, rustls-based verified transports, russh, Rust csv, mysql_async and Tiberius. Lock compatible dependency versions in the task that introduces them.

**Spec:** [Approved database explorer workflows design](../specs/2026-11-28-database-explorer-workflows-design.md), commit `4234088`. Implementation baseline reviewed for this plan: `bcf7cc9`.

## Global constraints

- All five existing workspaces remain usable. Existing JSON profiles load without an upgrade prompt. Tunnel and database credentials stay separate and out of saved profiles.
- “Full-result export consumes the original result stream or captured rows; it must never re-execute an arbitrary statement.” Bounded reads, typed IPC and cleanup apply at every connector boundary.
- “Bulk import owns a separate transaction so rollback cannot discard earlier console work.” Grid Apply participates in the active console transaction when present.
- Preserve SQL write confirmation on all execution paths, exact decimals across IPC and the existing database-specific workspace interactions.
- Use real servers for transport negotiation, native types, transaction boundaries, cancellation and dialect behavior. Use temporary local databases for SQLite and LanceDB. Record an unavailable fixture as missing evidence for its specific item.
- At execution time start a dedicated branch from the current baseline. Use a worktree only on explicit request. Bind the authorized SDD plan before delegation as directed by AGENTS.md. The document authoring branch is not an implementation session.

## Review focus

| Case | Expected behavior | Owning task |
|---|---|---|
| Correct tunnel endpoint, wrong database certificate | Verified TLS rejects it, even through a trusted bastion. | 01, 06 |
| Last row at a page boundary; zero rows but valid columns | Accurate total, no duplicates or omitted records, empty result retains metadata. | 02, 03, 09 |
| Old requests finish after a tab switch, reconnect or new run | Ignore stale UI events and reject stale handles; retain each tab’s own draft and result. | 07–09 |
| Full export of a write returning rows; duplicate names and unsafe-size integers | One execution, exact values and deterministic headers. Cancelled output never replaces the destination. | 02, 11 |
| Optimistic update conflicts or import fails late while the console has pending changes | Atomic batch failure preserves another writer’s change and unrelated console work. | 16–17 |

## File and interface map

Paths in task cards are repo-relative. Rust paths abbreviated with `R/` start at `src-tauri/src/`. New test modules may live alongside their Rust implementation. The existing Tauri commands in `R/lib.rs`, typed wrappers in `src/api/`, `R/domain.rs`, and `src/api/types.ts` are the registration and contract boundaries. Register new modules in `R/lib.rs` and every user-facing command in its invoke handler as part of the owning task.

| Owner | Boundary to implement |
|---|---|
| Connector and transport (01–06, 12–15, 18–19) | Extend the existing connector files. Add `R/transport.rs` for verified dialling/tunnels and `R/catalog.rs` for relational object identities and metadata. Credentials travel separately from the persisted profile. |
| Tab and session (07–10) | `src/App.tsx`, `src/components/WorkspaceArea.tsx`, new `src/components/SqlEditor.tsx`, `R/query_library.rs`, `R/session.rs`, `R/operation.rs`. `src/api/session.ts` mirrors the Rust command DTOs. |
| Data transfer and writes (11, 16–17) | New `R/export.rs`, `R/row_edits.rs`, `R/csv_import.rs` and controls next to the shared grid/relational preview. Query results and editable base-table previews have separate source identities. |
| New relational engines (18–19) | New `R/connectors/mysql.rs` and `R/connectors/sqlserver.rs`; extract `src/workspaces/relational/RelationalWorkspace.tsx` from the established SQL interaction when wiring MySQL. All three new kinds use the same workspace and existing profile/tab entry points. |

**Wire types.** Use opaque UUID strings for `TabId`, `SessionId`, `OperationId` and `ResultId`. Rust associates each handle with its tab/connection generation. `ObjectRef` contains catalog, optional schema, name, and kind. `BrowseSpec` contains ObjectRef, ordered sort keys and typed filters. `ResultPage` contains columns, typed rows, start, and optional next offset. `OperationStatus` carries state, elapsed milliseconds, fetched/affected counts when known, and an optional result ID. TypeScript wrappers return promises and map Rust errors through the existing error model. Signatures below describe command payloads and successful return values.

**Verification convention.** Run commands from the repository root. In each task create the named regression first, run its command and confirm the expected failure, implement, then rerun the same command to green. The commands use `cargo test --manifest-path src-tauri/Cargo.toml <filter>` (abbreviated **rust-test**) and `npm test -- <path>` (**ui-test**). For live tests marked ignored use `cargo test --manifest-path src-tauri/Cargo.toml <filter> -- --ignored --nocapture` (**live-test**); check the named cases actually executed. Put environment-backed fixture setup and cleanup in the owning tests, with explicit missing-configuration errors on a requested live run. Commit each completed task’s named files. Collect findings across tasks before one consolidated review.

---

## Phase 1 — Trustworthy connections and results

### Task 01 · PostgreSQL TLS profiles

**Acceptance:** C1. **Files:** R/domain.rs, R/connectors/postgres.rs, R/transport.rs (new), src/api/types.ts, src/components/NewConnectionForm.tsx, src-tauri/Cargo.toml; tests in postgres.rs and NewConnectionForm.test.tsx.

**Interfaces:** open_postgres(profile, credentials, endpoint) → PostgreSQL client/connection pair. Endpoint separates dial address and expected TLS hostname; reuse it in task 06.

- [ ] Add the failing case. pg_tls_profile against a TLS-only disposable PostgreSQL server. Assert verified + fixture CA succeeds, wrong host and untrusted CA fail, and plaintext-only server cannot satisfy require/verified. Round-trip legacy disable/prefer/require JSON. Check choices and trust-root input through the form.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Build tokio_postgres::Config from fields, preserving credentials containing spaces. Add verifyFull with optional CA, distinct UI labels for encryption and identity verification, and a tokio-postgres-compatible rustls connector. Restrict legacy prefer fallback to a server declining TLS; never downgrade after a verification failure. Route test-on-open, navigation, preview and Run through the same dialler.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml pg_tls_profile -- --ignored --nocapture` · `npm test -- src/components/NewConnectionForm.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 02 · Preserve PostgreSQL values and headers

**Acceptance:** C2. **Files:** R/connectors/postgres.rs, R/result_model.rs, src/api/types.ts, src/components/ResultGrid.tsx; tests in postgres.rs and src/components/ResultGrid.test.tsx (new).

**Interfaces:** decode_pg_cell(row, index) → Result<Value, DecodeError>. Add a distinct unsupported/undecodable display value. Serialize integer values outside ±9007199254740991 as a tagged decimal-digit string; keep safe integers compatible.

- [ ] Add the failing case. pg_value_fidelity selects NULL, 123456789012345678901234567890.00100::numeric, bigint 9007199254740993 and an unsupported type; assert exact digits and distinct tags. An empty SELECT retains descriptor names/types. Grid display and copy match the fixture digits.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Use the prepared statement’s column descriptors even when the row stream is empty. Decode PostgreSQL NUMERIC in base-10000 with display scale preserved, including native special values; do not pass through f64 or a fixed-precision decimal. Preserve actual nullability separately from decode failure. Update shared result render/copy and Rust↔TS contract tests; reuse this encoder in task 11.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml pg_value_fidelity -- --ignored --nocapture` · `npm test -- src/components/ResultGrid.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 03 · Page the complete Lance dataset

**Acceptance:** C3. **Files:** R/connectors/lancedb.rs, src/workspaces/lancedb/LanceDbWorkspace.tsx; add src/workspaces/lancedb/LanceDbWorkspace.test.tsx.

**Interfaces:** Keep query_lancedb_dataset(request) and its existing schema/page return shape; row_count means the matching dataset total.

- [ ] Add the failing case. lance_page_boundaries creates 101 unique IDs and requests offsets 0, 50 and 100 with limit 50. Assert lengths [50,50,1], 101 distinct IDs and total 101 on each page. Also test empty data and switching to a smaller dataset while on page three.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Use Table::count_rows and LanceDB 0.30 QueryBase::offset/limit at the source. Remove the secondary slice of the limited result. Bind the page state to dataset identity so stale requests cannot refill a newly selected dataset.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml lance_page_boundaries` · `npm test -- src/workspaces/lancedb/LanceDbWorkspace.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 04 · Honor the selected vector field

**Acceptance:** C4. **Files:** R/connectors/lancedb.rs, src/api/lancedb.ts, src/workspaces/lancedb/LanceDbWorkspace.tsx and its test.

**Interfaces:** Existing search_lancedb(request) consumes table, vectorField, vector and topK; returns the ranked ResultSet.

- [ ] Add the failing case. lance_vector_field uses two same-dimension columns with opposite nearest rows. Assert the top ID changes with the field, topK=2 returns two rows, missing/non-vector columns and dimension mismatch return actionable errors.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Read field type/size from the selected dataset schema. Pass the validated field to VectorQuery::column and the embedding vector to nearest_to on the same query. Populate the field choice from vector columns and retain the embedding workflow.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml lance_vector_field` · `npm test -- src/workspaces/lancedb/LanceDbWorkspace.test.tsx`
- [ ] Commit this task’s implementation and tests together.

## Phase 2 — Daily workflows

### Task 05 · Schema-aware discovery and relational browsing

**Acceptance:** W2. **Files:** R/catalog.rs (new), R/sqlite_schema.rs, R/connectors/postgres.rs, src/api/browse.ts, src/components/SidebarTree.tsx, src/components/TablePreview.tsx, src/workspaces/postgres/PgTablePreview.tsx, src/App.tsx.

**Interfaces:** list_objects(profile) → ObjectRef[]; describe_object(profile, object) → ObjectDetail; browse_rows(profile, browseSpec, start, limit) → ResultPage. Carry ObjectRef to the active tab, not just tableName. Later route via session/transport without changing browse semantics.

- [ ] Add the failing case. catalog_navigation builds same-named tables in two schemas, a quoted identifier, a composite foreign key, index, view and function; verify accessible-only discovery, definition, target row, column sorting and filtering. SQLite fixture adds trigger and schema SQL; existing page/filter/search tests still pass.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Use pg_catalog/OIDs and privilege checks, assemble table DDL from native attributes/defaults/constraints and expose native view/function/index definitions. SQLite uses sqlite_schema and PRAGMA metadata. Search tree nodes by name. Preserve ordered FK column pairs and bind each value; NULL references have no target. Validate sort/filter columns against metadata, quote identifiers per dialect and page in a stable order where keys exist.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml catalog_navigation_pg -- --ignored --nocapture` · `cargo test --manifest-path src-tauri/Cargo.toml catalog_navigation_sqlite` · `npm test -- src/components/SidebarTree.test.tsx` · `npm test -- src/components/TablePreview.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 06 · Verified Redis TLS and SSH for remote profiles

**Acceptance:** W1. **Files:** R/transport.rs, R/domain.rs, R/profiles.rs, R/connectors/{postgres,redis_connector,neo4j_connector}.rs, src/components/NewConnectionForm.tsx, src/App.tsx, src-tauri/Cargo.toml.

**Interfaces:** open_route(profile, sessionSecrets) → RouteLease. A lease exposes the dial stream/address, database identity hostname, SSH host-key verifier and teardown. Direct and tunnel routes feed the same connector.

- [ ] Add the failing case. remote_transport runs direct Redis TLS and bastion-backed PostgreSQL, Redis and Neo4j connections. Reject wrong CA/hostname and changed bastion key. After disconnect or failed authentication, the route is closed. Serialized profiles contain neither password. Reopen an old direct profile.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Add optional Redis TLS/CA and SSH parameters with serde defaults. Use russh direct-tcpip and known-host verification with explicit user confirmation of a new fingerprint; reject changed keys. Give each connector a stream/dial adapter that preserves the original TLS server name; if a driver lacks an injection point, extend its transport adapter before advertising the option. Route all operations including sidebar loads and Neo4j routing destinations through the lease. Keep secrets session-only. Tasks 18–19 add their own real tunnel tests.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml remote_transport -- --ignored --nocapture` · `npm test -- src/components/NewConnectionForm.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 07 · Tab state and query library

**Acceptance:** W3. **Files:** src/App.tsx, src/components/WorkspaceArea.tsx, src/components/WorkspaceRouter.tsx, src/workspaces/{sqlite,postgres,redis,neo4j,lancedb}/*Workspace.tsx, R/query_library.rs (new), src/App.test.tsx.

**Interfaces:** Per-tab state keyed by TabId holds draft, selection and latest result/handle. query_library(profileId, search) returns history entries and named saved queries; record successful/failed executions and upsert saved query text by stable ID.

- [ ] Add the failing case. query_library_restart reopens a temporary app-data store and retrieves only the selected profile’s history and saved query. Switch A→B→A and check draft, selection and result; close A and discard its in-memory draft. Late data from A never overwrites B.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Store workspace state at the tab owner or keep mounted keyed panels with inactive views hidden. Keep query text/history separate from non-secret profiles in an app-data SQLite catalog. Store query text and execution metadata only; exclude credential entry and secret-bearing command values from history. Named SQL/Cypher queries reopen into the associated profile. Hydrate history/saved queries on startup; never persist transient results.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml query_library_restart` · `npm test -- src/App.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 08 · SQL editing and execution selection

**Acceptance:** W3. **Files:** src/components/SqlEditor.tsx (new), src/workspaces/{sqlite/SQLiteWorkspace,postgres/PostgresWorkspace}.tsx, src/api/browse.ts, R/query_safety.rs, package.json; add src/components/SqlEditor.test.tsx.

**Interfaces:** resolveSql(doc, selection, cursor, dialect) → statement text. SqlEditor receives visible catalog metadata and sends the resolved text to one run callback.

- [ ] Add the failing case. Use fixtures for a nonempty selection, cursor in the second statement, semicolons inside strings/comments and PostgreSQL dollar quoting. Assert the executed text, suggest only visible objects, and check mutating or ambiguous selection/current-statement paths prompt before sending SQL.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Use CodeMirror 6 SQL dialect support for editing and catalog-aware completion. Make selection, current statement and their keyboard/button actions share resolution and the classifier. When statement boundaries are ambiguous, request an explicit selection. Record the executed text through task 07 only after the user chooses Run.
- [ ] Repeat the targeted commands and verify the named cases are green. `npm test -- src/components/SqlEditor.test.tsx` · `cargo test --manifest-path src-tauri/Cargo.toml query_safety`
- [ ] Commit this task’s implementation and tests together.

### Task 09 · Persistent sessions, bounded fetching and Stop

**Acceptance:** W4. **Files:** R/session.rs and R/operation.rs (new), R/connectors/{sqlite,postgres}.rs, R/lib.rs, src/api/session.ts (new), src/workspaces/{sqlite/SQLiteWorkspace,postgres/PostgresWorkspace}.tsx, src/components/ResultGrid.tsx.

**Interfaces:** open_session(profile,tabId,secrets) → SessionId; start_sql(session,sql) → OperationId; poll_operation(session,operation) → OperationStatus; read_page(session,result,start,limit) → ResultPage; stop_operation(session,operation); close_session(session).

- [ ] Add the failing case. operation_lifecycle runs a large query, fetches two bounded pages and cancels an active query. Assert elapsed time, SELECT fetched count, DML affected count, cancellation requested versus confirmed, genuine failure, invalid handle on reconnect and stale-event rejection. Verify a second operation cannot be cancelled by stopping the first.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Serialize work per driver session. Use a dedicated blocking worker for rusqlite with its interrupt handle; use PostgreSQL streaming and the owning client’s cancel token on the correct transport. Stream columns and rows to a private temp-file spool indexed by page; default 100 rows per page, maximum 1,000 per IPC call. Publish progress before exhaustion, bound queues, surface disk errors, and clean up on close/failure. Show More and Stop in each SQL workspace. Preserve callers of previous commands until migrated.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml operation_lifecycle_sqlite` · `cargo test --manifest-path src-tauri/Cargo.toml operation_lifecycle_pg -- --ignored --nocapture` · `npm test -- src/workspaces/workspaceSmoke.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 10 · Manual transactions and tab closure

**Acceptance:** W4. **Files:** R/session.rs, src/api/session.ts, src/components/TabBar.tsx, src/components/WorkspaceArea.tsx, src/App.tsx, SQL workspaces; tests in session.rs and src/App.test.tsx.

**Interfaces:** set_transaction_mode(session,auto|manual); finish_transaction(session,commit|rollback); close_session checks pending transaction state.

- [ ] Add the failing case. session_transaction checks a second session sees a change only after commit; rollback reverts it. Switch tabs midtransaction, exercise Commit/Rollback/Stay at close, and force disconnect during a commit acknowledgement. UI must report unknown outcome and never retry that write.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Track transaction state in the session owner, including explicit SQL transaction-control statements. Start transactions on demand in manual mode; do not implicitly commit when switching tabs or toggling mode with pending work. Resolve pending work before closing. Invalidate dependent handles on disconnect.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml session_transaction_sqlite` · `cargo test --manifest-path src-tauri/Cargo.toml session_transaction_pg -- --ignored --nocapture` · `npm test -- src/App.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 11 · Copy ranges and export captured results

**Acceptance:** W5. **Files:** R/export.rs (new), R/operation.rs, src/components/ResultGrid.tsx, src/components/TablePreview.tsx, src/workspaces/{postgres/PgTablePreview,lancedb/LanceDbWorkspace,neo4j/Neo4jResultView}.tsx, src/api/session.ts, src/components/ResultGrid.test.tsx.

**Interfaces:** export_result(owner,resultId,scope,format,destination) → OperationId, scope = page(start,length) | full; copySelection(page, rectangle) → headered TSV. Capture tabular result handles for LanceDB and Neo4j at execution as well.

- [ ] Add the failing case. result_transfer checks a mutating statement returning rows runs once, even on full export. Test rows across multiple pages, duplicate labels including collision with a generated suffix, decimal/bigint, NULL/empty string, escaped CSV, binary and nested JSON. Cancel mid-file leaving an existing destination untouched. Test row and rectangular selection in the grid.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Export from the captured execution only. For table previews, retain an ordered, filtered source snapshot/cursor, also for Lance dataset browsing; fetch remaining rows against that same snapshot. Stream to a sibling temporary file; on success publish atomically, on failure report progress and discard it. Use UTF-8 CSV, empty NULL fields with UI explanation; JSON null, decimal/unsafe integer strings, binary base64 and structured arrays/objects. Use collision-free header suffixes displayed before export. Preserve original column order. Limit actions to tabular views.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml result_transfer` · `cargo test --manifest-path src-tauri/Cargo.toml result_transfer_pg -- --ignored --nocapture` · `npm test -- src/components/ResultGrid.test.tsx` · `npm test -- src/workspaces/neo4j/Neo4jResultView.test.tsx`
- [ ] Commit this task’s implementation and tests together.

## Phase 3 — Engine-specific exploration

### Task 12 · Estimated PostgreSQL plans

**Acceptance:** E1. **Files:** R/connectors/postgres.rs, src/workspaces/postgres/PostgresWorkspace.tsx, src/workspaces/postgres/PgExplainView.tsx (new); add PgExplainView.test.tsx in the same directory.

**Interfaces:** explain_read(session,sql) → PlanNode; node has operation, optional relation, costs and children. Use the selected/current SQL from task 08.

- [ ] Add the failing case. pg_estimated_plan displays a plan tree for a joined read. With an instrumented volatile expression verify planning does not execute the read. Reject mutating, multi-statement, utility and ambiguous input rather than explaining it. UI renders costs and child hierarchy.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Permit a single parsed read query and request EXPLAIN (FORMAT JSON) without ANALYZE; never concatenate unvalidated multi-statement input. Parse Plans recursively, preserve database errors, and add Explain beside Run.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml pg_estimated_plan -- --ignored --nocapture` · `npm test -- src/workspaces/postgres/PgExplainView.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 13 · LanceDB record and filter inspection

**Acceptance:** E2. **Files:** R/connectors/lancedb.rs, src/api/lancedb.ts, src/workspaces/lancedb/LanceDbWorkspace.tsx, src/components/ResultGrid.tsx and LanceDbWorkspace.test.tsx.

**Interfaces:** Extend Lance browse/search requests with optional typed scalar filters; describe_lance_table(path,table) → fields and available index definitions. Return the selected row’s complete typed values to the inspector.

- [ ] Add the failing case. lance_inspection uses a structured Arrow field and vector longer than the grid preview. Inspect every dimension and nested value. Filtering browse and nearest-neighbor results excludes nonmatching rows; when fewer than topK qualify return all eligible rows. Filter changes reset page and update total.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Use list_indices and Arrow schema metadata; recursively convert structured Arrow values. Represent filter terms with validated column/type/operator and literal; apply an expression before nearest-neighbor ranking, and use the equivalent predicate for the matching row count. Open a record inspector from the grid without changing compact cells.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml lance_inspection` · `npm test -- src/workspaces/lancedb/LanceDbWorkspace.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 14 · Redis key search, type editors and expiry

**Acceptance:** E3. **Files:** R/redis_model.rs, R/connectors/redis_connector.rs, src/api/redis.ts, src/components/SidebarTree.tsx, src/workspaces/redis/RedisKeyPreview.tsx and its test.

**Interfaces:** scan_keys(profile,pattern,type,cursor) → keys/nextCursor; edit_key(profile,key,typedChange) → refreshed key info or server error. Model expiry edits separately from value edits.

- [ ] Add the failing case. redis_key_workflow seeds all six types and expiring/non-expiring keys. Assert cursor reset and stale-scan rejection on pattern/type change, valid empty SCAN pages with further cursor, edits preserve expiry, explicit expiry changes take effect, and stream append/delete returns server IDs/outcomes. Rejected destructive confirmation sends no mutation.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Pass MATCH and type constraints through SCAN (filter returned keys if server lacks type filtering). Add per-type controls for strings, hash fields, list elements, set members, sorted-set members/scores and stream append/delete. Preserve existing TTL with type-native operations or an atomic conditional change preserving the absolute expiry. Detect expired/type-changed keys rather than recreating them during an edit. Distinguish TTL removal from key deletion and refresh the affected preview.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml redis_key_workflow -- --ignored --nocapture` · `npm test -- src/workspaces/redis/RedisKeyPreview.test.tsx` · `npm test -- src/components/SidebarTree.redis.test.ts`
- [ ] Commit this task’s implementation and tests together.

### Task 15 · Expand and collapse Neo4j neighborhoods

**Acceptance:** E4. **Files:** R/connectors/neo4j_connector.rs, R/neo4j_model.rs, src/api/neo4j.ts, src/workspaces/neo4j/Neo4jGraphView.tsx and its test.

**Interfaces:** expand_neighbors(profile,nodeId,cursor,limit) → {nodes,edges,nextCursor}; graph UI stores base result plus per-expansion memberships.

- [ ] Add the failing case. neo4j_neighbors covers incoming/outgoing edges, self-loops, parallel edges and a high-degree node; assert bounded pages and no duplicated IDs when expanding again. Two expansions share an edge; collapsing either retains its other owner, the base graph and any still-visible selection.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Fetch neighbors with a parameterized bounded read ordered by stable relationship identity. Use a continuation key and per-query generation; never merge replies into a replacement graph. Accumulate ownership of nodes and edges for each expansion, expose expand/more/collapse in the inspector, and release only the collapsed contribution.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml neo4j_neighbors -- --ignored --nocapture` · `npm test -- src/workspaces/neo4j/Neo4jGraphView.test.tsx`
- [ ] Commit this task’s implementation and tests together.

## Phase 4 — Relational data management

### Task 16 · Review and apply staged row edits

**Acceptance:** M1. **Files:** R/row_edits.rs (new), R/catalog.rs, R/session.rs, src/components/TablePreview.tsx, src/workspaces/postgres/PgTablePreview.tsx, src/components/RowEditPanel.tsx (new); add its sibling test.

**Interfaces:** apply_row_edits(session,object,changes) → applied count or conflict; changes carry Insert fields or Update/Delete with key and original row snapshot. ObjectDetail supplies writable columns and declared identities.

- [ ] Add the failing case. row_edit_atomicity stages insert/update/delete, discards with zero SQL writes and verifies preview of pending changes. Two sessions change the same row: entire failing batch rolls back. Include composite keys, NULL values, no stable key, identity-generated columns, views/joins, and an unrelated pending console write surviving a failed Apply.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Allow editing only eligible base-table columns; require declared primary or non-null unique identity for update/delete. Use dialect-quoted identifiers, bound values and atomic original-value checks (or lock and compare typed originals in transaction). Treat matched versus unchanged rows correctly. Own the transaction in auto mode; use a savepoint in a healthy manual transaction and never commit it here. Report conflicts and retain staged input for review.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml row_edit_atomicity_sqlite` · `cargo test --manifest-path src-tauri/Cargo.toml row_edit_atomicity_pg -- --ignored --nocapture` · `npm test -- src/components/RowEditPanel.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 17 · Preview and atomically import CSV

**Acceptance:** M2. **Files:** R/csv_import.rs (new), R/catalog.rs, src/components/CsvImportDialog.tsx (new), src/components/TablePreview.tsx, src/workspaces/postgres/PgTablePreview.tsx and CsvImportDialog.test.tsx.

**Interfaces:** preview_csv(file,headerMode,nullToken) → sample/fields; start_import(profile,object,file,options,mapping) → OperationId. Import has a separate writer session and uses Stop/status from task 09.

- [ ] Add the failing case. csv_import_atomicity imports header and headerless UTF-8 input with comma, doubled quote, embedded newline, empty string and configured NULL. Verify required-field and conversion errors identify logical CSV record; force a late constraint error and cancel after one batch. Assert no imported rows commit and an unrelated console transaction survives.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Use Rust csv to stream logical records and bound the preview. Show header, explicit column mapping, ignored/generated columns and destination for confirmation. Bind typed values in batches of up to 500 inside one separate transaction. For SQLite file lock contention return a clear busy outcome without touching the console transaction. Confirm rollback before reporting cancellation; report uncertain outcome if commit acknowledgement is lost.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml csv_import_atomicity_sqlite` · `cargo test --manifest-path src-tauri/Cargo.toml csv_import_atomicity_pg -- --ignored --nocapture` · `npm test -- src/components/CsvImportDialog.test.tsx`
- [ ] Commit this task’s implementation and tests together.

## Phase 5 — Additional relational engines

### Task 18 · MySQL and MariaDB profiles and workflows

**Acceptance:** X1. **Files:** R/connectors/mysql.rs (new), R/connectors/mod.rs, R/{domain,profiles,transport,session,catalog,row_edits,csv_import}.rs, src/api/types.ts, src/components/{DbTypePicker,TypeDropdown,NewConnectionForm,WorkspaceRouter,SidebarTree}.tsx, src/workspaces/relational/RelationalWorkspace.tsx (new), README.md; add src/workspaces/relational/RelationalWorkspace.test.tsx.

**Interfaces:** Add mysql and mariadb as distinct DatabaseKind/profile variants. Adapt mysql_async streaming sessions to tasks 05–11 and 16–17. Use a shared relational UI with dialect-specific capabilities and a per-product database picker.

- [ ] Add the failing case. Run relational_contract_mysql and relational_contract_mariadb separately against named MySQL and MariaDB servers. For each, check password + verified TLS direct and via SSH, wrong identity rejection, schema-qualified navigation/DDL/FKs, completion/Run, pagination/Stop, commit/rollback, filter/sort, exact decimal export, grid conflict and CSV rollback. Exercise both new profile forms into the shared workspace.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Use information_schema and SHOW CREATE with correctly quoted backticks. Read native column metadata even for empty results; bind parameters for row/filter values. Use streaming result fetching and a separate authenticated control connection for KILL QUERY on the current owned connection ID. Drain and reconcile transaction state before reuse. Limit atomic edit/import to transactional targets and explain an ineligible table. Preserve both product names, generated keys and differing metadata. Update README with verified support, including Neo4j.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml relational_contract_mysql -- --ignored --nocapture` · `cargo test --manifest-path src-tauri/Cargo.toml relational_contract_mariadb -- --ignored --nocapture` · `npm test -- src/workspaces/relational/RelationalWorkspace.test.tsx` · `npm test -- src/components/DbTypePicker.test.tsx`
- [ ] Commit this task’s implementation and tests together.

### Task 19 · SQL Server profiles and workflows

**Acceptance:** X2. **Files:** R/connectors/sqlserver.rs (new), R/connectors/mod.rs, R/{domain,profiles,transport,session,catalog,row_edits,csv_import}.rs, src/api/types.ts, src/components/{DbTypePicker,TypeDropdown,NewConnectionForm,WorkspaceRouter,SidebarTree}.tsx, src/workspaces/relational/RelationalWorkspace.tsx and its test, README.md.

**Interfaces:** Add sqlserver with host, port, database and SQL credentials. Adapt Tiberius TDS connections to the same session, catalog, edit and transfer contracts; keep original host for certificate matching through a tunnel.

- [ ] Add the failing case. relational_contract_sqlserver executes the full task 18 contract on real SQL Server, including duplicate relation names by schema, Unicode NVARCHAR, DECIMAL(38,10), identity insertion and cancel followed by reuse. Check empty SELECT headers, completed DML counts, and savepoint/rollback isolation. From the UI create/reopen a profile and exercise each capability.
- [ ] Run the targeted commands below; observe the missing behavior or missing contract on the case just added.
- [ ] Implement the workflow. Use sys catalog metadata, bracket-quoted identifier segments and @P1-style bindings. Use deterministic ORDER BY and OFFSET/FETCH for previews and a streamed original result for queries. Use protocol cancellation with acknowledgement and transaction-state check; discard an unusable session with an explicit outcome. Use SQL Server savepoint semantics for manual grid Apply and omit identity columns on normal inserts. Document verified authentication/TLS and update the supported-engine list.
- [ ] Repeat the targeted commands and verify the named cases are green. `cargo test --manifest-path src-tauri/Cargo.toml relational_contract_sqlserver -- --ignored --nocapture` · `npm test -- src/workspaces/relational/RelationalWorkspace.test.tsx` · `npm test -- src/components/NewConnectionForm.test.tsx`
- [ ] Commit this task’s implementation and tests together.

## Fixture configuration and checks across tasks

Add a test-only fixture loader in `src-tauri/src/test_support.rs` when task 01 introduces the first live test. Read `DBVERSE_TEST_PG_URL`, `DBVERSE_TEST_REDIS_URL`, `DBVERSE_TEST_NEO4J_URI`, `DBVERSE_TEST_MYSQL_URL`, `DBVERSE_TEST_MARIADB_URL` and `DBVERSE_TEST_SQLSERVER_DSN` only in their owning tests. Provide real disposable service credentials via the process environment; redact connection strings in errors and evidence. The TLS fixture supplies a private test CA, a matching server name and an intentionally mismatched name. The bastion fixture supplies an SSH endpoint, ephemeral credentials and a known-hosts file. For confirmed live runs, assert the server product/version and use isolated fixture names so each test removes only what it created.

Use these boundary assertions when implementing the respective tasks (pseudocode; values are acceptance fixtures):

```text
02  assert grid.cell(decimal).text == copiedValue == "123456789012345678901234567890.00100"
03  assert pages.map(length) == [50, 50, 1] and distinct(concat(pages).ids).length == 101
09  assert unsupportedStop.state == cancellationRequested until the driver reports its actual terminal outcome
11  assert executionsOf(originalStatement) == 1 after export(full); assert originalDestinationBytes == bytesAfterCancel
16  assert rowsAfterConflict == rowsBeforeApply and unrelatedManualWrite.isPending()
17  assert newlyCommittedImportRows == 0 after a late validation, constraint or cancellation failure
```

For managed table previews, bind the result handle to immutable sort/filter parameters and a native read snapshot or captured spool; pin the Lance table version for subsequent pages. An explicit user refresh starts a new result. For JSON labels, reserve existing literal headers before allocating numbered suffixes in left-to-right order. For operation outcomes, publish `cancelled` only on driver confirmation; a driver that finishes while cancellation is pending can legitimately return `completed`. Surface `unknown` on transport loss during a write acknowledgement.

## Execution order and evidence

Run the phases in order. Tasks 01–04 fix independent connector behavior. In phase 2, browse metadata from 05 supplies completion in 08; the route lease from 06 and tab identity from 07 supply the persistent sessions in 09. Task 10 extends that session owner, and task 11 consumes its captured results. Tasks 12–15 attach to the established workspaces. Tasks 16–17 share table metadata and transaction infrastructure. Task 18 establishes the reusable relational UI and real-server contract suite for task 19. When exposing each feature, update its README entry in that task; use 18 and 19 for the final engine table updates.

| Original acceptance | Owning tasks | Required evidence at handoff |
|---|---|---|
| C1–C2 | 01, 02, 11 | Verified PostgreSQL handshake and negative cases; decimal, null, fallback and empty metadata checked at the database boundary and through copy/export. |
| C3–C4 | 03, 04 | Temporary LanceDB with 101 distinct rows and two vector rankings; real query results and workspace controls agree. |
| W1 | 01, 06, 18, 19 | Direct and bastion-backed connections per applicable engine, identity failures, safe serialized profiles and released routes. |
| W2–W3 | 05, 07, 08 | Qualified table/DDL/foreign-key navigation, filtered preview, accessible completions, durable library, per-tab state and guarded Run paths. |
| W4–W5 | 02, 09–11 | Verified stop and transaction outcomes, bounded pages, headered range copy, page/full export from the same execution and partial-file cleanup. |
| E1–E4 | 12–15 | Estimated plan, complete record and filtered vector result, type-aware key edit preserving TTL, graph expansion and collapse preserving shared neighbors. |
| M1–M2 | 16, 17 | Real SQLite/PostgreSQL rows before and after apply, stale-write conflict, import cancellation/error and unrelated console transaction. |
| X1–X2 | 18, 19 | Separate records for MySQL, MariaDB and SQL Server, each exercising the full relational workflow via its profile. |

**Normal entry points.** For UI tasks, use Testing Library against the owning workspace and bridge responses, then close the gap between frontend and driver with evidence from the desktop app. For any path lacking existing end-to-end evidence, run one scoped desktop pass using `npm run tauri:dev` and disposable fixtures. From New Connection, connect and browse a non-default schema, inspect an FK, run a query, switch tabs, stop a long read, and export a full result. On a writable table verify staged edit, conflict, import and rollback. In the native workspaces verify vector field and filter, typed Redis edit/expiry, and Neo4j expansion. Record fixture, engine/version, selected UI action and observed outcome against the applicable ID. Use separate real fixtures for MySQL, MariaDB and SQL Server. Record totals/IDs from fixture queries or database-side counters when a screenshot cannot demonstrate the result. A checked box alone is insufficient evidence.

**Consolidated verification.** Collect task results before review. Map findings to the original ID and evidence. Batch scope-matched repairs, then rerun only their affected checks. Reuse valid targeted and live evidence; if a unified run is still necessary, `npm run check` covers Vitest, TypeScript/Vite and Rust, and does not run ignored live cases. No separate lint script exists at the reviewed baseline. Perform one final independent signoff against the table. Treat unavailable service evidence as pending for the named engine and condition. Finish/release an authorized SDD run only after its required signoff.

**Driver references.** Verify APIs against the locked versions during implementation. The installed LanceDB 0.30 source exposes `offset`, `column`, `count_rows`, `only_if_expr` and `list_indices`. Pick compatible versions of added drivers in their owning tasks and exercise the actual negotiated protocol. [LanceDB query API](https://docs.rs/lancedb/latest/lancedb/query/trait.QueryBase.html) · [mysql_async](https://docs.rs/mysql_async/latest/mysql_async/) · [Tiberius client](https://docs.rs/tiberius/latest/tiberius/struct.Client.html)
