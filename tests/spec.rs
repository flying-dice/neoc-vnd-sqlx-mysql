//! The executable spec: the Gherkin features in `features/`, plus the standard ones neoc-module-spec ships (require,
//! types, performance), run against the built module as a black box by the neoc module kit (`neoc-kit spec`).
//!
//! The stories need a MySQL server, and the spec has none to lean on (CI has no service, a developer's machine may
//! have none): so each scenario that connects starts the loopback server of `tests/support/mysqlwire.rs` (127.0.0.1, a
//! free port, the wire protocol, the statements the scenario registers) or uses a loopback port nothing listens on.
//! Nothing here reaches the network. The same operations against a real MySQL are the unit tests `against_a_server`
//! and `against_a_server_column_types` (README, "Develop").

#[path = "support/mysqlwire.rs"]
mod mysqlwire;

use std::process::Output;
use std::time::{Duration, Instant};

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use mysqlwire::{Reply, Server, closed_port, encode, raw_port, type_name};
use neoc_module_spec::{Spec, run_script};

/// What a scenario has so far: its server and the script it ran.
#[derive(Default)]
struct Scenario {
    server: Option<Server>,
    script: Option<Output>,
}

impl Scenario {
    fn server(&mut self) -> &Server {
        self.server
            .as_ref()
            .expect("a Given step started the server")
    }
}

// ---------------------------------------------------------------- the server

#[given(regex = r"^a MySQL server$")]
fn a_server(world: &mut Spec) {
    world.state::<Scenario>().server = Some(Server::start());
}

#[given(regex = r#"^the server answers "([^"]+)" with (\d+) rows? changed$"#)]
fn answers_command(world: &mut Spec, sql: String, affected: u64) {
    world
        .state::<Scenario>()
        .server()
        .answer(&sql, Reply::command(affected));
}

/// The table's header cells are `name:type` (a type of the fixture's list: int, bigint, varchar, blob ...), each row's
/// cells the values: `NULL` for NULL, `\x` and hex for bytes, anything else the value's spelling.
#[given(regex = r#"^the server answers "([^"]+)" with rows:$"#)]
fn answers_rows(world: &mut Spec, step: &Step, sql: String) {
    let table = step.table.as_ref().expect("the step has a table");
    let columns: Vec<(String, String)> = table.rows[0]
        .iter()
        .map(|cell| {
            let (name, kind) = cell.split_once(':').expect("a header cell is name:type");
            (name.to_owned(), kind.to_owned())
        })
        .collect();
    let rows = table.rows[1..]
        .iter()
        .map(|row| {
            row.iter()
                .zip(&columns)
                .map(|(text, (_, kind))| encode(kind, text))
                .collect()
        })
        .collect();
    let reply = Reply::Rows {
        columns,
        rows,
        affected: 0,
    };
    world.state::<Scenario>().server().answer(&sql, reply);
}

#[given(regex = r#"^the server answers "([^"]+)" with the error (\d+) (\w+) "([^"]+)"$"#)]
fn answers_error(world: &mut Spec, sql: String, number: u16, state: String, message: String) {
    world.state::<Scenario>().server().answer(
        &sql,
        Reply::Error {
            number,
            state,
            message,
        },
    );
}

#[given(regex = r#"^the server answers "([^"]+)" by hanging up$"#)]
fn answers_hangup(world: &mut Spec, sql: String) {
    world
        .state::<Scenario>()
        .server()
        .answer(&sql, Reply::Hangup);
}

/// The first time the server was sent `sql`.
fn first_sent(world: &mut Spec, sql: &str) -> mysqlwire::Seen {
    let seen = world.state::<Scenario>().server().seen();
    seen.iter()
        .find(|seen| seen.sql == sql)
        .cloned()
        .unwrap_or_else(|| panic!("the server was never sent {sql:?}: {seen:?}"))
}

#[then(regex = r#"^the server was sent "([^"]+)" with the parameter types (.+)$"#)]
fn was_sent(world: &mut Spec, sql: String, types: String) {
    let wanted: Vec<&str> = types.split(", ").collect();
    let got: Vec<String> = first_sent(world, &sql)
        .types
        .iter()
        .map(|code| type_name(*code))
        .collect();
    assert_eq!(got, wanted, "the parameter types of {sql:?}");
}

#[then(regex = r#"^the server was sent "([^"]+)" with no parameters$"#)]
fn was_sent_bare(world: &mut Spec, sql: String) {
    let sent = first_sent(world, &sql);
    assert!(sent.types.is_empty() && sent.values.is_empty(), "{sent:?}");
}

#[then(regex = r#"^the server was sent "([^"]+)" with the parameter bytes (.+)$"#)]
fn was_sent_bytes(world: &mut Spec, sql: String, bytes: String) {
    let wanted: Vec<Option<Vec<u8>>> = bytes
        .split(", ")
        .map(|cell| match cell {
            "NULL" => None,
            text => Some(text.trim_matches('\'').as_bytes().to_vec()),
        })
        .collect();
    assert_eq!(
        first_sent(world, &sql).values,
        wanted,
        "the parameter bytes of {sql:?}"
    );
}

#[then(regex = r#"^the server was sent "([^"]+)" (\d+) times$"#)]
fn was_sent_times(world: &mut Spec, sql: String, times: usize) {
    let seen = world.state::<Scenario>().server().seen();
    let count = seen.iter().filter(|seen| seen.sql == sql).count();
    assert_eq!(count, times, "how often the server was sent {sql:?}");
}

#[then(regex = r#"^the server was never sent "([^"]+)"$"#)]
fn never_sent(world: &mut Spec, sql: String) {
    let seen = world.state::<Scenario>().server().seen();
    assert!(
        seen.iter().all(|seen| seen.sql != sql),
        "the server was sent {sql:?}: {seen:?}"
    );
}

#[then(regex = r"^every connection said goodbye to the server$")]
fn said_goodbye(world: &mut Spec) {
    let server = world.state::<Scenario>().server().clone();
    let end = Instant::now() + Duration::from_secs(10);
    // the server reads each goodbye on a thread of its own, so it may be a moment behind the module
    while server.quits() < server.connections() {
        assert!(
            Instant::now() < end,
            "{} of {} connections said goodbye",
            server.quits(),
            server.connections()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(server.connections() >= 1, "no connection was made");
}

// ---------------------------------------------------------------- scripts

/// Runs `code` with `sqlx_mysql` bound to the module and `{url}`, `{closed}` and `{garbage}` replaced: the scenario's
/// server (a MySQL URL), a loopback port nothing listens on, and one whose server answers anything with bytes that
/// are not the protocol.
fn run(world: &mut Spec, code: &str) {
    let scenario = world.state::<Scenario>();
    let url = scenario
        .server
        .as_ref()
        .map(Server::url)
        .unwrap_or_default();
    let code = code
        .replace("{url}", &url)
        .replace("{closed}", &closed_port().to_string())
        .replace(
            "{garbage}",
            &raw_port(Some(b"this is not MySQL")).to_string(),
        );
    let script = format!("local sqlx_mysql = require(\"sqlx_mysql\")\n{code}\n");
    scenario.script = Some(run_script(&script));
}

#[when(regex = r"^I run: (.+)$")]
fn run_line(world: &mut Spec, code: String) {
    run(world, &code);
}

#[when(regex = r"^I run:$")]
fn run_block(world: &mut Spec, step: &Step) {
    let code = step.docstring.clone().expect("the step has a docstring");
    run(world, &code);
}

#[then(regex = r"^the script succeeds$")]
fn succeeds(world: &mut Spec) {
    let output = world
        .state::<Scenario>()
        .script
        .take()
        .expect("a When step ran a script");
    assert!(
        output.status.success(),
        "the script failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn main() {
    neoc_module_spec::run(env!("CARGO_MANIFEST_DIR"));
}
