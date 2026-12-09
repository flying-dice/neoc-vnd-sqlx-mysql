//! Unit tests of the module (`cargo test --lib --no-default-features`, Luau embedded): its helpers, the way sqlx's
//! errors become typed ones, and every call against the loopback MySQL fixture of `tests/support/mysqlwire.rs`. They
//! live beside the code, not in it, so that coverage measures the module, not its tests. The legacy crate's own tests
//! are here too: the column classification, the malformed URL, the argument refusal, and its script for a real server
//! (`against_a_server`, ignored unless `NEOC_TEST_MYSQL_URL` names one). `neoc_module::module!` adds the declarations
//! and doc-example tests.

#[path = "../tests/support/mysqlwire.rs"]
mod mysqlwire;

use std::time::{Duration, Instant};

use mysqlwire::{Reply, Server, closed_port, raw_port};
use neoc_module::mlua::prelude::*;

use crate::api::{Error, Violation};
use crate::{Kind, classify};

/// A Luau state with the module as the global `sqlx_mysql`.
fn lua() -> Lua {
    let lua = neoc_module::testing::lua();
    lua.globals()
        .set("sqlx_mysql", crate::sqlx_mysql(&lua).unwrap())
        .unwrap();
    lua
}

/// `script` run with `URL` the fixture `server`'s.
fn run(server: &Server, script: &str) {
    let lua = lua();
    lua.globals().set("URL", server.url()).unwrap();
    lua.load(script).exec().unwrap();
}

/// The fixture has seen `count` connections say goodbye, within a few seconds (it reads them on threads of its own).
fn wait_for_quits(server: &Server, count: usize) {
    let end = Instant::now() + Duration::from_secs(10);
    while server.quits() < count {
        assert!(
            Instant::now() < end,
            "only {} of {count} connections said goodbye",
            server.quits()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------- the legacy crate's tests

#[test]
fn column_types_are_classified() {
    for (name, kind) in [
        ("BOOLEAN", Kind::Bool),
        ("TINYINT", Kind::Integer),
        ("INT UNSIGNED", Kind::Integer),
        ("BIGINT", Kind::Integer),
        ("MEDIUMINT", Kind::Integer),
        ("FLOAT", Kind::Real),
        ("DOUBLE", Kind::Real),
        ("BLOB", Kind::Blob),
        ("LONGBLOB", Kind::Blob),
        ("VARBINARY", Kind::Blob),
        ("VARCHAR", Kind::Text),
        ("TEXT", Kind::Text),
        ("DECIMAL", Kind::Text),
        ("DATETIME", Kind::Text),
        ("JSON", Kind::Text),
        ("INTERVAL", Kind::Text),
    ] {
        assert_eq!(classify(name), kind, "{name}");
    }
}

#[test]
fn a_malformed_url_is_a_typed_error() {
    let lua = lua();
    let (kind, op, text): (String, String, String) = lua
        .load(
            r#"
            local db, err = sqlx_mysql.open("not-a-url")
            assert(db == nil)
            return err.kind, err.op, tostring(err)
            "#,
        )
        .eval()
        .unwrap();
    assert_eq!(kind, "invalid_url");
    assert_eq!(op, "sqlx_mysql.open");
    assert!(text.starts_with("sqlx_mysql.open: invalid_url: "), "{text}");
}

#[test]
fn a_url_that_is_not_a_string_is_refused_as_an_argument() {
    let lua = lua();
    let text: String = lua
        .load(
            r#"
            local ok, refused = pcall(sqlx_mysql.open, 5)
            assert(not ok)
            return tostring(refused)
            "#,
        )
        .eval()
        .unwrap();
    assert!(
        text.contains("sqlx_mysql.open: argument #1 'url'"),
        "{text}"
    );
}

/// The legacy crate's script for a real server. `URL` is the server.
const SERVER_SCRIPT: &str = r#"
    -- open
    local db, open_err = sqlx_mysql.open(URL)
    assert(open_err == nil and db ~= nil)

    -- execute: rows affected
    db:execute("DROP TABLE IF EXISTS exec_t")
    local n, err = db:execute("CREATE TABLE exec_t (id INT PRIMARY KEY, v VARCHAR(64))")
    assert(err == nil and n == 0)
    n, err = db:execute("INSERT INTO exec_t (id, v) VALUES (?, ?)", 1, "alice")
    assert(err == nil and n == 1)
    assert(db:execute("INSERT INTO exec_t VALUES (2, 'a'), (3, 'b'), (4, 'a')") == 3)
    assert(db:execute("UPDATE exec_t SET v = ? WHERE v = ?", "x", "a") == 2)

    -- invalid SQL
    local bad, bad_err = db:execute("NOT VALID SQL")
    assert(bad == nil and bad_err.kind == "database" and bad_err.op == "sqlx_mysql.Database:execute")
    assert(bad_err.code == "42000")

    -- a constraint
    local dup, dup_err = db:execute("INSERT INTO exec_t (id, v) VALUES (?, ?)", 1, "again")
    assert(dup == nil and dup_err.kind == "constraint" and dup_err.violation == "unique")

    -- nil binds as NULL, the last value too
    db:execute("DROP TABLE IF EXISTS exec_null")
    db:execute("CREATE TABLE exec_null (id INT PRIMARY KEY, v BIGINT)")
    assert(db:execute("INSERT INTO exec_null (id, v) VALUES (?, ?)", 1, nil) == 1)
    assert(db:execute("INSERT INTO exec_null (v, id) VALUES (?, ?)", nil, 2) == 1)
    local null_rows = assert(db:query("SELECT id, v FROM exec_null ORDER BY id"))
    assert(#null_rows == 2 and null_rows[1].id == 1 and null_rows[1].v == nil)
    assert(null_rows[2].id == 2 and null_rows[2].v == nil)
    -- fewer or more values than placeholders: refused before the statement is run
    local short, short_err = db:execute("INSERT INTO exec_null (id, v) VALUES (?, ?)", 3)
    assert(short == nil and short_err.kind == "parameter_count")
    assert(short_err.given == 1 and short_err.expected == 2)
    local long, long_err = db:execute("INSERT INTO exec_null (id) VALUES (?)", 3, nil)
    assert(long == nil and long_err.kind == "parameter_count")
    assert(long_err.given == 2 and long_err.expected == 1)
    local _, none_err = db:query("SELECT id FROM exec_null WHERE id = ?")
    assert(none_err.kind == "parameter_count" and none_err.given == 0)
    assert(#assert(db:query("SELECT id FROM exec_null")) == 2, "nothing was run")

    -- query
    local rows, query_err = db:query("SELECT id, v FROM exec_t ORDER BY id")
    assert(query_err == nil and #rows == 4)
    assert(rows[1].id == 1 and rows[1].v == "alice")
    assert(rows[2].id == 2 and rows[2].v == "x")
    assert(#assert(db:query("SELECT * FROM exec_t WHERE id > 99")) == 0)
    local where = assert(db:query("SELECT v FROM exec_t WHERE v = ?", "b"))
    assert(#where == 1 and where[1].v == "b")

    -- the types of values
    db:execute("DROP TABLE IF EXISTS q_types")
    db:execute("CREATE TABLE q_types (id INT PRIMARY KEY, x DOUBLE, b BLOB, f BOOLEAN, d DECIMAL(6,2), big BIGINT)")
    assert(db:execute("INSERT INTO q_types VALUES (1, ?, ?, ?, 12.50, ?)", 3.14, "\0\1\2\254\255", true, 2 ^ 40) == 1)
    local typed = assert(db:query_one("SELECT x, b, f, d, big FROM q_types WHERE id = 1"))
    assert(typed.x == 3.14 and typed.b == "\0\1\2\254\255" and typed.f == true)
    assert(typed.d == "12.50" and typed.big == 2 ^ 40)

    -- query_one
    local row, one_err = db:query_one("SELECT id, v FROM exec_t WHERE id = ?", 1)
    assert(one_err == nil and row.id == 1 and row.v == "alice")
    local none, none_err = db:query_one("SELECT * FROM exec_t WHERE id = ?", 999)
    assert(none == nil and none_err == nil)

    -- prepare
    db:execute("DROP TABLE IF EXISTS p_t")
    db:execute("CREATE TABLE p_t (id INT PRIMARY KEY, v VARCHAR(64))")
    local ins = db:prepare("INSERT INTO p_t (id, v) VALUES (?, ?)")
    assert(ins:execute(1, "a") == 1)
    assert(ins:execute(2, "b") == 1)
    assert(ins:execute(3, "a") == 1)
    local sel = db:prepare("SELECT id, v FROM p_t WHERE v = ? ORDER BY id")
    local many = assert(sel:query("a"))
    assert(#many == 2 and many[1].id == 1 and many[2].id == 3)
    assert(assert(sel:query_one("b")).id == 2)
    local _, stmt_err = db:prepare("NOT VALID SQL"):execute()
    assert(stmt_err.kind == "database" and stmt_err.op == "sqlx_mysql.Statement:execute")

    -- close: idempotent, and everything after it fails
    db:close()
    db:close()
    local closed, closed_err = db:execute("SELECT 1")
    assert(closed == nil and closed_err.kind == "closed")
    assert(tostring(closed_err) == "sqlx_mysql.Database:execute: closed: database is closed")
    local _, stmt_closed = sel:query("a")
    assert(stmt_closed.kind == "closed")
"#;

/// The same script against a real MySQL server, as the linked module's own tests ran it:
/// `NEOC_TEST_MYSQL_URL=mysql://root:pw@127.0.0.1:3306/test cargo test --no-default-features --lib against_a_server
/// -- --ignored`. The script creates and drops its own tables (`exec_t`, `exec_null`, `q_types`, `p_t`).
#[test]
#[ignore = "needs a MySQL server: set NEOC_TEST_MYSQL_URL"]
fn against_a_server() {
    let url = std::env::var("NEOC_TEST_MYSQL_URL")
        .expect("NEOC_TEST_MYSQL_URL is the server to test against");
    let lua = lua();
    lua.globals().set("URL", url).unwrap();
    lua.load(SERVER_SCRIPT).exec().unwrap();
}

// ---------------------------------------------------------------- errors

#[test]
fn what_sqlx_reports_is_a_typed_error() {
    assert!(matches!(
        Error::from(sqlx::Error::PoolClosed),
        Error::Closed
    ));
    assert!(matches!(
        Error::from(sqlx::Error::PoolTimedOut),
        Error::PoolTimedOut
    ));
    let io = sqlx::Error::Io(std::io::Error::other("reset"));
    assert!(matches!(Error::from(io), Error::Connection { reason } if reason.contains("reset")));
    assert!(matches!(
        Error::from(sqlx::Error::Protocol("bad".into())),
        Error::Connection { .. }
    ));
    assert!(matches!(
        Error::from(sqlx::Error::Tls("no".into())),
        Error::Connection { .. }
    ));
    assert!(matches!(
        Error::from(sqlx::Error::RowNotFound),
        Error::Other { .. }
    ));
}

#[test]
fn a_violation_is_named_by_its_constraint() {
    let server = Server::start();
    for (number, violation) in [
        (1062_u16, "unique"),
        (1452, "foreign_key"),
        (1048, "not_null"),
        (3819, "check"),
    ] {
        let sql = format!("INSERT violating {number}");
        server.answer(
            &sql,
            Reply::Error {
                number,
                state: "23000".into(),
                message: format!("violates {violation}"),
            },
        );
        let lua = lua();
        lua.globals().set("URL", server.url()).unwrap();
        lua.globals().set("SQL", sql).unwrap();
        lua.globals().set("VIOLATION", violation).unwrap();
        lua.load(
            r#"
            local db = assert(sqlx_mysql.open(URL))
            local n, err = db:execute(SQL)
            assert(n == nil and err.kind == "constraint", err.kind)
            assert(err.violation == VIOLATION and err.code == "23000")
            assert(err.op == "sqlx_mysql.Database:execute")
            "#,
        )
        .exec()
        .unwrap();
    }
    assert_eq!(
        serde_json::to_string(&Violation::ForeignKey).unwrap(),
        "\"foreign_key\""
    );
}

#[test]
fn a_statement_the_server_refuses_is_a_database_error_with_its_code() {
    let server = Server::start();
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local n, err = db:execute("NOT VALID SQL")
        assert(n == nil and err.kind == "database" and err.code == "42000")
        assert(err.op == "sqlx_mysql.Database:execute")
        local rows, qerr = db:query("NOT VALID SQL")
        assert(rows == nil and qerr.kind == "database" and qerr.op == "sqlx_mysql.Database:query")
        local one, oerr = db:query_one("NOT VALID SQL")
        assert(one == nil and oerr.kind == "database" and oerr.op == "sqlx_mysql.Database:query_one")
        "#,
    );
}

#[test]
fn a_connection_that_breaks_is_a_connection_error() {
    let server = Server::start();
    server.answer("SELECT hangup", Reply::Hangup);
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local rows, err = db:query("SELECT hangup")
        assert(rows == nil and err.kind == "connection", err and err.kind)
        "#,
    );
}

#[test]
fn nothing_listening_is_a_connect_error() {
    let lua = lua();
    lua.globals()
        .set(
            "URL",
            format!("mysql://fixture@127.0.0.1:{}/fixture", closed_port()),
        )
        .unwrap();
    lua.load(
        r#"
        local db, err = sqlx_mysql.open(URL)
        assert(db == nil and err.kind == "connect" and err.op == "sqlx_mysql.open")
        assert(#err.reason > 0 and err.message == err.reason)
        "#,
    )
    .exec()
    .unwrap();
}

#[test]
fn a_server_that_does_not_speak_mysql_is_a_connect_error() {
    let lua = lua();
    let port = raw_port(Some(b"this is not mysql"));
    lua.globals()
        .set("URL", format!("mysql://fixture@127.0.0.1:{port}/fixture"))
        .unwrap();
    lua.load(
        r#"
        local db, err = sqlx_mysql.open(URL)
        assert(db == nil and err.kind == "connect")
        "#,
    )
    .exec()
    .unwrap();
}

// ---------------------------------------------------------------- calls

#[test]
fn execute_says_how_many_rows_it_changed() {
    let server = Server::start();
    server.answer("CREATE TABLE t (id INT)", Reply::command(0));
    server.answer("INSERT INTO t (id, v) VALUES (?, ?)", Reply::command(1));
    server.answer("UPDATE t SET v = ?", Reply::command(2));
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        assert(db:execute("CREATE TABLE t (id INT)") == 0)
        assert(db:execute("INSERT INTO t (id, v) VALUES (?, ?)", 1, "alice") == 1)
        assert(db:execute("UPDATE t SET v = ?", "x") == 2)
        "#,
    );
}

#[test]
fn a_parameter_binds_as_its_lua_type_says() {
    let server = Server::start();
    server.answer("INSERT params (?, ?, ?, ?, ?, ?, ?)", Reply::command(1));
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        assert(db:execute("INSERT params (?, ?, ?, ?, ?, ?, ?)", true, 7, 2 ^ 40, 2.5, "text", "\255\0", nil) == 1)
        "#,
    );
    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    let types: Vec<String> = seen[0]
        .types
        .iter()
        .map(|t| mysqlwire::type_name(*t))
        .collect();
    assert_eq!(
        types,
        [
            "tiny",
            "longlong",
            "longlong",
            "double",
            "var_string",
            "blob",
            "longlong"
        ]
    );
    assert_eq!(
        seen[0].values,
        [
            Some(vec![1]),
            Some(7_i64.to_le_bytes().to_vec()),
            Some((1_i64 << 40).to_le_bytes().to_vec()),
            Some(2.5_f64.to_le_bytes().to_vec()),
            Some(b"text".to_vec()),
            Some(vec![0xff, 0]),
            None,
        ]
    );
}

#[test]
fn a_number_past_what_bigint_holds_binds_as_double() {
    let server = Server::start();
    server.answer("INSERT big (?, ?, ?)", Reply::command(1));
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        assert(db:execute("INSERT big (?, ?, ?)", 2 ^ 63, -(2 ^ 63), 1 / 0) == 1)
        "#,
    );
    let types: Vec<String> = server.seen()[0]
        .types
        .iter()
        .map(|t| mysqlwire::type_name(*t))
        .collect();
    assert_eq!(types, ["double", "longlong", "double"]);
}

#[test]
fn a_row_is_a_table_from_column_name_to_value() {
    let server = Server::start();
    server.answer(
        "SELECT every kind",
        Reply::select(
            &[
                ("f", "bool"),
                ("ti", "tinyint"),
                ("s", "smallint"),
                ("i", "int"),
                ("u", "int unsigned"),
                ("big", "bigint"),
                ("ubig", "bigint unsigned"),
                ("r", "float"),
                ("x", "double"),
                ("d", "decimal"),
                ("v", "varchar"),
                ("c", "char"),
                ("t", "text"),
                ("j", "json"),
                ("e", "enum"),
                ("b", "blob"),
                ("vb", "varbinary"),
                ("bin", "binary"),
                ("missing", "varchar"),
            ],
            &[&[
                "true",
                "-7",
                "300",
                "100000",
                "65535",
                "1099511627776",
                "5",
                "0.5",
                "3.14",
                "12.50",
                "varying",
                "abc",
                "héllo",
                "{\"a\": 1}",
                "red",
                "\\x00010203fe",
                "\\x00ff",
                "\\x6162",
                "NULL",
            ]],
        ),
    );
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local row = assert(db:query_one("SELECT every kind"))
        assert(row.f == true and row.ti == -7 and row.s == 300 and row.i == 100000 and row.u == 65535)
        assert(row.big == 2 ^ 40 and row.ubig == 5 and row.r == 0.5 and row.x == 3.14)
        assert(row.d == "12.50" and row.v == "varying" and row.c == "abc" and row.t == "héllo")
        assert(row.j == '{"a": 1}' and row.e == "red")
        assert(row.b == "\0\1\2\3\254" and row.vb == "\0\255" and row.bin == "ab")
        assert(row.missing == nil)
        local all = assert(db:query("SELECT every kind"))
        assert(#all == 1 and all[1].big == 2 ^ 40)
        "#,
    );
}

#[test]
fn query_returns_every_row_in_order_and_query_one_the_first() {
    let server = Server::start();
    server.answer(
        "SELECT id, v FROM t",
        Reply::select(
            &[("id", "int"), ("v", "varchar")],
            &[&["1", "alice"], &["2", "x"], &["3", "b"]],
        ),
    );
    server.answer("SELECT none", Reply::select(&[("id", "int")], &[]));
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local all = assert(db:query("SELECT id, v FROM t"))
        assert(#all == 3 and all[1].v == "alice" and all[2].id == 2 and all[3].v == "b")
        local first = assert(db:query_one("SELECT id, v FROM t"))
        assert(first.id == 1)
        assert(#assert(db:query("SELECT none")) == 0)
        local none, err = db:query_one("SELECT none")
        assert(none == nil and err == nil)
        "#,
    );
}

#[test]
fn a_value_that_is_not_what_its_type_says_is_a_decode_error() {
    let server = Server::start();
    // text that is not UTF-8, in a column that says it is text
    server.answer(
        "SELECT broken text",
        Reply::select(&[("n", "int"), ("t", "varchar")], &[&["1", "\\xff"]]),
    );
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local text, err = db:query("SELECT broken text")
        assert(text == nil and err.kind == "decode" and err.column == "t", tostring(err))
        local one, one_err = db:query_one("SELECT broken text")
        assert(one == nil and one_err.kind == "decode" and one_err.column == "t")
        assert(tostring(one_err):find("sqlx_mysql.Database:query_one: decode: column t: ", 1, true), tostring(one_err))
        "#,
    );
}

// ---------------------------------------------------------------- the placeholder count

#[test]
fn a_call_with_the_wrong_number_of_values_is_refused_before_anything_runs() {
    let server = Server::start();
    server.answer("INSERT INTO t (id, v) VALUES (?, ?)", Reply::command(1));
    server.answer("INSERT INTO t (id) VALUES (?)", Reply::command(1));
    server.answer(
        "SELECT id FROM t WHERE id = ?",
        Reply::select(&[("id", "int")], &[]),
    );
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local short, short_err = db:execute("INSERT INTO t (id, v) VALUES (?, ?)", 3)
        assert(short == nil and short_err.kind == "parameter_count" and short_err.given == 1 and short_err.expected == 2)
        assert(tostring(short_err) == "sqlx_mysql.Database:execute: parameter_count: 1 values were given, the statement has 2 placeholders", tostring(short_err))
        local long, long_err = db:execute("INSERT INTO t (id) VALUES (?)", 3, nil)
        assert(long == nil and long_err.kind == "parameter_count" and long_err.given == 2 and long_err.expected == 1)
        local rows, rows_err = db:query("SELECT id FROM t WHERE id = ?")
        assert(rows == nil and rows_err.kind == "parameter_count" and rows_err.given == 0 and rows_err.expected == 1)
        local one, one_err = db:query_one("SELECT id FROM t WHERE id = ?", 1, 2)
        assert(one == nil and one_err.kind == "parameter_count" and one_err.given == 2)
        "#,
    );
    assert!(
        server.seen().is_empty(),
        "nothing was run: {:?}",
        server.seen()
    );
}

// ---------------------------------------------------------------- statements

#[test]
fn a_statement_runs_the_same_sql_on_the_pool_and_names_its_own_op() {
    let server = Server::start();
    server.answer("INSERT INTO p (id, v) VALUES (?, ?)", Reply::command(1));
    server.answer(
        "SELECT id, v FROM p WHERE v = ?",
        Reply::select(
            &[("id", "int"), ("v", "varchar")],
            &[&["1", "a"], &["3", "a"]],
        ),
    );
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local insert = db:prepare("INSERT INTO p (id, v) VALUES (?, ?)")
        for id = 1, 3 do
            assert(insert:execute(id, "a") == 1)
        end
        local select = db:prepare("SELECT id, v FROM p WHERE v = ?")
        local rows = assert(select:query("a"))
        assert(#rows == 2 and rows[1].id == 1 and rows[2].id == 3)
        assert(assert(select:query_one("a")).id == 1)

        local short, short_err = insert:execute(1)
        assert(short == nil and short_err.kind == "parameter_count" and short_err.given == 1 and short_err.expected == 2)
        assert(short_err.op == "sqlx_mysql.Statement:execute")
        local _, rows_err = select:query()
        assert(rows_err.kind == "parameter_count" and rows_err.op == "sqlx_mysql.Statement:query")
        local _, one_err = select:query_one()
        assert(one_err.kind == "parameter_count" and one_err.op == "sqlx_mysql.Statement:query_one")

        local bad = db:prepare("NOT VALID SQL")
        local _, bad_err = bad:execute()
        assert(bad_err.kind == "database" and bad_err.code == "42000" and bad_err.op == "sqlx_mysql.Statement:execute")
        local _, bad_rows = bad:query()
        assert(bad_rows.kind == "database" and bad_rows.op == "sqlx_mysql.Statement:query")
        local _, bad_one = bad:query_one()
        assert(bad_one.kind == "database" and bad_one.op == "sqlx_mysql.Statement:query_one")
        "#,
    );
    assert_eq!(server.seen().len(), 5);
}

#[test]
fn the_same_statement_is_prepared_once_per_connection_and_run_again_and_again() {
    let server = Server::start();
    server.answer("SELECT 1", Reply::select(&[("one", "int")], &[&["1"]]));
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        for _ = 1, 5 do
            assert(assert(db:query_one("SELECT 1")).one == 1)
        end
        "#,
    );
    assert_eq!(server.seen().len(), 5);
    // a connection prepares a statement once and keeps it (a call that finds every connection still on its way back
    // to the pool opens another, which prepares it for itself)
    let prepared = server.prepared();
    assert!(
        !prepared.is_empty() && prepared.len() <= server.connections(),
        "{prepared:?} on {} connections",
        server.connections()
    );
}

// ---------------------------------------------------------------- closing

#[test]
fn close_is_idempotent_and_every_later_call_fails_closed() {
    let server = Server::start();
    server.answer("SELECT 1", Reply::select(&[("one", "int")], &[&["1"]]));
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local statement = db:prepare("SELECT 1")
        assert(assert(db:query_one("SELECT 1")).one == 1)
        db:close()
        db:close()
        for name, call in {
            execute = function() return db:execute("SELECT 1") end,
            query = function() return db:query("SELECT 1") end,
            query_one = function() return db:query_one("SELECT 1") end,
        } do
            local value, err = call()
            assert(value == nil and err.kind == "closed", name)
            assert(tostring(err) == "sqlx_mysql.Database:" .. name .. ": closed: database is closed")
        end
        for name, call in {
            execute = function() return statement:execute() end,
            query = function() return statement:query() end,
            query_one = function() return statement:query_one() end,
        } do
            local value, err = call()
            assert(value == nil and err.kind == "closed", name)
            assert(tostring(err) == "sqlx_mysql.Statement:" .. name .. ": closed: database is closed")
        end
        "#,
    );
}

#[test]
fn close_waits_until_its_connections_have_said_goodbye() {
    let server = Server::start();
    server.answer("SELECT 1", Reply::select(&[("one", "int")], &[&["1"]]));
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        assert(assert(db:query_one("SELECT 1")).one == 1)
        db:close()
        "#,
    );
    wait_for_quits(&server, server.connections());
    assert!(server.connections() >= 1);
}

#[test]
fn a_database_that_is_collected_closes_its_connections_and_waits_for_them() {
    let server = Server::start();
    server.answer("SELECT 1", Reply::select(&[("one", "int")], &[&["1"]]));
    let lua = lua();
    lua.globals().set("URL", server.url()).unwrap();
    lua.load(
        r#"
        do
            local db = assert(sqlx_mysql.open(URL))
            assert(assert(db:query_one("SELECT 1")).one == 1)
        end
        collectgarbage()
        collectgarbage()
        "#,
    )
    .exec()
    .unwrap();
    drop(lua);
    wait_for_quits(&server, server.connections());
    assert!(server.connections() >= 1);
}

#[test]
fn a_statement_keeps_the_pool_open_after_its_database_is_collected() {
    let server = Server::start();
    server.answer("SELECT 1", Reply::select(&[("one", "int")], &[&["1"]]));
    run(
        &server,
        r#"
        local statement
        do
            local db = assert(sqlx_mysql.open(URL))
            statement = db:prepare("SELECT 1")
        end
        collectgarbage()
        collectgarbage()
        assert(assert(statement:query_one()).one == 1)
        "#,
    );
}

#[test]
fn a_database_dropped_inside_a_runtime_does_not_wait_there() {
    let server = Server::start();
    server.answer("SELECT 1", Reply::select(&[("one", "int")], &[&["1"]]));
    let lua = lua();
    lua.globals().set("URL", server.url()).unwrap();
    lua.load(
        r#"
        db = assert(sqlx_mysql.open(URL))
        assert(assert(db:query_one("SELECT 1")).one == 1)
        "#,
    )
    .exec()
    .unwrap();
    // `block_on` is refused inside a runtime: the database is released there without waiting, and does not panic
    let host = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    host.block_on(async move { drop(lua) });
}

#[test]
fn arguments_that_are_not_values_are_refused_naming_the_argument() {
    let server = Server::start();
    server.answer("SELECT 1", Reply::select(&[("one", "int")], &[&["1"]]));
    run(
        &server,
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local ok, e = pcall(db.query, db, { "not", "sql" })
        assert(not ok and tostring(e):find("sqlx_mysql.Database:query: argument #1 'sql'", 1, true), tostring(e))
        local ok2, e2 = pcall(db.execute, db, "SELECT 1", {})
        assert(not ok2 and tostring(e2):find("sqlx_mysql.Database:execute", 1, true), tostring(e2))
        "#,
    );
}

/// What a real server's column types come back as, through prepared statements (the binary protocol): the types the
/// README lists as text or numbers, the limits this port keeps from the linked module (dates and times, `YEAR` and a
/// number past the signed range of its column are not read as their text or value) and the cast that works around
/// them. Run as `against_a_server`.
#[test]
#[ignore = "needs a MySQL server: set NEOC_TEST_MYSQL_URL"]
fn against_a_server_column_types() {
    let url = std::env::var("NEOC_TEST_MYSQL_URL")
        .expect("NEOC_TEST_MYSQL_URL is the server to test against");
    let lua = lua();
    lua.globals().set("URL", url).unwrap();
    lua.load(
        r#"
        local db = assert(sqlx_mysql.open(URL))
        local function ok(value, err) if value == nil then error(tostring(err), 2) end return value end
        db:execute("DROP TABLE IF EXISTS types_t")
        ok(db:execute([[CREATE TABLE types_t (id INT PRIMARY KEY, d DATE, dt DATETIME, t TIME, y YEAR, j JSON,
          e ENUM('red','green'), s SET('a','b'), iu INT UNSIGNED, bu BIGINT UNSIGNED, mu MEDIUMINT, small SMALLINT,
          f FLOAT, dc DECIMAL(10,2), tx TEXT, vb VARBINARY(8), bin BINARY(4), flag BOOLEAN)]]))
        ok(db:execute([[INSERT INTO types_t VALUES (1, '2024-05-06', '2024-05-06 07:08:09', '10:11:12', 2024, '{"a": [1, 2]}',
          'green', 'a,b', 4294967295, 18446744073709551615, -5, -3, 1.5, 12.50, 'text', 'vb', 'ab', 1)]]))

        -- the types that read as themselves
        local row = ok(db:query_one("SELECT j, e, s, mu, small, f, dc, tx, vb, bin, flag FROM types_t"))
        assert(row.j == '{"a": [1, 2]}' and row.e == "green" and row.s == "a,b")
        assert(row.mu == -5 and row.small == -3 and row.f == 1.5 and row.dc == "12.50")
        assert(row.tx == "text" and row.vb == "vb" and row.bin == "ab\0\0" and row.flag == true)

        -- dates, times and YEAR are not read as text over the binary protocol: a decode error naming the column
        for _, column in { "d", "dt", "y" } do
            local value, err = db:query_one("SELECT " .. column .. " FROM types_t")
            assert(value == nil and err.kind == "decode" and err.column == column, column)
        end
        -- cast to text in the SQL
        local cast = ok(db:query_one("SELECT CAST(d AS CHAR) AS d, CAST(dt AS CHAR) AS dt, CAST(t AS CHAR) AS t, CAST(y AS CHAR) AS y FROM types_t"))
        assert(cast.d == "2024-05-06" and cast.dt == "2024-05-06 07:08:09" and cast.t == "10:11:12" and cast.y == "2024")

        -- an unsigned number is read as a signed 64-bit integer: past the signed range it comes back negative
        local unsigned = ok(db:query_one("SELECT iu, bu FROM types_t"))
        assert(unsigned.iu == -1 and unsigned.bu == -1)
        local cast_unsigned = ok(db:query_one("SELECT CAST(iu AS CHAR) AS iu, CAST(bu AS CHAR) AS bu FROM types_t"))
        assert(cast_unsigned.iu == "4294967295" and cast_unsigned.bu == "18446744073709551615")

        db:execute("DROP TABLE types_t")
        db:close()
        "#,
    )
    .exec()
    .unwrap();
}
