# Runbook — reclaiming orphaned test databases from a shared PostgreSQL server

**Status: procedure only. Nothing here has been executed. Do not run any step
without a named human owner following it start to finish.**

## Why this exists

Test fixtures create a database per test and drop it at the end. When a test
panics, is cancelled, or is killed mid-run, the drop never happens and the
database stays. Read-only census of the operational server on 2026-08-07:

| measurement | value |
| --- | --- |
| non-template databases | 5035 |
| `agentdesk_*` databases with a hex suffix | 4299 |
| databases whose name is exactly 63 bytes | 4710 |
| databases with no `agentdesk_` prefix at all | 51 |
| databases from the four fixtures #5218 fixes | 2 |

Two facts in that table decide the whole design of this procedure.

**PostgreSQL truncates `datname` at 63 bytes.** 4710 of the names are exactly
63 bytes long, which means the UUID a fixture appended has been cut off
mid-string. A cleanup filter that expects a full 32-character hex suffix matches
almost none of the real orphans, and a filter loosened enough to match them is
loose enough to match something else.

**Orphans do not share a prefix.** 51 databases carry no `agentdesk_` prefix:
`adk_cleanup_substrate_*`, `circuit_producer_default_off_*`,
`circuit_resume_statuses_*`, `kanban_gate_*`, and `postgres` itself. Nothing in
those names distinguishes a leftover fixture from an application database that
someone created deliberately. Name shape alone is not evidence.

The historical census does not establish the current cause or growth rate.
Fixture connections now require an explicit `POSTGRES_TEST_DATABASE_URL_BASE`;
the shared connection helper rejects a missing or mismatched target before
network I/O. The fallback-removal premise was withdrawn in #5510. The fixture
inventory and address guards were extended by #5737, #5747, and #5856.

A configured target does not guarantee cleanup: database ownership is recorded
in process-local memory, so a crash between CREATE and registration, or process
exit after registration, can leave a database behind. The shared setup mutex
serializes create/drop operations; holding a lifecycle mutex for longer does
not make cleanup run after process death. Neither a name prefix nor the old
census identifies a current orphan.

## Two tiers

**Tier A — automatic fixture reclaim** (`src/db/postgres/test_db_reclaim.rs`).
The first fixture CREATE of every test process lists databases that carry the
fixture COMMENT marker (or a reserved `agentdesk_pending_*` name) and have no
session. It drops a database only when all of these hold:

- the marker is v2 and names an owner process on this host, and that process
  is provably gone or its pid was reused (start time differs). Age is never a
  substitute: v1 markers, unmarked pending names, other hosts and unreadable
  identities are kept, whatever their age;
- the server's `system_identifier` equals `AGENTDESK_TEST_PG_RECLAIM_SERVER`
  exactly. Without that opt-in every server is dry-run only;
- the server is not the canonical one (built-in sysid list plus
  `AGENTDESK_TEST_PG_RECLAIM_DENY_SERVERS`), and hosts no database named
  `agentdesk` or `memento`, marker or not;
- no protected name (`postgres`, `template0`, `template1`, `agentdesk`,
  `memento`) or template appears among the candidates; one aborts the sweep;
- an intent line was appended whole under the file lock, flushed and synced
  to the audit log (`AGENTDESK_TEST_PG_RECLAIM_LOG`, default
  `$TMPDIR/agentdesk-pg-reclaim-<sysid>.jsonl`) before the DROP, and the
  database still has the same oid, owner role and marker just before it.

Migrated fixtures are clones of one shared template named
`agentdesk_tpl_<checksums of all migrations>_<uuid>`
(`src/db/postgres/test_database_template.rs`). It is built under a pending name
and gets its final name only after every migration ran and connections to it were
closed off, so an interrupted build stays a pending orphan. The template outlives
the process that built it on purpose. The sweep leaves out the template of its own
migrations, and any other template for 24 hours after its creation because another
checkout may still clone it. After that the rules above apply to it, which means
that a server that is not opted in keeps it until tier B.

Drops are plain `DROP DATABASE`, oldest first, at most 8 per test process and
no new DROP after 20 seconds. The cap is per process, not per server: N test
processes may drop up to 8N databases. Fixture names are never reused; the
recheck relies on that. Opting a server in is a standing approval of this
rule, not approval of a reviewed list. To opt in a shared test server:

1. Read its `system_identifier`; confirm it is not the canonical server and
   hosts no `agentdesk` or `memento` database.
2. Run `cargo nextest run --workspace --lib pg_reclaim_dry_run --run-ignored only --no-capture` against
   it and review every row.
3. Set `AGENTDESK_TEST_PG_RECLAIM_SERVER=<sysid>` only in the environment that
   runs fixtures against that server. Unset it to stop.

If the canonical server is re-initialised or an operational database is
renamed, update the constants in that file; until then add the new sysid to
`AGENTDESK_TEST_PG_RECLAIM_DENY_SERVERS`.

**Tier B — this manual procedure.** Everything tier A keeps: unmarked
databases, v1 markers, unmarked pending names, other hosts, unreadable owners,
servers that are not opted in, and the canonical server. Throwaway clusters
that the reclaim tests initialise under `$TMPDIR/agentdesk-pg-reclaim-test/`
and that were left running by a killed test run are also cleaned up by hand
(`pg_ctl -D <dir>/data stop`, then remove the directory); nothing removes
another run's cluster automatically.

## Safeguards — all four are mandatory

### (a) Dry-run is the default and the only default

The procedure produces a candidate list and stops. There is no flag ordering
that goes straight to a drop. A drop run takes the *file* a dry run wrote as its
input, not a pattern, so the set that gets dropped is exactly the set a human
read. If the file is older than the confirmation step, regenerate it — a fixture
running in between would otherwise put a live database into the list.

### (b) Protected names are excluded by an explicit allowlist, never by pattern

Keep the list of databases that must never be dropped as literal names, and fail
closed: if a candidate is not provably an orphan, it stays. At minimum this
covers `postgres`, `template0`, `template1`, the database named in
`~/.adk/release/config/agentdesk.yaml` under `database:` (the operational
control-plane database, per `docs/source-of-truth.md`), and any database that a
human has not seen listed. Resolve the operational name from the config file at
run time; do not hardcode it here, because this document being stale is exactly
how the wrong database gets dropped.

Verify the exclusion actually bites before trusting it: the intersection of the
candidate list and the protected list must be empty, and that check must run
against the generated list, not against the pattern that produced it.

### (c) Age and ownership must both be checked, per database

Name shape is not evidence; provenance is. For each candidate require all of:

- **Owner** matches the account the test fixtures run as
  (`pg_get_userbyid(datdba)`). A database owned by anyone else is out.
- **Age** — the database is older than a threshold well beyond the longest test
  run (24 hours is a defensible floor). PostgreSQL does not record a creation
  time for a database, so read it from the filesystem: the mtime of the
  directory under `PGDATA/base/<oid>`, resolved with `pg_relation_filepath`-style
  lookup or `SELECT oid FROM pg_database`. If the age cannot be established for
  a candidate, the candidate is dropped from the list, not from the server.
- **No live connections** (`pg_stat_activity` shows no backend for it). A
  database with an active backend is a running test, not an orphan.

Record all three values in the dry-run output next to each name. A reviewer who
cannot see why a database is a candidate cannot approve it.

### (d) A human confirms the list, and the drop is reversible in the ways it can be

Print the count and the full list, require the reviewer to type the count back,
and dump globals plus the protected databases (`pg_dumpall --globals-only`, plus
a real dump of anything on the protected list) before the first drop. Drop one
database at a time with `DROP DATABASE` — never `WITH (FORCE)`, which would
terminate backends and turn a mis-scoped list into an outage. Log every name
dropped, with a timestamp, to a file outside the server. Stop the entire run on
the first unexpected error rather than continuing down the list.

## Ordering

1. Verify the explicitly configured fixture target and the connection/inventory
   guards. Do not reintroduce or assume a loopback fallback.
2. Take a read-only census with server identity and observation time. Compare
   the same server after representative fixture activity has finished, retaining
   per-database ownership and activity evidence. A raw count increase alone
   does not identify stale orphans; establish renewed orphan growth before
   proposing new automated reclamation.
3. For confirmed-stale candidates on an eligible server, follow every safeguard
   above: dry run, review, human confirmation, then drop oldest first in small
   batches. This ordering does not authorize operational-server deletion.
4. Re-census. The delta must equal the number of names in the log, exactly. Any
   discrepancy means something else was writing to the server during the run,
   and the remaining batches do not proceed.

## What this runbook does not authorise

- Dropping anything on a server that hosts operational data, while that server
  is serving traffic.
- `DROP DATABASE ... WITH (FORCE)`, `pg_terminate_backend`, or any statement that
  disconnects a session.
- Any sweep driven by a `LIKE` pattern without the per-database owner, age, and
  connection checks in (c).
- Running this manual sweep as a scheduled job. Every run is human-initiated
  and human-confirmed until the population stops regrowing. Tier A is the only
  automatic path, bounded as described above.
