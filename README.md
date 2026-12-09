# neoc-vnd-sqlx-mysql

[![Live CI status](https://github.com/flying-dice/neoc-vnd-sqlx-mysql/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/flying-dice/neoc-vnd-sqlx-mysql/actions/workflows/ci.yml)

<a href="https://github.com/flying-dice/neoc-vnd-sqlx-mysql/actions/workflows/ci.yml">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/flying-dice/neoc-vnd-sqlx-mysql/metrics/dashboard.dark.svg">
    <img alt="Module health dashboard from the main-branch CI runs" src="https://raw.githubusercontent.com/flying-dice/neoc-vnd-sqlx-mysql/metrics/dashboard.light.svg" width="420">
  </picture>
</a>

The dashboard is read from this repository's dedicated `metrics` branch. For now it renders actual hosted CI artifacts
through NeoC's pinned metrics reporter, run over real CI results and the output pushed to that branch. Automatic
publishing from each CI run is NeoC's shared metrics publisher ([NeoC PR #127](https://github.com/flying-dice/neoc/pull/127)),
which is pending upstream, so the snapshot can lag the latest run. This README carries no coverage or timing figures of
its own: read them from the dashboard and the CI run. The CI badge above is live.

`sqlx_mysql` is MySQL for [NeoC](https://github.com/flying-dice/neoc): a native module, over the
[sqlx](https://github.com/launchbadge/sqlx) crate's pure-Rust driver, built as a shared library
(`neoc-sqlx_mysql.so`, `.dylib` on macOS) that `neoc` loads with `require("@sqlx_mysql")`. It is the `vnd:sqlx_mysql`
module that NeoC linked in (its source is in this repository's history and, until this port, in `_legacy/`), with the
same operations, parameters, rows and typed errors.

```luau
local sqlx_mysql = require("@sqlx_mysql")   -- an alias for the library, see "Get the library"
-- Point this at a scratch database: the example creates a table.
local db = assert(sqlx_mysql.open("mysql://root@127.0.0.1/test"))
db:execute("CREATE TABLE users (id INT PRIMARY KEY, name VARCHAR(64))")
db:execute("INSERT INTO users (id, name) VALUES (?, ?)", 1, "alice")
local rows = assert(db:query("SELECT id, name FROM users"))
print(rows[1].id, rows[1].name)

-- Hot paths: prepare once, reuse:
local insert = db:prepare("INSERT INTO users (id, name) VALUES (?, ?)")
insert:execute(2, "bob")
db:close()
```

## The API

| | |
|---|---|
| `sqlx_mysql.open(url)` | a pool of connections to one database, the first made before it returns: `(Database?, OpenError?)` |
| `db:execute(sql, ...)` | one statement, the arguments after the SQL bound to its `?` placeholders in order: the rows it changed |
| `db:query(sql, ...)` | one SELECT: every row, in order |
| `db:query_one(sql, ...)` | one SELECT: its first row, or `nil` and no error when there is none |
| `db:prepare(sql)` | a `Statement` with `execute(...)`, `query(...)` and `query_one(...)`; the SQL is not checked until its first call |
| `db:close()` | closes every connection, waiting for the ones in use; later calls on the database and its statements fail with `closed`, closing again does nothing |

The URL is a standard MySQL URL: `mysql://user:pass@host:3306/dbname`. The declarations are
[`types/sqlx_mysql.d.luau`](types/sqlx_mysql.d.luau), generated from the Rust signatures.

- **Placeholders** are MySQL's `?`. Give as many values as placeholders, or the call is the `parameter_count` error
  (`given`, `expected`) and nothing is run. A `nil` binds `NULL`, the last one too. A boolean binds as a boolean, a whole
  number as `BIGINT`, any other number as `DOUBLE`, a string as text when it is UTF-8 and as bytes otherwise.
- **Rows** are tables from column name to value. `BOOLEAN` is a boolean; the integer types and `FLOAT`/`DOUBLE` are
  numbers (a `BIGINT` past 2^53 loses its low bits); `BLOB` and `BINARY` types are strings byte for byte; `VARCHAR`,
  `TEXT`, `JSON`, `DECIMAL`, `ENUM` and `SET` are their text. `NULL` is `nil`: the key is absent.
- **Dates, times, `YEAR` and big unsigned integers are not yet confirmed.** The driver is built without its date and
  time features, and the live test `against_a_server_column_types` in [`src/lib_tests.rs`](src/lib_tests.rs) records
  what is expected from a real server over prepared statements: `DATE`, `DATETIME` and `YEAR` fail with a `decode`
  error naming the column, and `INT UNSIGNED`/`BIGINT UNSIGNED` values past the signed 64-bit range come back negative.
  That test has not been run for this worktree (see [Develop](#develop)), and the module's doc comment says dates and
  times arrive as text, so do not rely on either until it has been. What does not depend on it: cast in the SQL
  (`SELECT CAST(created_at AS CHAR) AS created_at`, `SELECT CAST(big AS CHAR) AS big`) and the value is text.
- **Errors** are typed, `err.kind` narrowing in luau-lsp, each with `message` and `op` (for example
  `sqlx_mysql.Database:execute`). `open` returns `invalid_url` or `connect`. A call returns `closed`, `constraint` (with
  `violation`: `unique`, `foreign_key`, `not_null` or `check`, the SQLSTATE `code` and the server's `reason`),
  `database` (the server refused the statement: a syntax error, a missing table; `code` is the SQLSTATE),
  `parameter_count`, `connection`, `pool_timed_out`, `decode` (with the `column`) or `other`. A wrong argument (SQL or a
  parameter that is not a boolean, a number or a string) is raised, naming it.
- **No TLS.** This build has no TLS stack: connect to servers that accept plaintext connections only.

### What differs from the linked `vnd:sqlx_mysql`

- **A call blocks.** A native module cannot yield (v0.3.0 modules have no mlua `async`), so every call, `open` included,
  **blocks the script until the server has answered**. sqlx's own limits still apply: connecting and waiting for a free
  connection give up after 30 seconds, and `open` on a port nothing listens on returns its `connect` error after that
  wait. Other coroutines of the script do not run meanwhile, and calls from one script run one after another. The pool
  (at most 10 connections, sqlx's default) works on a runtime of the module's own, two threads named `neoc-sqlx-mysql`,
  started on the first `open` and kept for the life of the process.
- **Required through an alias, granted by library name.** `require("@sqlx_mysql")` instead of `require("vnd:sqlx_mysql")`,
  and `--allow sqlx_mysql` instead of the built-in's grant. Error `op` strings lose the `vnd:` prefix:
  `sqlx_mysql.Database:execute`, `sqlx_mysql.Statement:execute`, not `vnd:sqlx_mysql.…`.
- **The process's full power.** A native library is not sandboxed: a script that holds the grant can reach any server the
  machine can, and the module has no host allow-list of its own. Give the grant to the apps that need it, and no others.

The operations, the parameter and row types and the error kinds and their fields are the linked module's.

## Get the library

Each release has one archive per machine, with a `.sha256` next to it. Download it once per machine, into a `native/`
folder in your project:

| machine | `t` | `e` |
|---|---|---|
| Linux x86-64 | `x86_64-unknown-linux-gnu` | `so` |
| Linux arm64 | `aarch64-unknown-linux-gnu` | `so` |
| macOS arm64 | `aarch64-apple-darwin` | `dylib` |
| macOS x86-64 | `x86_64-apple-darwin` | `dylib` |

```sh
v=<version> t=x86_64-unknown-linux-gnu e=so   # a released version from the Releases page; your machine's row
a=neoc-sqlx_mysql-$v-$t.tar.gz
u=https://github.com/flying-dice/neoc-vnd-sqlx-mysql/releases/download/v$v
curl -fsSLO "$u/$a" && curl -fsSLO "$u/$a.sha256" && shasum -a 256 -c "$a.sha256" &&
  mkdir -p native && tar xzf "$a" -C native "neoc-sqlx_mysql.$e" "types/sqlx_mysql.d.luau" &&
  mv "native/neoc-sqlx_mysql.$e" "native/sqlx_mysql.$e" && rm "$a" "$a.sha256"
```

Nothing is unpacked unless both downloads succeed and `shasum` prints `OK`. Alias the library in your project's
`.luaurc` (`{ "aliases": { "sqlx_mysql": "./native/sqlx_mysql" } }`), require it as `require("@sqlx_mysql")`, and grant
it by its library name, in the project's `neoc.json` (`{ "allow": ["sqlx_mysql"] }`) or on the command line:
`neoc run --allow sqlx_mysql main.luau`. The grant is the library's name, never the alias (`--allow sqlx_mysql`, not
`--allow @sqlx_mysql`). This is NeoC v0.3.0; its older bare-name lookup (`require("sqlx_mysql")` with `LUA_CPATH`) still
works there but is deprecated and retired after it. Don't commit `native/`. Native modules aren't supported on Windows.
[NeoC's native-modules guide for v0.3.0](https://github.com/flying-dice/neoc/blob/v0.3.0/_docs/native-modules/neoc.md)
has the rest.

**What the grant means.** A native library has the process's full power: a script that holds `sqlx_mysql` can open
connections to any host and port the process can reach, with whatever credentials it is given. The `.sha256` checks the
archive against its download, not its publisher: trust where the file came from.

The archive's declarations, now at `native/types/sqlx_mysql.d.luau`, declare `require("sqlx_mysql")` only, so luau-lsp
rejects `require("@sqlx_mysql")` with them as they are. Leave that file as it is and give luau-lsp a copy that also
accepts the alias, in place of it:

```sh
awk '{ print } $0 == "declare require: ((path: \"sqlx_mysql\") -> sqlx_mysql)" { printf "\t& ((path: \"@sqlx_mysql\") -> sqlx_mysql)\n" }' \
  native/types/sqlx_mysql.d.luau > sqlx_mysql.alias.d.luau
```

## Moving from the linked `vnd:sqlx_mysql`

An app that used the built-in module changes three things, and nothing in its SQL:

1. `require("vnd:sqlx_mysql")` becomes `require("@sqlx_mysql")`, with the alias in `.luaurc` (above).
2. The grant is the library's name: `--allow sqlx_mysql`, or `{ "allow": ["sqlx_mysql"] }` in `neoc.json`.
3. A call blocks instead of yielding: code that ran several queries from coroutines at once now runs them one after
   another. Code that matches an error's `op` or its string form against `vnd:sqlx_mysql.…` changes to
   `sqlx_mysql.…`.

The repository's earlier contents, the module as a crate of NeoC's workspace, are in git history: `_legacy/` was the
whole crate, and `git show 32cc5ea^:src/lib.rs` is its source before it moved there.

## Releases

`release.yml` (NeoC's reusable `native-module-release.yml` at v0.3.0) builds the library for Linux x86-64 and arm64 and
macOS arm64 and x86-64, checks each with that NeoC release's `neoc`, packages
`neoc-sqlx_mysql-<version>-<target>.tar.gz` (the library, `types/sqlx_mysql.d.luau`, `manifest.json`) with its
`.sha256`, specs each unpacked archive, and on a tag `v<version>` (this crate's `Cargo.toml` version, now `0.1.0`)
attaches them to the GitHub release.

- Tag a version no release has used: published releases and their assets are never touched, and a tag is never moved.
  Check the repository's Releases page first, and move `version` in `Cargo.toml` past anything already there. This
  README does not claim any release exists.
- Running `release.yml` by hand against `main` is a packaging rehearsal: it builds and checks the archives and publishes
  nothing.

## Develop

Every check runs in the neoc module kit, the image of the NeoC version this module builds against (`:0.3.0`), from the
repository root. It builds what it tests and writes reports to `bench/out/`:

```sh
kit() { docker run --rm -v "$PWD:/work" -v neoc-kit-cache:/cache ghcr.io/flying-dice/neoc-module-kit:0.3.0 "$@"; }
kit doctor --strict             # the pins and the DRY rules, as CI checks them; builds nothing
kit spec                        # bench, then every feature against the built library
kit spec --coverage --no-bench  # feature coverage of src/
kit coverage-units              # unit coverage of src/
kit lint                        # rustfmt's default style and clippy -D warnings
kit units -- --save-baseline=before                      # instructions per call; then -- --baseline=before
```

`NEOC_REGENERATE=1 cargo test --no-default-features --lib` rewrites the declarations after an API change, and
`cargo fmt` formats in the style `lint` checks. CI runs the module's reusable workflow on Linux amd64 and arm64, and the
spec on macOS for a NeoC release; whether each job currently passes is what the badge and the CI run say.

**What the tests run against.** No MySQL server is needed or reached. The spec, the unit tests and the unit benches use
[`tests/support/mysqlwire.rs`](tests/support/mysqlwire.rs), a synthetic loopback server on a free port that speaks the
wire protocol's handshake and the binary (prepared statement) protocol, and answers the statements a scenario
registers. It is not a database and runs no SQL; it checks the half the module owns: what it sends, and how it reads
what a server sends. What a stub cannot say is SQL semantics and the real server's column types, which is what the live
tests below are for.

**Live tests against a real MySQL are opt-in and not part of the kit or CI.** `against_a_server` and
`against_a_server_column_types` in [`src/lib_tests.rs`](src/lib_tests.rs) run only with `--ignored` and only when
`NEOC_TEST_MYSQL_URL` is set. They are old, destructive source: they `DROP TABLE IF EXISTS` and create tables with fixed
names (`exec_t`, `exec_null`, `q_types`, `p_t`, `types_t`) in the database the URL names. Point them only at a
disposable, isolated server that you started for the test, with dummy credentials, never at a shared, staging or
production host or at a database whose tables you want to keep. The example below starts a throwaway container, takes a
loopback port Docker picks (nothing is published on a fixed port or on any other interface), uses a dummy password, and
stops the container by the ID `docker run` returned (never by a name that could match someone else's container). Run it
in a shell of its own, or a subshell, so the `trap` fires when it ends:

```sh
cid=$(docker run -d --rm -e MYSQL_ROOT_PASSWORD=dummy-test-only -e MYSQL_DATABASE=scratch -p 127.0.0.1::3306 mysql:8.4) || exit 1
trap 'docker stop "$cid" >/dev/null 2>&1' EXIT
until docker exec "$cid" mysqladmin ping -h 127.0.0.1 -uroot -pdummy-test-only --silent; do sleep 2; done   # TCP: the init-time server has none
port=$(docker port "$cid" 3306/tcp | head -n1 | sed 's/.*://')
NEOC_TEST_MYSQL_URL="mysql://root:dummy-test-only@127.0.0.1:$port/scratch" \
  cargo test --no-default-features --lib against_a_server -- --ignored
```

It sets the URL explicitly and nothing else. Exact results of these live tests for this worktree are pending: until
they are recorded, how a real MySQL server reads each column type, and the date, time and unsigned notes in
[The API](#the-api), are untested here. The module also has no TLS, so the server must accept a plaintext connection.

**Performance.** [`bench/kit.toml`](bench/kit.toml) names one reference, `lua-resty-mysql` (`kind = "openresty"`), the
MySQL client of OpenResty as the kit image ships it (the image's tag is its pin), and the thresholds `max_ratio` (fail)
and `warn_ratio` (warn) of its `[bench]` table: read them there, this README does not copy them. There is no Lute
reference: Lute has no MySQL client. [`bench/bench.lua`](bench/bench.lua) times five operations of this module under
neoc, each against [`bench/server.py`](bench/server.py), a loopback server (127.0.0.1, a free port, no tables, no SQL)
that speaks the wire protocol and answers the exact statements of [`bench/workloads.lua`](bench/workloads.lua):
`open_close` (connect, then close), `execute_insert` (one `INSERT`, one row affected), `query_one` (a `SELECT` of 1 row),
`query_small` (10 rows) and `query_large` (1000 rows) of five columns (INT, VARCHAR, DOUBLE, BOOLEAN, BLOB). The
reference runs the same script in a real OpenResty (a single-process `nginx` the script starts itself) with
`lua-resty-mysql`, against the same server, and **both sides decode every result into Lua values and check it against the
same digest**, so a side that reads a row wrongly fails instead of being fast. The work is not byte-for-byte identical, and
the bench does not hide it: this module speaks prepared statements and binary rows with the `INSERT`'s values bound to
placeholders, and sends a session setup `SET` after connecting, while `lua-resty-mysql` has no prepared statements and
speaks text queries and text rows with the values written into the `INSERT`. The server is a stub, so the figures say
nothing about a real MySQL server's latency, planning or network.

**No benchmark result is recorded in this repository**: `bench/out/` is generated by `kit spec` and not committed, and
this README states no timing, no ratio and no pass or fail. Whether the module is within the thresholds of
`lua-resty-mysql` is what the output of `kit spec` says, and until it has been run and read, no claim is made that the
module is as fast as it. `kit units` counts instructions per call from [`benches/units.rs`](benches/units.rs); read its
output for any figure.

Two agent skills come with the repository (`git clone --recurse-submodules`, or `git submodule update --init` in a
clone), linked for Claude Code from `.claude/skills/`: [neoc-module-dev](.agents/skills/neoc-module-dev/SKILL.md), how to
change a module (the story first, baselines before, numbers after), and
[fd-build](.agents/skills/fd-build/SKILL.md), how to build, starting with the Gherkin in `features/` written from the user
stories.

## NeoC version

This module builds against NeoC v0.3.0, pinned in the places the kit refuses to see differ: `neoc-module` and
`neoc-module-spec` in `Cargo.toml` (`tag = "v0.3.0"`, locked in `Cargo.lock`), `ci.yml` (`native-module-ci.yml@v0.3.0`
with `neoc: 0.3.0`), `release.yml` (`native-module-release.yml@v0.3.0` with `neoc: 0.3.0`) and the kit image (`:0.3.0`).
To move to a newer NeoC, change all of them together, run `cargo update -p neoc-module -p neoc-module-spec`, then
regenerate the declarations and run every check.

## Licence

MIT or Apache-2.0, at your option, as NeoC: [LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE).
