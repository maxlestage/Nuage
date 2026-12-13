# Changelog

All notable changes to Nuage DB. Versions follow [Semantic Versioning](https://semver.org/).

## Unreleased

### Added

- **A data studio in the console, for each database** (`/admin/apps/<name>/tables`), as a
  database tool does, in plain forms that work on a phone (no JavaScript):
  - the tables, searched by name, with their rows and size; a **new table** from a form
    (columns, types, key, required, unique, defaults);
  - a table's **rows**: a `WHERE` filter, sorted by a click on a column, 25 to 500 a page,
    rows chosen and **deleted together** (after “I am sure”); exported as **CSV** or **JSON**
    (the rows the filter keeps, 100,000 at most); opened in the SQL editor;
  - **one row** in a form typed by its columns (numbers, true/false, JSON, dates, NULL ticked):
    changed, **duplicated**, deleted, or a new one with the database's key and defaults; a
    value that does not fit is refused, naming it, and the form keeps what was typed;
  - its **structure**: a column added, an index made (unique or not) or dropped, the table
    emptied or dropped behind its typed name;
  - the **profile** of its columns: filled (with a bar), distinct, smallest, largest, and the
    five most frequent values in bars;
  - its **DDL**: the `CREATE TABLE` and `CREATE INDEX` that make it again;
  - the query tab: `EXPLAIN`, the last 20 queries, the tables to start from, a query given in
    the link (`?sql=`), its time, the result **exported as CSV**, and drawn when it is a label
    and a number: **bars, a line or a ring**, chosen with a tap (no script);
  - the **diagram of the base**: every table with its columns, keys and rows, and arrows for its
    relations, declared with `REFERENCES` or **guessed from a column's name** (`client_id` →
    `clients`, `category_id` → `categories`), dashed; a table's **Relations** view draws it
    with its neighbours, and lists both ways;
  - **relations followed**: a value of the grid that points to another table leads to its row,
    and a row lists the rows pointing to it (how many, in which table);
  - **histograms** in the profile: numbers in 12 ranges, dates by month;
  - an **import of CSV** (a file, or pasted): its columns matched by name, a preview of the
    first rows, then one transaction (all or nothing), 50,000 rows at most;
  - exports as **SQL** (`INSERT`), and the **whole base as SQL** (each table's DDL and rows,
    a table pointed to before the one pointing to it);
  - SQL to start from for each table: select, count, group by, by month, joins with its
    relations, insert, update, delete;
  - a new look: the tables on the side (with gauges of their rows), cards of the tables, type
    badges in color, a grid whose header stays, true/false and NULL marked, light and dark.
  - the tables **grouped by family**: those whose names start with the same word
    (`apple_*`, `cafe_*`, `profile_*`), a plural joining its family (`matches` with
    `match_*`), the migrations together, the others last. The side list folds each family
    (the one of the table shown open), and the overview has a link to each, with its tables
    and rows.
  Every write is SQL with typed parameters, in one transaction, behind the form's CSRF token;
  a read runs only one statement that changes nothing.

### Fixed

- The most frequent values of a column (the console's profile) are those of `count(*)`:
  `ORDER BY 2` is not read as a position by the SQL of Nuage DB, so the studio orders by the
  count's name.
- **The dashboard shows what a database holds.** A card of `/app` opens on the application's
  **Content**: its tables with their rows (a search field when there are many), then a table's
  rows page by page (50 at a time, in the order of the key), a row whole (tap it: every column,
  long texts and JSON unabridged, NULL marked), and the table's structure (columns, types,
  keys, indexes). Read only; the figures are under **Activity**. It reads the new
  **`GET /api/browse/{app}`** and **`GET /api/browse/{app}/{table}?page=N`**, open to a console
  session or the management token (any application) and to an application's token (its own).
- **Nuage DB Editor manages an application's data**, as a database tool does, with the
  application's own token (`NUAGE_TOKEN`), so no management token is needed (a server on Heroku
  often has none). A card of the start page opens it; the applications opened before reopen in
  one click, their token in the system's password store. A navigator lists the tables (with
  their rows) and the branches. A table opens in a tab: its rows page by page (50 to 500),
  sorted by a click on a column, filtered by a `WHERE`; cells changed in place (double-click, or
  right-click: edit, set to NULL, copy the value), rows added and deleted; nothing is sent
  before **Save**, which sends all of it in one transaction (a value that does not fit its
  column is refused before, naming the column). Its structure (columns, types, keys, defaults,
  indexes) and its DDL. A SQL editor: Ctrl+Enter, a question before a statement that writes,
  the last 50 queries, results copied as CSV or JSON. A read-only token browses only. Quitting
  with changes not saved asks first.
- **`GET /v1/tables`**: the tables of the application the token opens (of a branch with
  `Nuage-Branch`), with their columns (type, nullable, primary key, auto-increment, unique,
  default), their indexes, their rows and bytes. A read-only token reads it.

## 0.4.11 (2026-11-19)

### Faster

Measured with `cargo run --release -p nuage --no-default-features --example sql_bench` (5,000
rows; medians of fifteen runs) and `cargo run --release -p nuage --example bench` (20,000
rows; medians of seven runs), before (0.4.10) and after, run in turn on the same machine (4
cores, busy with other builds). The Memoire statements: `Embedded::fetch_rows` of whole rows
on a 5,000-row table (medians of nine runs).

| | 0.4.10 | 0.4.11 |
|---|---|---|
| `WHERE id <= ?`, a fifth of the table (1,000 rows) | 318 µs | **197 µs** (−38 %) |
| `WHERE id BETWEEN ? AND ?`, 20 rows | 14.5 µs | **11.4 µs** (−21 %) |
| `count(*) ... WHERE id >= ?`, half of the table | 806 µs | **503 µs** (−38 %) |
| Server, `/v1/fetch` of 1,000 rows (`raw 1000`) | 1.41 ms | **1.16 ms** (−18 %) |
| Memoire select, a filter every row passes (5,000 rows) | 2.40 ms | **1.53 ms** (−37 %) |
| Memoire select, a range of 2,000 primary keys | 930 µs | **568 µs** (−39 %) |

- **The rows that pass a filter are moved, not copied** (Memoire 0.2.9, it was 0.2.8): the
  rows Nuage DB reads a chunk at a time are handed to Memoire's evaluator, which answered a
  copy of each row passing the filter, then dropped the chunk. Its new `fetch_owned` takes
  the chunk and moves the rows that pass out of it. The more rows pass, the more it saves.
  The same rows, in the same order, with the same errors. The re-sort of `ORDER BY ... LIMIT`
  still copies its few best rows, which is as fast.

### Fixed

- **The installer no longer fails at random on macOS** with "this binary is older than
  0.4.2". It checked the binary's `--help` for `--env-file` through `grep -q`, which stops
  reading at the first match: the binary, cut off mid-write (Broken pipe), then failed, and
  with `pipefail` the check failed too. The help is now read whole, then searched.
- **The same race, out of the test scripts:** the check of `/v1/openapi.json` in
  `clients/test.sh` (curl cut off mid-transfer), the checks of `nuage settings` and
  `nuage apps list` in the installer test, and the wasm-bindgen version check of
  `build-wasm.sh` now read the output whole, then search it.

## 0.4.10 (2026-11-18)

### Faster

Measured with `cargo run --release -p nuage --no-default-features --example sql_bench` (5,000
rows), before (0.4.9) and after, run in turn on the same machine (4 cores, busy with other
builds; medians of nine runs). The PostgreSQL port: the CPU time of one process holding a
server and a tokio-postgres client, for a `SELECT` of a 5,000-row table of six columns
(medians of ten runs of 60 reads; the client's own work included).

| | 0.4.9 | 0.4.10 |
|---|---|---|
| `WHERE espace = ?`, an index naming a third of the table (1,667 rows) | 0.92 ms | **0.74 ms** (−20 %) |
| `id IN (SELECT ...)`, every row (5,000) | 8.01 ms | **6.23 ms** (−22 %) |
| `id IN (...)`, 20 keys | 22.3 µs | **18.9 µs** (−16 %) |
| `count(*) ... WHERE id >= ?`, half of the table | 1.04 ms | **0.75 ms** (−28 %) |
| `ORDER BY joue_le DESC NULLS LAST, id LIMIT 20` | 1.29 ms | **1.00 ms** (−23 %) |
| `WHERE id <= ?`, a fifth of the table (1,000 rows) | 0.377 ms | **0.312 ms** (−17 %) |
| A filter on a column with no index, no row matching | 1.60 ms | **1.36 ms** (−15 %) |
| PostgreSQL port, 5,000 rows in text / in binary | 4.38 / 4.12 ms | **4.01 / 3.75 ms** (−8 / −9 %) |

- **Rows read by their keys are looked for first in the leaf of the row before**: an `IN`
  list of the primary key (and the `IN (SELECT ...)` that becomes one), the rows an index
  names, a page of rows by their keys. The keys come in key order, so most of them are in
  the leaf of the page store where the one before was found, and are found there without
  going down the tree again (nor through the page cache once the pages are on disk). A key
  outside that leaf goes down from the root as before. The same rows, in the same order,
  with a transaction's own writes and on a branch over its parent's pages: tested against a
  read of the whole table, in memory and after a checkpoint, and the store against its
  plain lookup on random trees through checkpoints, restarts and compactions.
- **Memoire 0.2.7** (it was 0.2.4): the rows Nuage DB hands to Memoire's evaluator, a chunk
  of 2,048 at a time, are indexed only for what the statement uses, and each typed copy of a
  numeric column is made when a scan or a sort first reads it. Filters, counts and sorts of
  scanned rows are faster (the count, the sort, the bounds and the filter above). Same answers.
- **The PostgreSQL port writes each value where it is sent**: the values of a row were each
  written into a buffer of their own (a number into a string), then copied into the
  message; they are now written straight into it, their length in front once known. The
  same bytes (tested against the values encoded one by one, in text and in binary), and a
  row that cannot be sent leaves nothing of itself behind, as before.
- A statement's filter is copied once instead of twice (an `IN` list of thousands of
  values), and the keys an index lookup stands for are checked with one buffer instead of
  one per row.

## 0.4.9 (2026-11-17)

### Faster

Measured with `cargo run --release -p nuage --no-default-features --example sql_bench` (three
new lines, 5,000 rows) and `cargo run --release -p nuage --example bench` (20,000 encrypted
rows), before (0.4.8) and after, run in turn on the same machine (4 cores, busy with other
builds; medians of three runs):

| | 0.4.8 | 0.4.9 |
|---|---|---|
| `WHERE id <= ?`, a fifth of the table (1,000 rows) | 1.37 ms | **0.36 ms** (−74 %) |
| `WHERE id BETWEEN ? AND ?`, 20 rows | 1.70 ms | **0.016 ms** (−99 %) |
| `count(*) ... WHERE id >= ?`, half of the table | 1.47 ms | **1.04 ms** (−29 %) |
| 1,000 rows of `db.raw("... WHERE id <= 1000")` (`/v1/fetch`) | 10.90 ms | **1.35 ms** (−88 %) |

- **A filter that only bounds the primary key reads the bounded rows alone** (`id <= 1000`,
  `id > ? AND id < ?`, `id BETWEEN ? AND ?`, through SQL, the PostgreSQL port, `db.raw` and
  Memoire's queries alike; reads, counts, `UPDATE` and `DELETE`), instead of the whole table.
  The bounds are integers or texts, whose key order is the order they compare in, and every
  key of the table is of their type (checked with two lookups): the rows, their order and the
  errors are the ones a read of the whole table gives, tested against it, with the
  transaction's own writes. With `LIMIT` alone, or `ORDER BY` the key with `LIMIT`, the read
  stops at the last row asked. Any other filter is read as before.
- The bench measures the bounds of the key.

## 0.4.8 (2026-11-16)

### Against quantum computers

- **Post-quantum key exchange on every connection Nuage DB encrypts itself**: X25519MLKEM768, a
  hybrid of X25519 and ML-KEM-768 (FIPS 203), offered and chosen first, safe while either
  holds: a conversation recorded today cannot be decrypted by a quantum computer later. TLS now
  uses aws-lc-rs (its ML-KEM is FIPS 140-3 validated) through rustls, for the PostgreSQL and
  key-value ports, the backups to S3, `nuage check`, `nuage apps`, `nuage settings` and Nuage DB
  Editor. Older clients still get X25519 or P-256.
- **`NUAGE_TLS_POST_QUANTUM=required`**: only TLS 1.3 with a post-quantum exchange is accepted.
- **`NUAGE_HTTPS_PORT`**: HTTPS on a port of its own with the certificate of `NUAGE_TLS_CERT`,
  beside the plain port: the console, its password, the tokens and the API encrypted all the
  way with no proxy in front (its cookies `Secure`). `Server::listen_https`, `nuage::tls`.
- The tokens Nuage DB makes (applications, console sessions) are 256 random bits (they were
  192). What is stored stays encrypted with AES-256 and 256-bit keys, which a quantum computer
  does not break.

### Nuage DB Editor: the settings in a window

- **A new look**: the fonts of the website (Inter, Space Grotesk, JetBrains Mono, under the
  SIL Open Font License, built in), a sidebar with icons, the connection and its lock in a pill,
  an overview of a card and three tiles (applications, memory with its gauge, backups), each
  setting in a card of its own, a welcome page in the middle of the window, and light and dark
  themes made for each other. Every page still fits a 640×480 window and a text at 150 %.
- **For those who would rather not use a terminal**: a program with a window, for macOS
  (Apple silicon and Intel), Windows and Linux desktops, in English, French and Spanish
  (the system's language, or the one chosen), light, dark or as the system, in the console's
  colors, with marks drawn next to words (never a color alone). It changes nothing by itself:
  every change is a button, and it says what it did.
- **Does it work?** The overview says it in words, from `/api/status`: the version, how long
  the server has run, the memory Nuage DB uses and the computer's, its applications and when
  each last connected, and whether the backups work (the last copy, when and where, or the
  error of the one that failed; no backup at all is said in red, with Heroku's emptied disk).
  It is read again after a change, on Refresh and when the window comes back after a minute;
  a refresh that fails keeps the page, greyed, and says why.
- **An application for a website, in a few clicks**: say what it is for, its name follows
  (accents folded, the server's own rule checked before sending). Its two connection lines are
  shown once, masked until asked, copied with the clipboard history asked to skip them, and the
  card does not close on Escape, nor without a copy unless confirmed. **Test the token** opens
  the application with it from this computer; its row then says it was tested from the editor
  and that the site has not connected yet. A read-only token for a web page comes with the
  script to paste in the page, and the application's page allows its website
  (`POST /api/apps/{name}/origins`), checked as the server does. Tokens are revoked after a
  question whose Escape keeps them; deleting an application stays in the console.
- **Tools**: test an application's token from anywhere (`/v1/ping`), and generate a token as
  `nuage genkey` does, for a Heroku Config Var or Docker's `.env`.
- **Connecting is one step.** A server installed on this computer by the installer is found
  by itself (**Open**, nothing to type), even where its settings file is for administrators
  only, and one answering on port 8080 (Docker) is offered too. The editor never runs
  as administrator: the system's own tools read four lines of that file (`PORT`,
  `NUAGE_ADMIN_TOKEN`, `SITE_URL`, `NUAGE_BIND`; never the encryption key) after a window of
  the system's: polkit's password (pkexec and grep) on Linux, macOS's (osascript and grep;
  none for the account that installed, which reads its file itself), and on Windows the UAC
  consent for Windows' own cmd.exe and findstr, which hand the lines over through a pipe of
  the editor's. A closed window, a refused password and a system that cannot ask are each
  said; a file without a management token is said too, with how to add one (the installer
  writes one on a first installation only). A server online takes its address and its
  management token, with where that token is on Heroku, on an installed server and in Docker;
  the connection shows its steps, with an honest "Stop waiting". The address is remembered,
  the token only when asked, in the system's password store (Keychain, Credential Manager,
  Secret Service), never in a file. The token is never sent after a redirect, nor to an address that does not
  answer as Nuage DB, and plain `http://` to the Internet waits for a "Connect anyway". A
  wrong token, a website's address, a redirect, a name that does not exist, a refused port, a
  server that does not answer, a certificate not trusted: each is said, with what to do.
- **Servers deployed today connect too** (0.4.2 to 0.4.6, before the settings): the editor
  manages their applications and tokens, and says what updating the server would show (the
  memory, the limits, the backups, the websites). A route a server lacks is told apart from a
  refusal.
- The connection lines given to an application use the server's public address when it has
  one (`SITE_URL` of a server on this computer), and say when `127.0.0.1` works on this
  computer only. Copied tokens are kept out of the clipboard history where the system allows.
- What the editor saves goes through `/api/settings` and `/api/apps`, as the console's: in
  force at once, kept with the data. The settings read when the server starts are listed,
  with how to change them on that host.
- **A bug does not close the window**: the window shows a page that says what failed, with
  a way back to the start. On Windows the window is drawn with Direct3D 12, which falls back
  to Windows' software renderer on remote desktops and virtual machines without a graphics
  driver, then with OpenGL. When no renderer can open it, it says why in a message box (a
  dialog on macOS and Linux desktops), on the terminal and in `nuage-editor.log` next to its
  preferences, the one thing ever written there.
- Released with the server, unsigned: `Nuage-DB-Editor-macOS.dmg` (one application for Apple
  silicon and Intel, macOS 11 and later), `Nuage-DB-Editor-windows-x64.exe` (nothing to
  unzip or install, no console window; its icon and version in Explorer) and
  `nuage-editor-x86_64-linux.tar.gz` (glibc 2.31 and later, with a menu entry), each with
  its `.sha256`. Each opens its real window on GitHub's runners before it is published, and
  is tested on Linux, macOS and Windows by driving the window through its accessibility tree
  against a real server. `cargo build` and `cargo run` at the root still mean the server.

### Settings: yours to choose, and to change later

- **A Settings page in the console** (`/admin/settings`, in English, French and Spanish):
  whoever runs the server chooses how it works and changes it later, on their own computer
  or online. What is saved there is in force at once, with no restart, and kept with the
  data (encrypted, backed up and restored with it). It wins over the environment (the
  settings file, the host's variables), which wins over the default; each setting says where
  its value comes from, and one click gives it back to the environment.
- **The same from a terminal and over HTTP**: `nuage settings`, `nuage settings set
  memory.cache_mb 2G`, `nuage settings unset memory.cache_mb`; `GET` and `POST /api/settings`,
  `DELETE /api/settings/{key}`, with the management token. A change of several settings is
  all or nothing.
- **The settings**: `memory.total_mb` (the memory to count on), `memory.cache_mb` (the page
  caches of all the applications), `memory.kv_mb` (each key-value store),
  `postgres.connections`, `status.public`. Amounts are written `auto`, `512 MiB`, `2 GiB`
  (`2G`, `2 Go`, `1,5 Gio`); a number alone is in MiB.
- **Memory by database.** An application shares the server's memory with the others, by use,
  or has an amount of its own, set apart: for its page cache and for its key-value store. In
  its Settings tab, in the table *Memory by application* of the Settings page, with `nuage
  apps memory <name> <cache> [key-value]`, or `POST /api/apps/{name}/memory`. `/api/apps`
  gives each application's `memory`.
- **Checked before it is saved**, with the figures when it is refused: what is set by hand
  (a cache budget, amounts set apart, key-value amounts) stays within three quarters of the
  memory, the key-value stores within a quarter; a memory said by hand may only lower the one
  the system reports, and not under what the server already uses. When memory runs short the
  guard keeps the last word: what is set apart shrinks with the rest, and comes back.
- **`NUAGE_SETTINGS=environment`**: the environment is the only source. What was saved is
  ignored, shown on the page, and can be removed there. At startup the log names each saved
  value that wins over a different value of the environment.
- What is read once, when the server starts (ports, addresses, data directory, key, password,
  tokens, certificates, backup destination), stays in the environment: the page lists it (a
  secret shows as set, never its value) and says how to change it on this host.
- **The memory of a Mac or of a Windows computer is read from the system** (it was known on
  Linux only: elsewhere `auto` was a fixed 64 MiB and there was no guard): a server at home
  uses the memory of its machine and steps back when the other programs need it.
  `NUAGE_MEMORY_MB` written in the installers' settings file is honoured (it was read from
  the process environment only).
- `NUAGE_KV_MB=<number>`: the stores together keep to a quarter of the memory, however many
  applications there are (it was that number for each, without end).
- The installers say where the settings change later, and their settings file calls its
  memory and visibility lines starting values. `ServerOptions::settings_env`,
  `settings_read_only`, `startup`; `memory::declare`, `detected`.
- **The memory guard** first returns what the allocator keeps of freed memory, which is often
  all there was; and when the caches hold less than a tenth of the memory, they are not what
  fills it (statements or answers in progress are): they keep their pages and only take no more.

### A second copy of the backups, chosen later

- **La copie de secours**: besides the destination the environment names, a second place for
  the backups, a folder on another disk or S3-compatible storage, chosen and changed later from
  the console's Settings page (section *Backups*), `nuage backup second dir|s3|remove` or `POST`
  and `DELETE /api/backup/second`; `nuage backup` and `GET /api/backup` say how both go. It is
  the only one when the environment names none.
- A complete copy of every database, written when it is saved, when the server starts, then
  every hour, on a thread of its own: a slow or unreachable place never holds the server, its
  requests or its first backups. Each start writes into a folder of its own
  (`lives/<start>-<id>/`), so nothing there is ever overwritten; the three newest complete ones
  are kept.
- Checked before it is saved (written to and read back; never inside the data directory nor
  where the backups already go; refused on a host whose disk is erased at each restart without
  a destination in the environment). Its S3 secret is kept with the settings, encrypted with the
  data, never shown again. The server never restores from it by itself: the page, the API and
  the command give the lines that start a server from it. `Engine::copy_to`.

### The management token: the websites, and the whole status

- **`POST /api/apps/{name}/origins`** `{"origins": ["https://site.fr", "http://localhost:3000"]}`
  sets the websites whose pages may call an application (CORS), as the console's
  **Settings → Websites** does: the whole list, `[]` removes them. The answer is the
  application, with its `origins`. A website that is not an origin is refused (`400`) in the
  language of `Accept-Language`; the console says it in its language too.
- **`/api/status` and `/api/status/stream` with the management token** show every
  application, as a console session does: backups, version, last connections. An
  application's token still shows that application only. The management token already makes
  tokens for any application, so it sees nothing it could not open.

### No request brings the server down

- **SQL.** A statement holds what it reads, joins, groups and sorts against a budget
  (`statement.memory_mb`, an eighth of the memory by default), the statements of all
  requests within a quarter of the memory together, and it has a deadline
  (`statement.seconds`, 60 s by default): past either, it fails with a clear error instead of
  taking the server's memory or a thread for ever. Both are settings, changed at once from the
  Settings page, `nuage settings` or `/api/settings`. Nesting is bounded (64 levels, a clear
  error past it; flat lists of OR, AND, `+`, `||` and IN are not), functions build 64 MiB at
  most, `x::type(` without `)` is an error instead of an endless loop, and a subquery is never
  answered with another statement's rows (an UPDATE could change rows that were not its own).
- **HTTP.** Each application has its share of the threads, read-only tokens never take a
  writing one, the memory of requests in flight is bounded, a request that panics answers
  500, and a server that is full answers 503 with `Retry-After` instead of stalling.
- **PostgreSQL and key-value ports.** What sessions keep (prepared statements, portals, rows
  between two Execute) is bounded per session and per port; a client that stops reading its
  answers, or sends a message byte by byte, is disconnected; a transaction has a lifetime.
- **Backups and shutdown.** One backup at a time per database, S3 requests that hang are given
  up, files go to and from S3 in pieces, and a write that arrives while the server stops is
  refused (503 over HTTP, 57P01 over PostgreSQL: nothing was written, try again) instead of
  being acknowledged and lost.
### The key-value store in the database, and backups a setting cannot lose

- **The key-value store can live in the database**: `NUAGE_KV_STORAGE=database`, for every
  application of the server. `memory`, today's store, stays the default; any other value stops
  the start. The keys are kept in a tree of the application's own page file, written through
  the same log and group commit as its rows: they survive a restart, are encrypted and are in
  the backups, behind the same `/v1/kv`, the same commands and the same port. The store's
  executor runs unchanged on a scratch copy of the keys a command names, and what it changed
  is written as one log record: a list of commands, or `MULTI` ... `EXEC`, is one commit,
  with `KEYS`, `DBSIZE` or `FLUSHDB` inside it. A write is answered once it is on disk; a read
  takes no lock. Nothing is evicted (`NUAGE_KV_MB` is not used; a value is 64 MiB at most).
  Expiries are dates, so a TTL means the same after a restart, and expired keys leave the
  tree in batches in the background: a pass that stops at its limit (20,000 keys) is followed
  by the next one at once, on the same thread, until none is due (the writer lock is let go
  between two batches), so the removals keep up with any rate of expiries. A write the disk refuses is the server's storage error (`500` over HTTP, `-ERR
  storage: …` on the port), never "no such key".
- **`SCAN` answers page by page in the database**: `COUNT` entries at most (10 by default, as
  Redis), and a cursor for the next page, `0` after the last; a cursor stands for the last key
  of its page, so a whole scan returns every key that was there from start to end, even when
  the client deletes them as it goes (`ERR invalid cursor: this server does not know it …`
  for one it no longer knows). Each cursor is kept 10 minutes at least, whatever the other
  clients scan meanwhile (4 MiB of cursors at most for a store), and the numbers of each
  opening of a store start at a value of their own, below 2^53: a cursor given before a
  restart, or by an application deleted and made again, is refused, never taken for another
  client's page. `KEYS` answers at most 100,000 keys
  (16 MiB of them), else `ERR too many keys for KEYS (…): use SCAN, which answers page by
  page`: the store is bounded only by the disk, and no call builds the list of all its keys.
  In memory, both answer as before. Going back to
  `memory` leaves the keys in the database, found again when `database` comes back: nothing
  is dropped at start. Branches, SQL and the console's tables do not see the keys.
- **The figures say where the keys are**: `storage` (`memory` or `database`) in the `stats`
  of `GET /v1/kv` and in each database's `kv` in `/api/status`. In the database, `max_bytes`
  is 0 and `INFO` says `maxmemory:0` and `maxmemory_policy:noeviction`. A value too large
  answers `413` (`ERR` on the port): `the value is larger than the key-value store takes
  (NUAGE_KV_MB in memory, 64 MiB in the database)`. `openapi.json` describes `storage`, and
  the `500` every `/v1/kv` request may answer in the database. The startup log says
  `key-value stores are kept in each application's database`.
- **A database never writes over another database's backup.** Before every snapshot, the
  destination's `encryption.json` is compared with the data directory's (kind, salt and check
  value). A place that holds another database's backup is refused before anything is written
  or pruned there: `<place> holds the backup of another database (its encryption.json is not
  this one's): nothing was written there`, and the backup shows failing in the console and
  `/api/status`. A destination that is only ahead (two dynos overlapping) is never refused.
  Backups in clear carry no such identity.
- **Backup rounds run one at a time**: the upkeep's round and the console's **Back up now** no
  longer tear the snapshot being copied.
- **A bucket that does not exist is an error** (``GET …: the bucket `x` does not exist (HTTP
  404 NoSuchBucket)``), at startup and in every round, where it read as an empty backup. A
  missing object is still read as missing.
- **S3 requests have time limits**, counted from the last byte that went on the connection
  or came from it, once the request is signed: a request that gets no answer within 60
  seconds of its last byte (an upload has one more second for each 64 KiB that the system's
  send queue may still hold, 4 at most), an upload none of whose bytes leave for 60 seconds,
  or an answer that stops for 60 seconds fails with `… did not answer within 60 seconds`, `…
  stopped taking the upload for 60 seconds (N bytes sent, for a body of M)` or `… stopped
  answering for 60 seconds`. A bucket that hangs fails the round, which is tried again,
  instead of holding the backups, the stop or `/v1/files` without end. What the HTTP client
  holds in its own buffer is not counted as sent: a snapshot sent or a restore received is
  never cut while its bytes keep leaving or arriving.
- **An empty start is said.** When the data directory is empty and the backup holds nothing to
  restore, a `warn` event says `the data directory was empty and <place> holds no backup: this
  is a new, empty database`, and the server's log `… this is a NEW, EMPTY database. If this
  server had data, stop it now and check …`, naming the settings it read the destination from
  (`NUAGE_BACKUP_DIR`, `NUAGE_BACKUP2_S3_BUCKET and NUAGE_BACKUP2_S3_PREFIX`…). A registered
  application whose backup holds nothing gets a line of its own.
- **Nothing is acknowledged that the last backup lacks.** On `SIGTERM`, before its last
  checkpoint and backup, the server refuses every commit (`the database is stopping: nothing
  was written`: `500` over HTTP, `-ERR storage` on the key-value port) while the connections
  already open are still served: a write answered is in the last log segment sent, never
  after it on a disk about to be erased.
- **`NUAGE_RESTORE_REQUIRED=true` refuses it.** With nothing to restore, or no backup set, the
  server stops with exit status 1 and says what to check, before it creates a folder, a header
  or a page file and before anything is sent to a backup. A registered application whose
  directory is empty and whose backup holds nothing is not served either: it is listed as one
  that cannot be opened, and comes back once its backup is complete, or is deleted in the
  console. A new application starts empty. `true`, `1`, `yes`, `false`, `0` and `no` are read;
  any other value stops the start. Set it once a server on an erased disk (Heroku) holds data:
  it is off by default and not preset in `app.json`, since a first start has nothing to
  restore.
- **Documentation**: the READMEs, in English, French and Spanish, say where the key-value
  store lives and how to choose, how to change the backup destination on a disk that is not
  erased and on Heroku (moving them with a stop), and what `NUAGE_RESTORE_REQUIRED` does.
  `nuage.env.example` names every setting the server reads, and `app.json` offers the two new
  ones, empty. A test (`tests/docs.rs`) keeps the settings tables of `config.rs` and of the
  three READMEs, the example file and `app.json` in agreement, and the three READMEs with the
  same headings.
- **Rust API**: `Engine::open_existing` (an empty directory must be restored),
  `Engine::restore_required`, `EngineOptions::kv_in_database`, `BackupStatus::started_empty`,
  `S3Store::with_timeout`; `Config::restore_required`. For an application that embeds the
  engine: `EngineOptions` and `BackupStatus` have new public fields (build them with
  `..Default::default()`), and so has `BackupOptions` (`stuck_after`: build it with
  `BackupOptions { ..., ..BackupOptions::new(store) }`); a snapshot now refuses a destination
  that holds another database's backup; `S3Store::get` answers an error for a bucket that does
  not exist; `Engine::close` ends the backup rounds and refuses later ones. `Engine::open` is
  unchanged, and `Engine::backup_now` still waits for a round already running
  (`Engine::backup_now_within` gives up after a time, as the console's Back up now does).

### A second backup destination, kept in step (experimental)

This part is experimental: it works and is tested, but a third review found limits that are not
fixed yet, so it is not yet a safe way to move the backups to another place (move them with a
stop, as the README shows). Known limits:

- When the first destination cannot be read at a start and is taken out of the settings to start
  from the second, then put back later, the next start may restore the older history it holds
  and drop what was written meanwhile: empty it before putting it back.
- After the two are swapped, the new first destination gets no log until its whole snapshot is
  done; a stop in that time sends the last seconds to the other one only.
- Both destinations upload the same snapshot at the same time, each holding it whole in memory:
  the memory peak doubles at every start and every hour.
- A second destination slower than a checkpoint interval can miss log segments between two
  rounds and fall back to whole snapshots, with no error.
- An application that could not be opened is left out of `/api/status`, so the status can show
  both destinations complete while that application's backup is only in one.


- **Two places at once**: `NUAGE_BACKUP2_DIR`, or `NUAGE_BACKUP2_S3_BUCKET` with
  `_REGION`, `_ENDPOINT`, `_PREFIX`, `_ACCESS_KEY_ID` and `_SECRET_ACCESS_KEY` (else
  `AWS_*`), add a second destination. Each one gets the snapshots and the log segments with
  its own progress and its own lock, and the upkeep sends to each on a thread of its own: one
  that is slow or hangs (a network folder that never answers, a bucket that says nothing),
  the first as much as the second, never holds the other's rounds, the checkpoints or the
  stop. The log is kept on the disk for the first, and for a round to the second while it
  runs, however long it takes, up to the size of the page store (four times
  `checkpoint_wal_bytes` at least: a second that hangs never fills the disk); a second that
  missed segments no longer on the disk gets a whole snapshot before any further segment,
  never one after a hole. A round in which both are due copies the page store once; each
  copy has a name of its own, and a copy left by a process that stopped is removed at the next
  start. Every application backs up under `apps/<name>/` of both.
- **A round that does not end is a failure**: past `BackupOptions::stuck_after` (an hour, the
  default interval between two snapshots, so that a large snapshot on a slow line is not one),
  the status gives its destination the error `… a backup round has been running for N
  minutes and has not ended: the destination does not answer, or is very slow`, and an
  `error` event says it once, until the round ends. The console's Back up now waits 10
  seconds at most for a round already running to a destination, then says so (`… a backup
  round to it has been running for …: nothing more was sent, try again later`) instead of
  waiting behind a destination that does not answer.
- **Deleting an application waits for its backup rounds**: its database is closed (no round
  starts after it, and one that waited for its turn writes nothing), and each destination is
  emptied once the round running to it has ended, so that nothing of the deleted application
  is written there afterwards, and a new application of the same name never gets the old
  one's page store. The destinations are emptied at the same time; one that has not answered
  within 10 seconds is said, and its emptying goes on, the name staying taken until it ends.
  Creating an application asks every destination at once, 10 seconds at most, and neither
  creating nor deleting holds the other changes to the applications (tokens, websites,
  descriptions) while it waits for a destination.
- **A deletion that cannot empty a destination is said**: the console's answer and an `error`
  event name the destination that still holds the application's backup, and creating an
  application of that name is refused (`<place> still holds the backup of an application named
  `<name>`, deleted earlier: delete it there, or pick another name`) until it is gone there, so
  that a new application never starts with the deleted one's rows.
- **An empty data directory is restored from one destination, whole**: the one that reaches
  furthest in the log, the first on a tie, the second when the first holds nothing. Both are
  read at the same time. A destination that does not answer, whichever it is, stops the start,
  since it may be the one that reaches furthest: restoring the other would serve an older
  database and later mix the two histories. A second that has not answered 5 seconds after the
  first counts as not answering, so a second that hangs stops the start within seconds, not
  after a minute for each database. Two destinations that hold different databases stop it
  too. Nothing is created; the binary names the settings to remove to start from the other
  alone.
- **The status tells both**: `target` reads `A and B`, `last_ok` is true only while the last
  attempt of each succeeded, `last_error` names the second (`second destination (<place>):
  …`), and the last backup's time moves only once every destination has received a whole
  snapshot since the start, and then only while each one's last attempt succeeded: a
  destination just added shows no backup until it has one. Each destination's own figures are
  in `BackupStatus::destinations`, in `/api/status` (`backup.destinations`, and each
  database's `backup_destinations`: `target`, `last_at`, `last_ok`, `last_error`) and on the
  console's *Storage* page (`Last backup to <place>`). The startup line says where the backups
  go and how an empty disk is restored.
- **The stop** sends to both destinations of every application at the same time, on two
  threads: the first gets as long as it takes (`the first backup destination has not got
  everything after 20 seconds…: the stop waits for it`), the second 20 seconds at most (`the
  second backup destination did not get everything within 20 seconds: …`), so that neither
  takes the other's last seconds. A request still waiting on a destination that does not
  answer no longer keeps the process from ending.
- **Settings**: set alone, `NUAGE_BACKUP2_*` is the only destination. A `NUAGE_BACKUP2_S3_*`
  setting without `NUAGE_BACKUP2_S3_BUCKET` (or `NUAGE_BACKUP2_DIR`) stops the start, so that
  a bucket name mistyped is never a destination left out in silence. `NUAGE_BACKUP2_DIR` with
  `NUAGE_BACKUP2_S3_BUCKET`, or the two destinations naming the same place, stop the start.
  Without them, nothing changes: the backup store gets the same calls, in the same order.
- **Rust API**: `MirrorStore` (a pair of stores, `BackupStore::parts`, which
  `PrefixedStore` forwards), `Engine::backup_to` (one destination's round),
  `Engine::stop_writes`, `Engine::wait_for_backups`, `BackupOptions::stuck_after`, `BackupStatus::destinations` and `DestinationStatus`,
  `engine::backup::inspect` and `BackupInfo` (what a location holds, and how far it
  reaches), `BackupStatus::restored_from`; `Config::backups`.

## 0.4.7 (2026-11-16)

### Memory you can count on, and a steadier server

- **The right figures.** The memory shown is the one this server may use: its container's
  limit (cgroup v2 and v1, in a group of its own or not), else the machine's. What is used is
  the container's usage, or this process's where the host gives the limit and nothing else
  (a Heroku dyno): there, the dashboard said that everything was free. The swap is the
  container's; the swap of the whole machine it shares is no longer shown as its own.
  `NUAGE_MEMORY_MB` says the memory by hand. `/api/status`: `memory.used_bytes`, `limited`,
  `cache_budget_bytes`, `reliefs`.
- **One cache budget for all the applications** (`NUAGE_CACHE_MB`, by default a quarter of
  the memory), shared equally and shared again when an application is created or deleted.
  It was an eighth of the memory for each application: six of them could hold three quarters
  of it. `Engine::set_cache_bytes`, `cache_capacity`, `drop_cache`;
  `ServerOptions::cache_budget`.
- **The caches use the memory there is.** With `NUAGE_CACHE_MB=auto` the budget follows the
  memory of the server, whatever its size: a quarter of it at first; every ten seconds a
  thirty-second more while the caches are full and the memory in use would stay under 65 %
  once they have filled (up to six tenths of the memory), a thirty-second less past 78 %.
  Each application has what it holds plus an equal part of what is free
  (`memory::cache_shares`), given again every ten seconds: one busy application takes what
  five nearly empty ones leave, where equal parts kept it to a sixth. What the allocator keeps
  of memory freed since a burst goes back to the system when the caches want room.
  `memory::cache_move`, `ServerOptions::cache_ceiling`, `Engine::cache_used`; `/api/status`:
  `memory.cache_ceiling_bytes`.
- **A memory guard.** Every two seconds; past 85 % in use, the caches are emptied, their
  budget halved (16 MiB at least) and the freed memory returned to the system, while requests
  go on; for five minutes the budget does not grow again, and for an hour it stays under
  three quarters of the one that did not fit. Said in the event log and in the server's log.
- **The allocator** keeps to eight arenas on a server of 2 GiB or less: a quarter less
  memory held under load, for a few percent of throughput.
- **The key-value stores keep to a budget too**: with `NUAGE_KV_MB=auto`, all of them
  together hold an eighth of the memory at most; each has the smaller of its own limit and
  its equal part. `Kv::set_max_bytes`; `ServerOptions::kv_budget`.
- **Threads are bounded**: blocking work on four threads a core (16 to 64, less where the
  system allows few: a Heroku dyno has 256 in all), instead of up to 512; more requests wait
  their turn. PostgreSQL connections, a thread each, are limited
  (`NUAGE_PG_MAX_CONNECTIONS`, 100 by default); the next ones are told
  `too_many_connections` (53300).
- **The upkeep thread survives a failure**: a round that panics is reported, and the
  checkpoints and backups go on.
- The dashboard has a **Memory** card (used, free, of how much), with its details; the
  console's Server page shows the same.
- **Memory reads in gigabytes**: `0.45 GB free`, `0.05 GB / 0.50 GB` used (a gigabyte of
  memory is 1024³ bytes, as memory is sold: a 512 MB dyno shows `0.50 GB`), on the dashboard
  and on the console's Server page; the caches, smaller, in megabytes of the same base. The
  dashboard writes sizes in the units of its language: `Go`, `Mo`, `ko` in French.

### Faster

Measured with `cargo run --release -p nuage --example bench` (two new lines), before (0.4.6)
and after, run in turn on the same machine (4 cores, busy with other builds; medians of three
runs):

| | 0.4.6 | 0.4.7 |
|---|---|---|
| three pages of 200 rows in one `/v1/batch` | 2.91 ms | **2.07 ms** (−29 %) |
| 1,000 rows of `db.raw(...)` (`/v1/fetch`) | 12.46 ms | **10.58 ms** (−15 %) |

- **`/v1/batch` and `db.raw(...)` answer straight as their text** (Memoire's
  `wire::rows_to_vec`), as `/v1/fetch` and `/v1/sql` already did, instead of a JSON tree that
  `json!` then copied whole (for a batch, each statement's rows, then the list of them) before
  it was serialized and dropped. The same bytes, tested against the tree they replace. Writing
  the answer alone: 1,000 rows in 0.32 ms instead of 1.50 ms, a batch of three times 1,000 rows
  in 1.01 ms instead of 6.07 ms.
- The bench measures both.

## 0.4.6 (2026-11-15)

### The dashboard shows what an application keeps besides its tables

- Each application's card of `/app`, and its details, show its **files** (how many, and their
  size in the bucket) and its **key-value store** (keys, memory), next to its tables, rows and
  size: an application whose database is small but which keeps gigabytes of files no longer
  looks empty. In English, French and Spanish.
- `/api/status` gives `files` (`{"count", "bytes"}`) for each application, next to `kv`. The
  files are counted in the background, by one listing of the application's folder, at most
  every two minutes while the status is watched (and again after an upload link or a
  deletion): the status itself never waits for the bucket. `files` is `null` without a bucket,
  or until the first count is back.

## 0.4.5 (2026-11-15)

### The key-value store has names of its own

- The key-value store is called what it is, everywhere: the setting of its port is
  **`NUAGE_KV_PORT`** (and `NUAGE_KV_BIND`), next to `NUAGE_KV_MB`; in Rust, `Server::listen_kv`
  and `KvOptions`. `NUAGE_REDIS_PORT`, `NUAGE_REDIS_BIND`, `listen_redis` and `RedisOptions`,
  which 0.4.4 had for a few hours, are gone. Nothing else changes: `/v1/kv`, the commands, and
  the port's wire (RESP 2 and 3, the one Redis clients speak, so `redis-cli` and every
  language's Redis client still connect as they are).
- The READMEs, `openapi.json`, `nuage.env.example` and the logs describe the store by what it
  does (a cache, counters, locks) rather than by another product's name.

## 0.4.4 (2026-11-15)

### A key-value store

- **`/v1/kv`**: each application has a key-value store in memory, next to its database:
  values with an expiry, counters, locks, a cache in front of anything slow. `GET`, `PUT`
  (`?ttl=`, `&nx`, `&xx`, `&keepttl`) and `DELETE /v1/kv/<key>` read, write and delete a value
  as its bytes; `POST /v1/kv/<key>?incr` adds to a counter (`&ttl=` is the expiry of a counter
  it creates: a rate limit in one request), `?expire=` and `?persist` change an expiry;
  `GET /v1/kv` lists the keys and gives the figures; `POST /v1/kv` takes the commands of Redis
  as JSON, one or several in one round trip. A read-only token reads. Nothing touches the
  disk: a restart empties it.
- **The Redis protocol** (`NUAGE_REDIS_PORT=6379`, RESP2 and RESP3): every language's Redis
  client connects as is, a token of the application as its password
  (`redis://default:<token>@host:6379`); with `NUAGE_TLS_CERT` and `NUAGE_TLS_KEY` the same
  port also answers TLS (`rediss://`). Strings and counters (`GET`, `SET` with `EX`, `PX`,
  `NX`, `XX`, `KEEPTTL`, `GET`; `SETNX`, `SETEX`, `GETSET`, `GETDEL`, `GETEX`, `MGET`, `MSET`,
  `APPEND`, `STRLEN`, `INCR`, `DECR`, `INCRBY`, `DECRBY`), keys (`DEL`, `EXISTS`, `EXPIRE`,
  `PEXPIRE`, `TTL`, `PTTL`, `PERSIST`, `TYPE`, `KEYS`, `SCAN`, `DBSIZE`, `FLUSHDB`), `PING`,
  `INFO`, pipelines, and `MULTI` ... `EXEC` (the commands run as one). Tried with `redis-cli`
  and redis-py. Lists, hashes, sets and pub/sub are not there.
- Memory is bounded for each application (`NUAGE_KV_MB`, by default a sixteenth of the memory,
  4 to 256 MiB): past the limit the keys that expired go first, then the least recently used
  ones. `/api/status` gives the figures of each store (keys, bytes, hits, misses, evictions).
- `nuage::kv::Kv` is the store itself, for an application that embeds the engine; Memoire's
  `NuageKv` (0.2.4) is its client: `db.kv()`, `set_for`, `incr_by`, `set_if_absent`,
  `remember`.

### Faster

Measured with `cargo run --release -p nuage --example bench` before (0.4.3) and after, on the
same idle machine (4 cores, 20 000 rows, encrypted, the client and the server on one machine):

| | 0.4.3 | 0.4.4 |
|---|---|---|
| reads by key, 32 clients | 44 300 /s | **89 900 /s** |
| a row by key (Memoire's client) | 0.151 ms | 0.094 ms |
| a row by a unique column | 0.177 ms | 0.112 ms |
| a page of 20 rows | 0.441 ms | 0.241 ms |
| a page of 20 rows, `/v1/sql` | 0.307 ms | 0.177 ms |
| the same, gzip | 0.353 ms | 0.214 ms |
| a durable update | 0.53 ms | 0.48 ms |

- **Reads run where they are.** A read served from the page cache takes a few microseconds;
  handing it to another thread and waiting for its answer cost more than the read. A read now
  runs on its connection's own task while reads of its shape (the same table, the same
  clauses) stay short; a shape that turns out slow (a scan, a cold disk) goes to the blocking
  pool, where it holds up nobody, and comes back when it is short again. Writes still go to the
  pool: they wait for the disk.
- **Answers are written straight as their text**, for `/v1/fetch` (Memoire 0.2.4's
  `wire::rows_to_vec`) and `/v1/sql`, instead of as a JSON tree built, serialized and dropped
  (for `/v1/sql`, one map per row, each column name copied for each value). The same answers:
  tested against the JSON they replace.
- **gzip reuses its compressor**: making one for each answer allocated and cleared a few
  hundred kilobytes, more work than compressing a page of rows.
- **A token is checked with two SHA-256 instead of two for each token of each application**:
  digests are compared as they are (every byte, so the time taken tells nothing).
- The server is built on Memoire 0.2.4 (it was on a revision before 0.2.2): statements are
  read and written without copying what they build.
- The bench measures the key-value store too: 144 000 reads/s over HTTP with 32 clients, a
  read in 0.07 ms.

## 0.4.3 (2026-11-15)

### Files, in a bucket, through signed links

- **`/v1/files`**: each application keeps files of any size (map tiles, photos, archives of
  several gigabytes) in an S3-compatible bucket (Cloudflare R2, AWS S3, MinIO...), in a folder of
  its own. The server lists them (`GET /v1/files`, `?prefix=`) and signs the links: a download
  (`GET /v1/files/<name>`, a `307` to the bucket, `?link` for the link as JSON, `?download=` for
  a file name), an upload (`POST /v1/files/<name>`, then `PUT` the bytes to the link), and it
  deletes them (`DELETE`). **The bytes never go through the server**: a Heroku dyno hands out
  terabytes, and a download resumes where it stopped (`Range`). A read-only token lists and
  downloads; uploading and deleting take a read-write token.
- Set with `NUAGE_FILES_S3_BUCKET`, `NUAGE_FILES_S3_ENDPOINT`, `NUAGE_FILES_S3_REGION` (`auto`
  on R2), `NUAGE_FILES_S3_PREFIX` (`files/`), `NUAGE_FILES_S3_ACCESS_KEY_ID`,
  `NUAGE_FILES_S3_SECRET_ACCESS_KEY` and `NUAGE_FILES_LINK_MINUTES` (60). `/v1/info` says
  `"files": true` when the server keeps files; without a bucket, `/v1/files` answers `501`.
- The S3 client signs links (SigV4 in the query string, checked against the example of the AWS
  documentation) and reads the size, date and ETag of the objects it lists.
- `openapi.json` describes `/v1/files`; the READMEs (English, French, Spanish) have a **Files**
  section, with the setup of Cloudflare R2.

## 0.4.2 (2026-11-15)

### Install on any computer, backups where you choose

- `install.sh` installs on **macOS** too (Apple silicon, Intel): a launchd daemon started with
  the Mac and run as the person who ran `sudo`, the settings in
  `/usr/local/etc/nuage/nuage.env`, the data in `/usr/local/var/nuage`, the log in
  `/usr/local/var/log/nuage.log`.
- `install.ps1` installs on **Windows** 10, 11 and Server, from an administrator PowerShell
  (`irm …/install.ps1 | iex`): `nuage.exe` in `C:\Program Files\Nuage`, the data and the
  settings in `C:\ProgramData\Nuage`, readable by administrators only, a scheduled task that
  starts it with Windows and restarts it, a firewall rule for the local network.
- **The backups are chosen at install**: a folder on another disk (`NUAGE_BACKUP_DIR`), S3-
  compatible storage (`NUAGE_BACKUP_S3_*`) or none (`NUAGE_BACKUP=none`), given in the command
  or asked in the terminal; written in the settings file, kept on upgrades, changed by running
  the installer again with another option. The installer makes only the last folder (an
  external disk that is not plugged in is not replaced by a folder on the computer's own disk)
  and warns when the folder is on the data's disk. `uninstall` and `purge` never delete the
  backups.
- The installers generate `NUAGE_ADMIN_TOKEN` and print the `nuage apps create` line.
- `nuage --env-file <file>` (or `NUAGE_ENV_FILE`): the settings from a file of `KEY=value`
  lines (comments, `export`, quotes, Windows line ends and byte order mark accepted); the
  environment wins over the file. The macOS and Windows services start the server so.
- At startup the server warns when `NUAGE_BACKUP_DIR` is on the same disk as the data.
- `nuage --help` lists the commands.
- CI: the installers run end to end on Linux, macOS and Windows (service, health, first backup
  in the folder, `nuage apps create`, upgrade, uninstall, purge).

### Create an application in one command

- `/api/apps`, the management API: `POST /api/apps {"name", "description"}` creates an
  application, with its own encrypted database, and answers its first token and the two lines
  to paste in its configuration (`env`: `NUAGE_URL`, `NUAGE_TOKEN`). `GET /api/apps` and
  `GET /api/apps/{name}` show them, `POST /api/apps/{name}/tokens` makes another token
  (`{"read_only": true}` for a website), `DELETE /api/apps/{name}/tokens/{id}` revokes one.
  JSON refusals that say what to do (`401`, `403`, `400`, `404`, `409`). Deleting an
  application stays in the console.
- It opens with `NUAGE_ADMIN_TOKEN`, a secret of its own (32 characters at least, `nuage
  genkey`; a shorter one stops the server at startup), compared in constant time. An
  application's token, `NUAGE_TOKEN` included, never opens it. Without it, the API is off.
- `nuage apps create <name> [description]` and `nuage apps list`: the same from a terminal.
  On the server's computer they need nothing else (`sudo nuage apps create shop`): the token
  and the port come from the installer's settings file, and the address shown is its
  `SITE_URL` when it has one; from anywhere else, `NUAGE_URL` and `NUAGE_ADMIN_TOKEN`.
- A name already taken answers `409` with `kind: unique_violation`, which Memoire's
  `NuageAdmin` reads as `Error::UniqueViolation`.
- In `/v1/openapi.json`, the READMEs, `nuage.env.example` and `app.json`.

### The dashboard's cards open

- Every card of `/app` opens its details, live: the requests (the last minute larger, its
  peak and average, each application), the latency and the connections (each application,
  its last connection, the PostgreSQL port), each application (requests, latency, tables,
  rows, sizes, tokens, websites, branches, last connection, recent events, a link to the
  console), each service, the storage (with the memory and the swap), the log and the
  backups; with a sentence that says what each figure means. A sheet from the bottom on a
  phone, a window on a computer; it closes with ✕, Escape or a tap outside.
- `/api/status` gives `postgresql` (port, TLS).

## 0.4.1 (2026-11-14)

### Faster

Measured with `examples/sql_bench.rs` (5,000 rows, medians of three runs), before and
after:

- A row read is decoded into a vector sized once, in a plain loop (it grew value by value
  through an iterator adapter that knows no size). With the next change, a scan of two
  columns (`SELECT id, joue_le FROM main`) takes 0.98 ms instead of 2.11 ms (−54 %), an
  unindexed filter 1.68 ms instead of 2.54 ms (−34 %).
- Plain columns asked in the table's order, half of them or more, are moved to their place
  in each row's own vector, which is then cut, instead of being copied into a new vector
  for every row.
- Rows read by key (an index, `IN (...)`, a subquery) are decoded where they are stored,
  not copied out first, and their keys are built in one buffer, sized once: an index
  matching a third of the table 1.07 ms instead of 1.63 ms (−34 %), `IN (subquery)` over
  every row 8.8 ms instead of 11.6 ms (−24 %), a page of 20 keys by `IN` 24 µs instead of
  30 µs (−20 %).
- JSON answers of the HTTP API are written straight into their buffer
  (`serde_json::to_vec`) instead of through `fmt::Display`, the same bytes: half the time to
  encode a page of 20 rows (6.6 µs instead of 13.5 µs).
- Opening a database after a crash: the records of the log the page store already holds
  are checked as before but not copied out (opening a log of 20,000 commits, most of them
  written to the page store already: 37 ms instead of 76 ms).
- The release build (the `nuage` server, Docker, Heroku) is optimized across crates in one
  code generation unit (`lto = "fat"`, `codegen-units = 1`): Memoire's decoding of each value
  is inlined in the engine. ORDER BY ... LIMIT 20 over the table 1.37 ms instead of 2.07 ms
  (−34 %, with the changes above); the binary is 11.1 MB instead of 14.8 MB. The build takes
  longer (about a minute more).

### Its own page store

- The tables now live in a page file written by Nuage DB itself (`nuage.db`), not in a
  redb file: B-trees of 4 KiB pages, copy-on-write, a CRC-32 on each node checked at every
  read, the prefix the keys of a node share stored once, a node of several pages for a key
  or a value larger than a page.
- A commit changes nodes in memory only (the write-ahead log makes it durable); a
  checkpoint writes the changed nodes to free pages, then a header in the slot the previous
  one does not use: a crash at any point leaves the previous header and all it reaches.
  Changed nodes are also written out as soon as they outweigh a quarter of the cache.
- A reader keeps the root it started with and sees the data as it was, without a lock or a
  read transaction; a page is reused once no header and no reader reaches it. The list of
  free pages is not stored: opening the file walks its branches, so a crash can neither
  leak a page nor hand one out twice.
- Compaction rewrites the file packed, in key order, and reads the copy back before it
  takes the place of the file. The integrity check reads every page: checksums, order of
  the keys, sizes, no page used twice; it no longer waits for readers.
- Encryption is the same (XTS-AES-256, one data unit per page, headers included), and the
  blocks of a page are now encrypted in one call to AES.
- **Coming from 0.4**: a data directory or a backup whose pages are a redb file
  (`nuage.redb`) is imported the first time it is opened, encrypted as it was. The new
  file is read back and compared with the old one, entry by entry, before it takes its
  place: a difference stops the opening and leaves the old file as it was
  (`Engine::imported` says what was imported; the server writes it, and the tables and
  rows of each application, in its startup log, and names an application that could not
  be opened). The old
  file is kept as `nuage.redb.imported`, and a snapshot of this version follows in the
  backup (opening does not wait for it). Before that snapshot, the backup of the earlier
  version is copied whole under `before-import/` of the backup location, where nothing
  prunes it (a server's applications at `before-import/apps/<name>/`: `before-import`
  taken as the backup location has the shape of the location itself, and the earlier
  version started on it finds every application). The database as that version left it
  can be restored from there, by that version or by this one. A backup set aside by an
  earlier try gives way when that version has run again since. This is the `import-redb` Cargo feature (on by default: the server has it), the
  only remaining use of redb: an application that embeds the engine (`default-features =
  false`, with or without `s3`) compiles no redb at all, and asks for the feature if it has
  data of those versions.
  `tests/legacy.rs` opens data directories and backups written by 0.4.0, in clear and
  encrypted, closed normally or left by a crash.
- Snapshots in a backup are named `snapshots/<lsn>.db`.

### Writers at the same time

- The log is no longer synced under the writer lock. A commit is appended to the log and
  applied in memory in its turn, then waits for the log to be on disk before it returns;
  one `fsync` covers every commit appended before it started, so commits made at the same
  time share it.
- Nothing rests on a commit a crash could still undo: plain reads see the last commit that
  is on disk (and never wait for one being written); a transaction that may write goes by
  the latest commits, and each of its answers waits for them to be on disk.
- A SQL script that writes (`POST /v1/sql`, the PostgreSQL protocol outside `BEGIN`,
  `Embedded::sql`) takes its turn from its first statement to its commit instead of running
  as an optimistic transaction retried on a conflict: writers on the same table used to
  collide, wait and, with enough of them, fail with a conflict. A batch (`POST /v1/batch`,
  `Embedded::batch`) that writes takes its turn the same way. Transactions opened by the
  application (`BEGIN`, `db.begin()`) stay optimistic.
- **Fixed**: a transaction could write over a commit that landed between its beginning and
  its first read of the table (the conflict was looked for from that first read, the data
  was as of the beginning). The conflict is now looked for from its snapshot.
- **Fixed**: a row too large for the page store was refused after it had been written to
  the log; it is refused before.
- When the disk fails. A record the log could not write whole is cut from it (the records
  appended after it used to be lost with it at the next start), and so is one that could
  not be applied. A `fsync` of the log that fails is not tried again on the same file:
  commits are refused until the database is opened again, since the system reports such an
  error once and a later `fsync` that succeeds proves nothing. A commit that is in the log
  and applied is no longer answered with an error because writing the page store early
  (much was changed since the last checkpoint) failed. Commits missing in the middle of the
  log are told by an event at opening. Encrypted, a record cut from the log is followed by
  a new segment, under a new key: the number the record had is never sealed twice under
  one key.
- **Fixed**: a filter whose index names a column twice (`CREATE INDEX i ON t (a, a)`) left
  a condition on another column unchecked, for reads, counts, updates and deletes; a
  `LIMIT` cut the rows an aggregate inside an expression counts (`count(*) + 1`) on a
  table larger than what is read at once.
- When the server stops (`SIGTERM`), every application is checkpointed and what it wrote
  since goes to the backup, not the server's own database alone: on a disk that does not
  outlive the process, an application's last seconds of writes were lost at each restart.
- With one snapshot kept (`keep_snapshots: 1`), a snapshot at the same place in the log as
  the one before it could be pruned in its place.
- A long log is replayed without keeping everything it changed in memory: past the same
  limit as for commits, the page store is written on the way.
- The page cache's clock kept a place for every page rewritten at a checkpoint while the
  cache was not full: it grew slowly for as long as the process ran. It is now bounded by
  the pages held.

| `INSERT` with `fsync`, one commit each (`examples/sql_bench.rs`) | Before | After |
|---|---:|---:|
| 1 writer | 4,500 /s | 6,000 /s |
| 8 writers | fails (conflict) | 14,000 /s |
| 32 writers | fails (conflict) | 24,000 /s |

### A lighter protocol

- A statement of Memoire's client (`NuageDb`) no longer describes its tables each time: the
  server says in `/v1/info` (`schemaRefs`) that it keeps schemas by reference, the client
  sends each schema whole once, then a short reference. Describing and reading the schema
  was more than half of the work of a short request, on both sides. A client or a server
  that does not know references works as before (Memoire pinned to `8f7e0cb`).
- A reference is the table's name and half a SHA-256 of its whole description: it names
  one schema, and no client of the server (the holder of a read-only token of another
  application, say) can describe another schema that answers to it.

| Server and client on one machine, encrypted, `fsync` (`examples/bench.rs`) | Before | After |
|---|---:|---:|
| Read by id (p50) | 0.21 ms | 0.12 ms |
| Read by a unique column (p50) | 0.27 ms | 0.19 ms |
| A page of 20 rows through an index (p50) | 0.59 ms | 0.39 ms |
| `POST /v1/sql`, a page of 20 rows (p50) | 0.70 ms | 0.40 ms |
| Reads by id, 32 clients | 15,000 /s | 42,000 /s |

### Faster reads and writes

- A SQL text already parsed is kept (512 of them): applications send the same statements
  with other parameters.
- Rows found by the primary key, or by an index that carries the whole filter, no longer
  go through the evaluator again when they hold exactly the values looked up; a `SELECT`
  of plain columns of one table is answered from the rows read, with no table built in
  memory (`tests/sql.rs` compares both answers on 36 kinds of statements).
- Only the columns a `SELECT` reads are decoded: a long text or a JSON nobody asks for is
  skipped in the stored row.
- Scans and index lookups lend keys and values where they are instead of copying each;
  `COUNT(*)` by an index keeps no key.
- The catalog entry of a table is read in place and found by the table's name, once per
  statement; a table's metadata is shared instead of copied at each write, and the types
  of its columns are worked out once.
- A log record is built, encrypted and framed in one buffer, with a CRC-32 computed eight
  bytes at a time.

| 5,000 rows, embedded (`examples/sql_bench.rs`) | Before | After |
|---|---:|---:|
| `INSERT` in a transaction (per row) | 35 µs | 16 µs |
| `INSERT`, one commit per row | 62 µs | 15 µs |
| `UPDATE … WHERE id = ?`, one commit each | 57 µs | 19 µs |
| `DELETE … WHERE id = ?`, one commit each | 48 µs | 14 µs |
| `SELECT … WHERE id = ?` (primary key) | 9.6 µs | 4.3 µs |
| `SELECT count(*)` | 3.8 µs | 1.5 µs |
| `SELECT count(*) WHERE indexed = ?` (1/3 of the rows) | 570 µs | 8 µs |
| `SELECT id, date WHERE indexed = ?` (1,667 rows) | 3.4 ms | 1.5 ms |
| `SELECT id, date` (the whole table) | 5.7 ms | 1.6 ms |
| A filter no index answers (the whole table read) | 4.0 ms | 1.9 ms |
| `ORDER BY … LIMIT 20` | 4.1 ms | 1.7 ms |
| `WHERE id IN (subquery)`, 5,000 keys | 15 ms | 9.5 ms |
| `SELECT … WHERE id IN (20 keys)` | 44 µs | 23 µs |

Commits are measured without `fsync` (the log is written, not synced): with it, the disk
sets the time of a commit.

### Faster short statements

- Each table's catalog entry is parsed once and kept, keyed by its stored bytes (the same
  bytes always describe the same table, on every branch and in every transaction), with
  its `'static` schema. Every statement used to parse the catalog JSON of its tables, then
  serialize it again to look the schema up: most of the cost of a short statement.
- `COUNT(*)` whose filter is equalities pinning exactly the columns of an index is counted
  from the index, without reading the rows.
- `examples/sql_bench.rs`: embedded SQL timings (`cargo run --release -p nuage
  --no-default-features --example sql_bench -- 5000`).

| 5,000 rows, embedded | Before | After |
|---|---:|---:|
| `INSERT` in a transaction (per row) | 73 µs | 32 µs |
| `SELECT … WHERE id = ?` (primary key) | 37 µs | 8.5 µs |
| `SELECT count(*)` | 29.6 µs | 3.6 µs |
| `SELECT count(*) WHERE indexed = ?` (1/3 of the rows) | 2.73 ms | 0.43 ms |
| `SELECT … WHERE id IN (20 keys)` | 69 µs | 42 µs |

Scans (about 1 µs per row) and subqueries are unchanged.

### SQL in an embedded transaction

- `EmbeddedTransaction::sql(sql, params)`: SQL run inside a transaction opened with
  `Embedded::begin_now`. It reads its own writes, others see nothing before `commit_now`,
  and `rollback_now` (or dropping it) undoes it all: read, decide, then write, atomically.

### The embedded engine in pure Rust

- New Cargo features `server` and `s3` (both on by default, with `site`): without them
  (`default-features = false`), Nuage DB is its embedded engine alone, with no network
  stack and no C or assembly. Its dependency tree has no `ring`, `cc`, `rustls`, `hyper` or
  `tokio`.
- Cryptography from RustCrypto instead of `ring`: AES-256-GCM (`aes-gcm`), HKDF-SHA256
  (`hkdf`), SHA-256 and HMAC (`sha2`, `hmac`), in a new `nuage::hash` module. The outputs are
  the same: databases and backups written by earlier versions open as they are (tested
  against values computed with `ring`, and an encrypted database and backup written by the
  previous version). `ring` remains only as rustls's provider, under `s3` and `server`.
- `nuage::config::engine_from_vars`: the data directory and the engine settings (encryption,
  cache, backups) from variables, without the server. `config::from_vars` builds on it
  (feature `server`). Without `s3`, `NUAGE_BACKUP_S3_BUCKET` is refused rather than ignored.
- Memoire pinned to `074fbde` (its `nuage-wire` feature: the protocol without the client).

### PostgreSQL applications, as they are written

- `SELECT ... FOR UPDATE` (`FOR NO KEY UPDATE`, `FOR SHARE`, `FOR KEY SHARE`, `OF t`,
  `NOWAIT`, `SKIP LOCKED`) is accepted: a transaction already fails at its commit (`40001`)
  when another one changed a table it read.
- `pg_advisory_lock`, `pg_advisory_xact_lock`, their `_shared` and `try_` forms,
  `pg_advisory_unlock`, and `hashtext`/`hashtextextended` (a stable 64-bit key).
- `jsonb_array_elements_text` (and `json_`, and the non-`_text` forms) in a SELECT without
  FROM: `x NOT IN (SELECT jsonb_array_elements_text($1::jsonb)::bigint)` passes a list as one
  JSON parameter.
- A text written by a model into a column of numbers or dates is stored as the column's
  type, as in PostgreSQL (`'48.86'` into a `DOUBLE PRECISION`). Before, a model that writes
  decimals as exact text left text among the numbers, and from that one row on every
  comparison on the column failed (`cannot compare text with f64`).
- `INTERVAL '1 day 2 hours'`, added to or taken from a date or a timestamp (years and months
  on the calendar); `extract(epoch FROM x)`; typed literals `DATE '...'`, `TIMESTAMP '...'`;
  `bool_and`, `bool_or`, `every`. A date compared with a timestamp is the date at midnight
  (it was never equal, less nor greater).
- A `DOUBLE` sent to `/v1/sql` arrives bit for bit (serde_json's `float_roundtrip`): a
  latitude copied from PostgreSQL was read one ULP away.
- **Fixed**: inside `BEGIN`, a driver that prepares its statements (most do) ran an
  `INSERT`, `UPDATE` or `DELETE ... RETURNING` once more than asked: the columns of a
  prepared statement are found by a run with its parameters `NULL`, and in an open
  transaction what that run wrote stayed there (`UPDATE t SET n = n + 1 RETURNING n` added
  2). That run is now taken back.

### Dark theme

- The console has a real dark theme (deep night blue, sky-blue accents, Nuage DB's
  gradient), and a **Light · Dark · Auto** switch next to the languages: the choice is kept (a
  cookie), and Auto follows the device. Before, the dark colours only came with a dark device.
- The website has the same switch (☀ ☾ A): the choice stays in the browser (no cookie), and a
  small script applies it before the page paints.

### Languages, in the same spirit

- English, French, Spanish **or Auto** (the browser's language), as a switch like the theme's,
  in the console and on the website; the choice is kept (the console's cookie, the browser's
  storage on the website, which sets no cookie). On the website, `/` and the pages without a
  language still go to the browser's language, unless a language was chosen: the redirect says
  `lang=auto`, and the page moves to the kept one.

## 0.4.0 (2026-11-13)

### Does my connection work?

- `GET /v1/ping`: the application the token opens, its access (read-write or read-only),
  branch and tables, in one sentence; the 401 says whether the token is missing or opens
  nothing, and where to find one.
- `nuage check <url> <token>`: the same from any machine, with what to check when the server
  does not answer.
- A PostgreSQL login gets the same sentence as a notice (psql prints it).
- The console shows each application's last connection (when, HTTP API, SQL over HTTP or
  PostgreSQL, which client, from where), or that it waits for a first one with the command to
  test; `/api/status` gives `last_connection`. Each new token comes with its test command.

### PostgreSQL protocol: every language's driver

- `NUAGE_PG_PORT` (`5432`): Nuage DB speaks version 3 of PostgreSQL's protocol. psql,
  psycopg 2 and 3, SQLAlchemy, node-postgres, Postgres.js, pgx, database/sql, JDBC, PDO, the
  pg gem, tokio-postgres, Npgsql and everything on libpq connect as is: any user name, a token
  of an application as the password, the database name picks a branch.
- The simple protocol (several statements, one transaction) and the extended one (prepared
  statements, `$1` parameters, text and binary formats); `BEGIN` ... `COMMIT` held across
  messages; `SAVEPOINT`, `ROLLBACK TO`, `RELEASE`; PostgreSQL's SQLSTATE codes; read-only
  tokens read only.
- Types of parameters and result columns come from the columns of the tables (`id = $1`).
- The questions drivers ask (`SET`, `SHOW`, `version()`, `current_schema()`, catalogs) get
  PostgreSQL's answers.
- TLS: `NUAGE_TLS_CERT` and `NUAGE_TLS_KEY`; `NUAGE_PG_BIND`. `Server::listen_pg`,
  `nuage::PgOptions`, `nuage::tls_config`, `Server::new_app_read_only_token`.
- The installer turns it on (port 5432, the firewall), with the domain's certificate copied
  from Caddy every day; Docker and Compose publish 5432; the console shows each
  application's PostgreSQL address.
- `clients/postgres/`: an example per driver, all run in CI.


### Every language

- `clients/`: a complete example for curl, JavaScript, TypeScript, Python, PHP, Go, Ruby,
  Java, Kotlin, C#, Swift, Dart (Flutter), Elixir, Rust, C and Perl, each with a `sql(query, params)` function to copy; `clients/test.sh`
  runs them all against a server, in CI.
- `GET /v1/openapi.json`: the OpenAPI 3.1 description of `/v1/sql`, public, to generate a
  client in any other language.
- The console's **Connect** section shows the request in each language, with the server's
  address.

## 0.3.0 (2026-11-13)

### Install on any server

- `install.sh`: `curl -fsSL https://raw.githubusercontent.com/maxlestage/Nuage/master/install.sh | sudo bash`
  installs Nuage DB on a Linux server (x86_64 or ARM64): the static binary (checked with its
  sha256; else built from source), swap when the server has none (the size of the memory, 1
  to 4 GiB, `vm.swappiness=10`), a `nuage` system user, `/var/lib/nuage`,
  `/etc/nuage/nuage.env` with a generated key, token and password (kept on upgrades), a
  hardened systemd service, the firewall (ufw, firewalld), and with `NUAGE_DOMAIN` HTTPS
  through Caddy. `uninstall` and `purge` remove it.
- Releases: each `v*` tag publishes the binary for Linux (static, musl, x86_64 and ARM64),
  macOS (ARM64, x86_64) and Windows, with their sha256.
- `docker-compose.yml`.
- `NUAGE_BIND`: the address to listen on (`127.0.0.1` behind a proxy); `nuage --version`.
- The console's cookies are `Secure` over HTTPS and on `localhost`; a server reached in plain
  HTTP (just installed, by its IP) can log in, and its login page warns that the password
  travels in clear.

### Memory

- `NUAGE_CACHE_MB=auto` (the default): each application's page cache is an eighth of the
  memory, 8 to 512 MiB (it was 64 MiB), the container's limit included.
- The console's *Server* page and `/api/status` (`memory`) show the memory Nuage DB uses, the
  free memory, the swap and the cache of each application.

### Documentation

- Nuage DB is documented on its own: the references to another project are gone.


### Encryption at rest

- Everything Nuage DB stores is encrypted (AES-256, HKDF-SHA256, Argon2id): the page store with XTS-AES-256 (a
  storage backend of redb), each write-ahead log record with AES-256-GCM (a key per segment,
  from a random salt; the LSN as nonce), and the backups, copies of both.
- `NUAGE_ENCRYPTION_KEY`: a 32-byte key (64 hex digits or base64; `nuage genkey`) or a
  passphrase (Argon2id, 64 MiB, 3 passes). Each data directory has a header
  (`encryption.json`: salt, check value, never the key), copied to the backup; a wrong key is
  refused at startup.
- **The `nuage` binary requires `NUAGE_ENCRYPTION_KEY`.** A database or a backup stored in
  clear is encrypted when it is opened with a key, and the backup in clear is replaced.
- `EngineOptions::encryption` and `nuage::Encryption` for the embedded mode;
  `Db::from_env()` reads `NUAGE_ENCRYPTION_KEY`.

### Several applications

- One server, several applications, each with a database of its own (directory, keys,
  backups under `apps/<name>/`) and tokens of its own (only their SHA-256 digests are kept).
  The token sent on `/v1` picks the database; transactions belong to their application.
- The first application is the server's own database (`NUAGE_NAME`, `NUAGE_TOKEN`): existing
  deployments keep their data. The list of applications lives in its metadata (logged,
  encrypted, backed up, restored first).
- `Server::create_app`, `new_app_token`, `revoke_app_token`, `delete_app`, `apps`,
  `app_engine`; `nuage::PrefixedStore`.
- `/api/status`: every application for a console session, its own for an application's token,
  each with its requests, latency, tables, rows, size, branches and encryption; `encryption`
  and `applications` at the top; `log` events name their application.

### Console in three languages

- The console (`/admin`) in English, French and Spanish: the browser's language
  (`Accept-Language`), or the EN · FR · ES links of every page (a cookie); decimal commas in
  French and Spanish. A text without its translation stops debug builds and the tests.

### SQL

- Full SQL (`POST /v1/sql`, the console's Query tab, `Embedded::sql`): `SELECT` with joins
  (`JOIN`, `LEFT JOIN`, `CROSS JOIN`, `USING`), `GROUP BY`/`HAVING`, `UNION`/`INTERSECT`/`EXCEPT`,
  subqueries (`IN`, `EXISTS`, scalar, correlated, derived tables), `CASE`, `CAST`, `||`, `%`,
  `ILIKE`, `IS DISTINCT FROM`, aggregates and some sixty scalar functions; `INSERT` with
  `ON CONFLICT`, `OR IGNORE`, `REPLACE`, `RETURNING`, `INSERT ... SELECT`; `UPDATE` and `DELETE`
  with any expression and `RETURNING`; `CREATE TABLE` (PostgreSQL, MySQL and SQLite types,
  `DEFAULT`, `REFERENCES`, `UNIQUE (a, b)`), `CREATE TABLE AS`, `CREATE INDEX` on existing
  rows, `DROP INDEX`, `ALTER TABLE ADD COLUMN`, `EXPLAIN`; several statements in one
  transaction; `?`, `?N` and `$N` parameters.
- What Memoire's statements express runs as one of them (indexes, early stop); the rest is
  computed by the SQL layer on the rows the indexes found, with hash joins.
- The engine adds indexes to tables that have rows (and drops them), and columns.

### Websites and speed

- `POST /v1/sql`: SQL from any language or a page (`SELECT`, `INSERT`, `UPDATE`, `DELETE`,
  `CREATE TABLE`, `DROP TABLE`), `?` parameters, rows as JSON objects, `last_insert_id`.
- The websites of an application (console: **Settings → Websites**, `Server::set_app_origins`):
  their pages call `/v1` from the browser (CORS); the preflight is cached for a day.
- Read-only tokens for pages (`Server::new_app_read_token`): writes, transactions and branch
  changes are refused with `403`.
- JSON answers of 1 KiB or more are gzip-compressed when the client accepts it.
- `WHERE indexed = ? ORDER BY id [DESC] LIMIT n` (and `LIMIT n` alone) read only the rows they
  need: a page of 20 rows through an index goes from 1.3 ms to 0.5 ms.
- `examples/bench.rs`: latency and throughput of a server, from a client on the same machine.
- `NUAGE_KEEP_AWAKE_URL` (`_MINUTES`, `_HOURS`): the server requests its own address so a host
  that puts idle servers to sleep (Heroku Eco) keeps it awake, always or in given hours.

### Interface

- The console: an **Applications** page (one card each, a form to create one; its token is
  shown once with how to connect), and for each application tabs for its overview, tables,
  query console, branches, storage, tokens (new, revoke) and settings (description, deletion
  confirmed by its name); a **Server** page with the events of every application. The old
  addresses (`/admin/tables`...) lead to the first application.
- The dashboard `/app`: one card per application (requests per second with its own
  sparkline, p99, errors, tables, rows, size, last request, branches, encryption), chips to
  narrow the cards and the event log to one application, an "Encrypted" badge.
- The website: "Encrypted at rest" and "Several applications" among the features.

## 0.2.1 (2026-11-13)

First release of Nuage DB in its own repository (it was developed in
[Memoire](https://github.com/maxlestage/Memoire), whose version it keeps).

### Engine

- Tables and indexes on disk in one B-tree file, with a bounded page cache (`NUAGE_CACHE_MB`).
- Write-ahead log synced on each commit, checkpoints, crash recovery, CRC-32 on log records
  and checksums on pages.
- Statements run by Memoire's evaluator over the rows read from disk: primary-key and index
  lookups, streamed scans, early `LIMIT`, `COUNT(*)` from a counter.
- Snapshot transactions with optimistic commits (`Error::Conflict`), batches.
- Instant copy-on-write branches: create, reset, delete, branches of branches.
- Backups to a folder or to S3-compatible storage (snapshots plus log segments), restored
  automatically into an empty data directory at startup; last segment shipped on `SIGTERM`.
- Background upkeep: checkpoints, backups, compaction.

### Embedded and server

- `nuage::Embedded`: the engine in your process, with Memoire's `Executor` and `Database`
  traits; `nuage::Db::from_env()` picks embedded or remote from `NUAGE_URL`.
- The `nuage` binary and `nuage::Server`: the database protocol (`/v1`) for
  `memoire_orm::NuageDb`, `/api/health`, live status (`/api/status`, `/api/status/stream`),
  configured by environment variables.
- The console at `/admin`: overview, tables, query console, branches, storage and upkeep
  actions; works without JavaScript, CSRF-protected, limited login attempts,
  `/admin?next=...` returns to the page that asked.

### Website

- The website of Nuage DB (`crates/nuage-site`), served by the binary with the `site` feature
  (on by default): pages in English, French and Spanish, the live dashboard at `/app`
  (Rust/WebAssembly, fed by `/api/status/stream`), PWA with offline support, share card.

### Repository

- Cargo workspace (`crates/nuage`, `crates/nuage-site`); memoire-orm pinned to a Memoire
  commit until 0.2.1 is published on crates.io.
- Deploys to Heroku as is (`Procfile`, `RustConfig`, `heroku-build.sh`, `app.json` for the
  Deploy to Heroku button), and with the `Dockerfile` on any container host.
- CI: format, clippy (native and wasm32), tests, MSRV 1.95, and a check that the dashboard's
  browser bundle (`crates/nuage-site/pkg`) is up to date.
