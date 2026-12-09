//! MySQL: `require("@sqlx_mysql")`, the `sqlx` crate's pure-Rust driver as a native neoc module. It is the
//! `vnd:sqlx_mysql` module of NeoC's linked build (the `_legacy` crate in this repository's history), with the same
//! functions, `Statement` methods, parameters, rows and typed errors.
//!
//! A connection string is a standard MySQL URL: `mysql://user:pass@host:3306/dbname`. TLS is not in this build:
//! connect to plaintext servers only. MySQL 8.0 and later usually require TLS by default; configure the server to
//! allow plaintext, or run through a sidecar.
//!
//! ```lua
//! local sqlx_mysql = require("@sqlx_mysql")
//! local db = assert(sqlx_mysql.open("mysql://root@127.0.0.1/test"))
//! db:execute("CREATE TABLE users (id INT PRIMARY KEY, name VARCHAR(64))")
//! db:execute("INSERT INTO users (id, name) VALUES (?, ?)", 1, "alice")
//! local rows = assert(db:query("SELECT id, name FROM users"))
//!
//! -- Hot paths: prepare once, reuse:
//! local insert = db:prepare("INSERT INTO users (id, name) VALUES (?, ?)")
//! insert:execute(2, "bob")
//! db:close()
//! ```
//!
//! **What differs from the linked module.** A native module cannot yield, so a call **blocks the script until the
//! server has answered** (or sqlx's own limit passes: connecting and waiting for a free connection of the pool give up
//! after 30 seconds). Other coroutines of the same script do not run meanwhile. Connections are still pooled (sqlx's
//! defaults: at most 10), the pool's work running on a runtime of the module's own, and calls from one script run one
//! after another. The module is required through a `.luaurc` alias and granted by its library name
//! (`--allow sqlx_mysql`), not by the old built-in name `vnd:sqlx_mysql`.
//!
//! A native module has the process's full power, so a script that holds the grant can reach any server the machine
//! can: the module has no host allow-list of its own. Grant it to the apps that need it, and no others.
//!
//! Parameters: the arguments after the SQL (`db:execute(sql, a, b)`; every argument of `stmt:execute(a, b)`) are
//! the values for the statement's `?` placeholders, in order: as many values as placeholders, or the error is
//! `parameter_count`. A `nil` binds `NULL`, the last one too. A boolean
//! binds as a boolean, a whole number as BIGINT, any other number as DOUBLE, a string as text when it is UTF-8
//! and as bytes otherwise.
//!
//! Rows: a row is a table from column name to value. `BOOLEAN` is a boolean, the integer types and `FLOAT` /
//! `DOUBLE` are numbers, the BLOB and BINARY types are strings byte for byte, and everything else (`VARCHAR`,
//! `TEXT`, `JSON`, `DECIMAL`, dates and times, `ENUM`, `SET`) is its text. `NULL` is `nil` (the key is absent).
//!
//! The API's rules:
//! - A parameter that is not a boolean, a number or a string (and SQL that is not a string) is refused as an argument.
//! - A failure is a typed error: `OpenError` (`invalid_url`, `connect`) and `Error` (`closed`, `constraint`,
//!   `database`, `parameter_count`, `connection`, `pool_timed_out`, `decode`, `other`).
//! - A call with more or fewer values than the statement has placeholders is the typed error `parameter_count`
//!   (`given`, `expected`), and nothing is run.
//! - A value that does not decode is the returned error `decode` with its column.
//! - A statement's errors name `sqlx_mysql.Statement:execute` as their `op`.

// What mlua-ir's macros imply, for the module below: a script's value is read before the call, so a function
// takes it owned (`needless_pass_by_value`); a module is named after what it exposes (`module_inception`).
#![allow(clippy::needless_pass_by_value, clippy::module_inception)]

use neoc_module::mlua_ir;

mod runtime;

/// What a column's value is read as, worked out once from the type's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    Integer,
    Real,
    Blob,
    Text,
}

fn classify(type_name: &str) -> Kind {
    if type_name.starts_with("BOOLEAN") {
        return Kind::Bool;
    }
    if matches!(type_name, "FLOAT" | "DOUBLE") {
        return Kind::Real;
    }
    if matches!(
        type_name,
        "BLOB" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" | "BINARY" | "VARBINARY"
    ) {
        return Kind::Blob;
    }
    // TINYINT/SMALLINT/MEDIUMINT/INT/BIGINT, signed or unsigned ("INT UNSIGNED"); not INTERVAL
    if type_name.contains("INT") && !type_name.contains("INTERVAL") {
        return Kind::Integer;
    }
    // VARCHAR/TEXT/CHAR/JSON/DATE/TIME/DATETIME/TIMESTAMP/DECIMAL/ENUM/SET: sqlx gives dates, times and decimals
    // as text unless their features are on, and they are not
    Kind::Text
}

/// MySQL for neoc, over the sqlx crate.
#[mlua_ir::module("sqlx_mysql")]
mod api {
    use std::collections::HashMap;
    use std::str::FromStr;
    use std::sync::Arc;

    use super::mlua_ir;
    use mlua_ir::{Bytes, LuaError, Object, OneOf, Shape, Variadic};
    use serde::{Deserialize, Serialize};
    use sqlx::error::ErrorKind;
    use sqlx::mysql::{
        MySql, MySqlArguments, MySqlColumn, MySqlConnectOptions, MySqlPool, MySqlRow, MySqlValueRef,
    };
    use sqlx::pool::{PoolConnection, PoolOptions};
    use sqlx::query::Query;
    use sqlx::{
        AssertSqlSafe, Column, ConnectOptions, Decode, Executor as _, Row as _, SqlSafeStr as _,
        Statement as _, TypeInfo, ValueRef,
    };
    use tokio::runtime::{Handle, Runtime};

    use super::{Kind, classify};
    use crate::runtime::runtime;

    /// sqlx keeps this many prepared statements per connection (its default is 100): enough for an application
    /// with more distinct SQL strings than that to never prepare one twice.
    const STATEMENT_CACHE_CAPACITY: usize = 1024;

    /// 2^63: the first whole number past what a BIGINT holds.
    const BIGINT_END: f64 = 9_223_372_036_854_775_808.0;

    /// A value bound to a `?` placeholder. A whole number binds as BIGINT, any other number as DOUBLE, a string as
    /// text when it is UTF-8 and as bytes otherwise.
    #[derive(Debug, Clone, OneOf)]
    pub enum Param {
        /// A boolean.
        Boolean(bool),
        /// BIGINT when whole, DOUBLE otherwise.
        Number(f64),
        /// Text when UTF-8, bytes otherwise.
        Text(Bytes),
    }

    /// A value of a row.
    #[derive(Debug, Clone, OneOf)]
    pub enum Cell {
        /// A `BOOLEAN` column.
        Boolean(bool),
        /// An integer, `FLOAT` or `DOUBLE` column.
        Number(f64),
        /// A BLOB or BINARY column byte for byte, or any other column as its text.
        Text(Bytes),
    }

    /// A row: column name to value. A `NULL` column is absent (`nil`).
    pub type Row = HashMap<String, Cell>;

    /// Why a database could not be opened.
    #[derive(Debug, Serialize, thiserror::Error, LuaError)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum OpenError {
        /// The URL is not a MySQL URL.
        #[error("{reason}")]
        InvalidUrl {
            /// What is wrong with it.
            reason: String,
        },
        /// No connection was made: nothing answers at the address, or the server refused the user or the database.
        #[error("{reason}")]
        Connect {
            /// What the driver or the server said.
            reason: String,
        },
    }

    /// Which constraint refused a change.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Shape)]
    #[serde(rename_all = "snake_case")]
    pub enum Violation {
        /// A UNIQUE or PRIMARY KEY constraint.
        Unique,
        /// A FOREIGN KEY constraint.
        ForeignKey,
        /// A NOT NULL constraint.
        NotNull,
        /// A CHECK constraint.
        Check,
    }

    /// Why a statement failed.
    #[derive(Debug, Serialize, thiserror::Error, LuaError)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum Error {
        /// `close` was called on this database.
        #[error("database is closed")]
        Closed,
        /// A constraint refused the change.
        #[error("{reason}")]
        Constraint {
            /// Which constraint it was.
            violation: Violation,
            /// What the server said.
            reason: String,
            /// The SQLSTATE the server gave (`23000`).
            code: Option<String>,
        },
        /// The server refused the statement: a syntax error, a missing table.
        #[error("{reason}")]
        Database {
            /// What the server said.
            reason: String,
            /// The SQLSTATE the server gave (`42000` for a syntax error).
            code: Option<String>,
        },
        /// The call gave more or fewer values than the statement has placeholders. Nothing was run.
        #[error("{given} values were given, the statement has {expected} placeholders")]
        ParameterCount {
            /// How many values the call gave.
            given: u32,
            /// How many placeholders the statement has.
            expected: u32,
        },
        /// The connection to the server failed or broke.
        #[error("{reason}")]
        Connection {
            /// What the driver said.
            reason: String,
        },
        /// Every connection of the pool stayed busy for as long as a call waits for one.
        #[error("timed out waiting for a free connection")]
        PoolTimedOut,
        /// A column's value could not be read as what its type says.
        #[error("column {column}: {reason}")]
        Decode {
            /// The column's name.
            column: String,
            /// What the driver said.
            reason: String,
        },
        /// Anything else the driver reported.
        #[error("{reason}")]
        Other {
            /// What went wrong.
            reason: String,
        },
    }

    impl From<sqlx::Error> for Error {
        fn from(error: sqlx::Error) -> Self {
            match error {
                sqlx::Error::Database(refusal) => {
                    let reason = refusal.message().to_owned();
                    let code = refusal.code().map(|code| code.into_owned());
                    let violation = match refusal.kind() {
                        ErrorKind::UniqueViolation => Violation::Unique,
                        ErrorKind::ForeignKeyViolation => Violation::ForeignKey,
                        ErrorKind::NotNullViolation => Violation::NotNull,
                        ErrorKind::CheckViolation => Violation::Check,
                        _ => return Error::Database { reason, code },
                    };
                    Error::Constraint {
                        violation,
                        reason,
                        code,
                    }
                }
                sqlx::Error::PoolClosed => Error::Closed,
                sqlx::Error::PoolTimedOut => Error::PoolTimedOut,
                sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) => {
                    Error::Connection {
                        reason: error.to_string(),
                    }
                }
                other => Error::Other {
                    reason: other.to_string(),
                },
            }
        }
    }

    /// A connection with `sql` prepared on it, once `given` values are known to be as many as its placeholders.
    /// The count is checked here and not left to the driver: what sqlx does with a wrong one differs by server (it
    /// drops the values past the last placeholder for Postgres; for MySQL it fails in the middle of the exchange,
    /// and closing the pool then waits for ever). The statement stays prepared on the connection, which is the one
    /// the caller then runs it on, so the check costs no round trip of its own.
    async fn prepared(
        pool: &MySqlPool,
        sql: &str,
        given: usize,
    ) -> Result<PoolConnection<MySql>, Error> {
        let mut connection = pool.acquire().await?;
        let statement = (&mut *connection)
            .prepare(AssertSqlSafe(sql).into_sql_str())
            .await?;
        let expected = statement.parameters().map_or(given, |parameters| {
            parameters.either(|types| types.len(), |count| count)
        });
        if expected != given {
            let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
            return Err(Error::ParameterCount {
                given: count(given),
                expected: count(expected),
            });
        }
        Ok(connection)
    }

    /// `sql` with `params` bound, a `None` as `NULL`. The SQL is the caller's by design (`AssertSqlSafe`):
    /// running SQL text is what this module is for, and values reach the server only as bound parameters.
    fn bound(sql: &str, params: Vec<Option<Param>>) -> Query<'_, MySql, MySqlArguments> {
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for value in params {
            query = match value {
                None => query.bind(Option::<i64>::None),
                Some(Param::Boolean(flag)) => query.bind(flag),
                Some(Param::Number(number))
                    if number.fract() == 0.0 && (-BIGINT_END..BIGINT_END).contains(&number) =>
                {
                    // whole and in range: the cast is exact
                    #[allow(clippy::cast_possible_truncation)]
                    query.bind(number as i64)
                }
                Some(Param::Number(number)) => query.bind(number),
                Some(Param::Text(Bytes(bytes))) => match String::from_utf8(bytes) {
                    Ok(text) => query.bind(text),
                    Err(not_text) => query.bind(not_text.into_bytes()),
                },
            };
        }
        query
    }

    async fn execute(
        pool: &MySqlPool,
        sql: &str,
        params: Vec<Option<Param>>,
    ) -> Result<u64, Error> {
        let mut connection = prepared(pool, sql, params.len()).await?;
        Ok(bound(sql, params)
            .execute(&mut *connection)
            .await?
            .rows_affected())
    }

    async fn query(
        pool: &MySqlPool,
        sql: &str,
        params: Vec<Option<Param>>,
    ) -> Result<Vec<Row>, Error> {
        let mut connection = prepared(pool, sql, params.len()).await?;
        bound(sql, params)
            .fetch_all(&mut *connection)
            .await?
            .iter()
            .map(read_row)
            .collect()
    }

    async fn query_one(
        pool: &MySqlPool,
        sql: &str,
        params: Vec<Option<Param>>,
    ) -> Result<Option<Row>, Error> {
        let mut connection = prepared(pool, sql, params.len()).await?;
        bound(sql, params)
            .fetch_optional(&mut *connection)
            .await?
            .as_ref()
            .map(read_row)
            .transpose()
    }

    /// One column of a row: `None` for `NULL`, else the value read as its type says.
    fn read_column(
        row: &MySqlRow,
        column: &MySqlColumn,
    ) -> Result<Option<Cell>, sqlx::error::BoxDynError> {
        let raw: MySqlValueRef<'_> = row.try_get_raw(column.ordinal())?;
        if raw.is_null() {
            return Ok(None);
        }
        read_cell(classify(raw.type_info().name()), raw).map(Some)
    }

    fn read_row(row: &MySqlRow) -> Result<Row, Error> {
        let columns = row.columns();
        let mut out = Row::with_capacity(columns.len());
        for column in columns {
            match read_column(row, column) {
                Ok(Some(cell)) => {
                    out.insert(column.name().to_owned(), cell);
                }
                Ok(None) => {}
                Err(error) => {
                    return Err(Error::Decode {
                        column: column.name().to_owned(),
                        reason: error.to_string(),
                    });
                }
            }
        }
        Ok(out)
    }

    fn read_cell(kind: Kind, raw: MySqlValueRef<'_>) -> Result<Cell, sqlx::error::BoxDynError> {
        Ok(match kind {
            Kind::Bool => Cell::Boolean(<bool as Decode<MySql>>::decode(raw)?),
            // a Lua number is a double: a BIGINT past 2^53 loses its low bits
            #[allow(clippy::cast_precision_loss)]
            Kind::Integer => Cell::Number(<i64 as Decode<MySql>>::decode(raw)? as f64),
            Kind::Real => Cell::Number(<f64 as Decode<MySql>>::decode(raw)?),
            Kind::Blob => Cell::Text(Bytes(<&[u8] as Decode<MySql>>::decode(raw)?.to_vec())),
            Kind::Text => Cell::Text(Bytes(
                <&str as Decode<MySql>>::decode(raw)?.as_bytes().to_vec(),
            )),
        })
    }

    /// The pool of one database, shared by it and its statements. Its last owner closes it, and waits for that.
    struct Connections {
        /// `None` only while this is being dropped (see `Drop`).
        pool: Option<MySqlPool>,
        /// The runtime the pool's connections live on; the one the module started for `open`.
        runtime: &'static Runtime,
    }

    impl Connections {
        /// The pool, unless it was closed.
        fn pool(&self) -> Result<&MySqlPool, Error> {
            match &self.pool {
                Some(pool) if !pool.is_closed() => Ok(pool),
                _ => Err(Error::Closed),
            }
        }
    }

    impl Drop for Connections {
        /// A pool lets go of its connections through its runtime. The last owner closes it there and waits for the
        /// connections to say goodbye (`block_on`), unless this thread is itself inside a runtime, where waiting is
        /// refused and the pool is dropped within the module's runtime context instead. Either way the script's
        /// thread, where the garbage collector runs, has no runtime of its own.
        fn drop(&mut self) {
            if let Some(pool) = self.pool.take() {
                if Handle::try_current().is_ok() {
                    let _context = self.runtime.enter();
                    drop(pool);
                } else {
                    self.runtime.block_on(pool.close());
                }
            }
        }
    }

    /// A pool of connections to one MySQL database.
    #[derive(Clone, Object)]
    pub struct Database {
        connections: Arc<Connections>,
    }

    /// Open a pool of connections to a MySQL database, and make the first. `url` is a standard MySQL URL:
    /// `mysql://user:pass@host:3306/dbname`. The call blocks until the first connection is made or fails.
    ///
    /// ```luau
    /// local db, err = sqlx_mysql.open("not-a-url")
    /// assert(db == nil and err ~= nil and err.kind == "invalid_url")
    /// ```
    pub fn open(url: String) -> Result<Database, OpenError> {
        let options =
            MySqlConnectOptions::from_str(&url).map_err(|error| OpenError::InvalidUrl {
                reason: error.to_string(),
            })?;
        // sqlx logs every statement at INFO by default, which is most of the cost of a hot path: off. The larger
        // statement cache keeps reused SQL prepared.
        let options = options
            .statement_cache_capacity(STATEMENT_CACHE_CAPACITY)
            .disable_statement_logging();
        let runtime = runtime().map_err(|reason| OpenError::Connect { reason })?;
        match runtime.block_on(PoolOptions::<MySql>::new().connect_with(options)) {
            Ok(pool) => Ok(Database {
                connections: Arc::new(Connections {
                    pool: Some(pool),
                    runtime,
                }),
            }),
            Err(error) => Err(OpenError::Connect {
                reason: error.to_string(),
            }),
        }
    }

    #[mlua_ir::object]
    impl Database {
        /// Run one statement; how many rows it changed. The call blocks until the server answers.
        pub fn execute(&self, sql: String, params: Variadic<Option<Param>>) -> Result<u64, Error> {
            let pool = self.connections.pool()?;
            self.connections
                .runtime
                .block_on(execute(pool, &sql, params.0))
        }

        /// Run one SELECT; every row, in order. The call blocks until the server answers.
        pub fn query(
            &self,
            sql: String,
            params: Variadic<Option<Param>>,
        ) -> Result<Vec<Row>, Error> {
            let pool = self.connections.pool()?;
            self.connections
                .runtime
                .block_on(query(pool, &sql, params.0))
        }

        /// Run one SELECT; its first row, or `nil` when it has none. The call blocks until the server answers.
        pub fn query_one(
            &self,
            sql: String,
            params: Variadic<Option<Param>>,
        ) -> Result<Option<Row>, Error> {
            let pool = self.connections.pool()?;
            self.connections
                .runtime
                .block_on(query_one(pool, &sql, params.0))
        }

        /// A statement to run many times on this database's pool. The SQL is not checked here: a mistake in it is
        /// the error of the statement's first call.
        pub fn prepare(&self, sql: String) -> Statement {
            Statement {
                sql: Arc::from(sql),
                connections: Arc::clone(&self.connections),
            }
        }

        /// Close every connection of the pool, waiting for the ones in use. Later calls on this database and on
        /// its statements fail with `closed`; closing again does nothing.
        pub fn close(&self) {
            if let Some(pool) = &self.connections.pool {
                self.connections.runtime.block_on(pool.close());
            }
        }
    }

    /// SQL kept for many calls, made by `db:prepare(sql)`. It runs on the database's pool; sqlx keeps the
    /// statement prepared on each connection either way, so what this saves is passing the SQL text from Lua.
    #[derive(Clone, Object)]
    pub struct Statement {
        sql: Arc<str>,
        connections: Arc<Connections>,
    }

    #[mlua_ir::object]
    impl Statement {
        /// Run the statement; how many rows it changed. The call blocks until the server answers.
        pub fn execute(&self, params: Variadic<Option<Param>>) -> Result<u64, Error> {
            let pool = self.connections.pool()?;
            self.connections
                .runtime
                .block_on(execute(pool, &self.sql, params.0))
        }

        /// Run the SELECT; every row, in order. The call blocks until the server answers.
        pub fn query(&self, params: Variadic<Option<Param>>) -> Result<Vec<Row>, Error> {
            let pool = self.connections.pool()?;
            self.connections
                .runtime
                .block_on(query(pool, &self.sql, params.0))
        }

        /// Run the SELECT; its first row, or `nil` when it has none. The call blocks until the server answers.
        pub fn query_one(&self, params: Variadic<Option<Param>>) -> Result<Option<Row>, Error> {
            let pool = self.connections.pool()?;
            self.connections
                .runtime
                .block_on(query_one(pool, &self.sql, params.0))
        }
    }
}

neoc_module::module!(sqlx_mysql, api);

#[cfg(all(test, not(feature = "module")))]
#[path = "lib_tests.rs"]
mod tests;
