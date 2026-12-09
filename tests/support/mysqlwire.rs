//! A loopback MySQL server for the module's spec, unit tests and unit benches: the wire protocol's handshake and its
//! prepared statement commands (COM_STMT_PREPARE, COM_STMT_EXECUTE, COM_STMT_CLOSE, COM_PING, COM_QUIT) and the session setup text query, answering the
//! statements a test registers and recording what each one was sent. It listens on 127.0.0.1 on a free port, one thread
//! per connection, and never leaves the machine.
//!
//! It is not a database: it has no tables and runs no SQL. A statement is answered by its exact text. Text a test did
//! not register is refused the way a server refuses SQL it cannot parse (error 1064, SQLSTATE `42000`, at prepare), so
//! a test that asks the wrong thing fails rather than passing on silence. What it does check is the client's half of
//! the protocol: how many placeholders the module's SQL has (reported at prepare, as a server does), the parameter
//! types the module binds (`Seen::types`), their bytes (`Seen::values`), and how the module reads every kind of value
//! the server sends in the binary format sqlx asks for. A server that only needs the user name accepts any login (no
//! password), and TLS is not offered.
//!
//! Included, with `#[path]`, by `tests/spec.rs`, `src/lib_tests.rs` and `benches/units.rs`; each uses a part of it.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

/// The parts of a column definition that make sqlx name its type: the protocol type, the flags and the collation, and
/// the display width (a `TINYINT(1)` is `BOOLEAN`).
struct Kind {
    name: &'static str,
    code: u8,
    flags: u16,
    charset: u16,
    width: u32,
}

const UNSIGNED: u16 = 32;
const BLOB: u16 = 16;
const BINARY: u16 = 128;
const ENUM: u16 = 256;
const NUM: u16 = 32768;
const UTF8: u16 = 255;
const BINARY_SET: u16 = 63;

/// The column types a story can ask for, by name.
const KINDS: &[Kind] = &[
    Kind {
        name: "bool",
        code: 0x01,
        flags: NUM,
        charset: BINARY_SET,
        width: 1,
    },
    Kind {
        name: "tinyint",
        code: 0x01,
        flags: NUM,
        charset: BINARY_SET,
        width: 4,
    },
    Kind {
        name: "smallint",
        code: 0x02,
        flags: NUM,
        charset: BINARY_SET,
        width: 6,
    },
    Kind {
        name: "int",
        code: 0x03,
        flags: NUM,
        charset: BINARY_SET,
        width: 11,
    },
    Kind {
        name: "int unsigned",
        code: 0x03,
        flags: NUM | UNSIGNED,
        charset: BINARY_SET,
        width: 10,
    },
    Kind {
        name: "bigint",
        code: 0x08,
        flags: NUM,
        charset: BINARY_SET,
        width: 20,
    },
    Kind {
        name: "bigint unsigned",
        code: 0x08,
        flags: NUM | UNSIGNED,
        charset: BINARY_SET,
        width: 20,
    },
    Kind {
        name: "float",
        code: 0x04,
        flags: NUM,
        charset: BINARY_SET,
        width: 12,
    },
    Kind {
        name: "double",
        code: 0x05,
        flags: NUM,
        charset: BINARY_SET,
        width: 22,
    },
    Kind {
        name: "decimal",
        code: 0xf6,
        flags: NUM,
        charset: BINARY_SET,
        width: 8,
    },
    Kind {
        name: "varchar",
        code: 0xfd,
        flags: 0,
        charset: UTF8,
        width: 256,
    },
    Kind {
        name: "char",
        code: 0xfe,
        flags: 0,
        charset: UTF8,
        width: 16,
    },
    Kind {
        name: "text",
        code: 0xfc,
        flags: BLOB,
        charset: UTF8,
        width: 65535,
    },
    Kind {
        name: "json",
        code: 0xf5,
        flags: BLOB | BINARY,
        charset: BINARY_SET,
        width: 0xffff_ffff,
    },
    Kind {
        name: "enum",
        code: 0xfe,
        flags: ENUM,
        charset: UTF8,
        width: 16,
    },
    Kind {
        name: "blob",
        code: 0xfc,
        flags: BLOB | BINARY,
        charset: BINARY_SET,
        width: 65535,
    },
    Kind {
        name: "varbinary",
        code: 0xfd,
        flags: BINARY,
        charset: BINARY_SET,
        width: 256,
    },
    Kind {
        name: "binary",
        code: 0xfe,
        flags: BINARY,
        charset: BINARY_SET,
        width: 16,
    },
];

fn kind(name: &str) -> &'static Kind {
    KINDS
        .iter()
        .find(|known| known.name == name)
        .unwrap_or_else(|| panic!("the fixture does not know the column type {name}"))
}

/// The name of a protocol type code (what a `Seen::types` entry is called in a story): the types sqlx binds.
pub fn type_name(code: u8) -> String {
    match code {
        0x01 => "tiny".to_owned(),
        0x05 => "double".to_owned(),
        0x06 => "null".to_owned(),
        0x08 => "longlong".to_owned(),
        0xfc => "blob".to_owned(),
        0xfd => "var_string".to_owned(),
        other => format!("type {other}"),
    }
}

/// A value in the binary format of its column type, as a server sends it: `None` is `NULL`. The text is the value's
/// spelling: a number, `true` or `false`, plain text, or `\x` and hex for bytes (also for a column of any type, to
/// send bytes that are no value of it).
pub fn encode(type_name: &str, text: &str) -> Option<Vec<u8>> {
    if text == "NULL" {
        return None;
    }
    let code = kind(type_name).code;
    let bytes: Vec<u8> = match text.strip_prefix("\\x") {
        Some(hex) => (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex digits"))
            .collect(),
        None => match code {
            0x01 if type_name == "bool" => vec![u8::from(text == "true")],
            0x01 => text
                .parse::<i8>()
                .expect("a tinyint")
                .to_le_bytes()
                .to_vec(),
            0x02 => text
                .parse::<i16>()
                .expect("a smallint")
                .to_le_bytes()
                .to_vec(),
            0x03 if type_name.ends_with("unsigned") => {
                text.parse::<u32>().expect("an int").to_le_bytes().to_vec()
            }
            0x03 => text.parse::<i32>().expect("an int").to_le_bytes().to_vec(),
            0x08 if type_name.ends_with("unsigned") => text
                .parse::<u64>()
                .expect("a bigint")
                .to_le_bytes()
                .to_vec(),
            0x08 => text
                .parse::<i64>()
                .expect("a bigint")
                .to_le_bytes()
                .to_vec(),
            0x04 => text.parse::<f32>().expect("a float").to_le_bytes().to_vec(),
            0x05 => text
                .parse::<f64>()
                .expect("a double")
                .to_le_bytes()
                .to_vec(),
            _ => text.as_bytes().to_vec(),
        },
    };
    // numbers are sent as themselves (hex bytes as they are, however many), everything else with its length in front
    if matches!(code, 0x01..=0x05 | 0x08) {
        return Some(bytes);
    }
    let mut out = Vec::new();
    put_lenenc(&mut out, bytes.len() as u64);
    out.extend(bytes);
    Some(out)
}

/// What a statement is answered with.
#[derive(Clone)]
pub enum Reply {
    /// A statement that returns rows (none, with no columns, for one that changes `affected` rows): the columns, each
    /// a name and a type of `KINDS`, and the rows, their values already `encode`d.
    Rows {
        columns: Vec<(String, String)>,
        rows: Vec<Vec<Option<Vec<u8>>>>,
        affected: u64,
    },
    /// An error packet when the statement is executed: its error number, SQLSTATE and message.
    Error {
        number: u16,
        state: String,
        message: String,
    },
    /// The connection is closed when the statement is executed.
    Hangup,
}

impl Reply {
    /// A statement that changes `affected` rows and returns none.
    pub fn command(affected: u64) -> Self {
        Self::Rows {
            columns: Vec::new(),
            rows: Vec::new(),
            affected,
        }
    }

    /// A SELECT: columns as `(name, type)` and rows as the values' spellings (`encode`).
    pub fn select(columns: &[(&str, &str)], rows: &[&[&str]]) -> Self {
        Self::Rows {
            columns: columns
                .iter()
                .map(|(name, kind)| ((*name).to_owned(), (*kind).to_owned()))
                .collect(),
            rows: rows
                .iter()
                .map(|row| {
                    row.iter()
                        .zip(columns)
                        .map(|(text, (_, kind))| encode(kind, text))
                        .collect()
                })
                .collect(),
            affected: 0,
        }
    }
}

/// One statement as the client sent it: its text, the types it bound its parameters as and their bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub sql: String,
    pub types: Vec<u8>,
    pub values: Vec<Option<Vec<u8>>>,
}

#[derive(Default)]
struct State {
    replies: HashMap<String, Reply>,
    seen: Vec<Seen>,
    prepared: Vec<String>,
    connections: usize,
    quits: usize,
}

/// A running fixture server.
#[derive(Clone)]
pub struct Server {
    pub port: u16,
    state: Arc<Mutex<State>>,
}

impl Server {
    /// Starts a server on a free loopback port; it serves until the process ends.
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("the fixture binds a loopback port");
        let port = listener.local_addr().expect("address").port();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                shared.lock().expect("state").connections += 1;
                let state = Arc::clone(&shared);
                thread::spawn(move || {
                    let _ = serve(stream, &state);
                });
            }
        });
        Self { port, state }
    }

    /// The URL of the database `fixture` on this server, as a script gives it to `open`.
    pub fn url(&self) -> String {
        format!("mysql://fixture@127.0.0.1:{}/fixture", self.port)
    }

    /// Answers `sql` with `reply` from now on.
    pub fn answer(&self, sql: &str, reply: Reply) {
        self.state
            .lock()
            .expect("state")
            .replies
            .insert(sql.to_owned(), reply);
    }

    /// Every statement executed so far, in order (a statement is recorded when its parameters arrive).
    pub fn seen(&self) -> Vec<Seen> {
        self.state.lock().expect("state").seen.clone()
    }

    /// Every statement prepared so far, in order: a statement that stays prepared on a connection is prepared once.
    pub fn prepared(&self) -> Vec<String> {
        self.state.lock().expect("state").prepared.clone()
    }

    /// How many connections the server has accepted.
    pub fn connections(&self) -> usize {
        self.state.lock().expect("state").connections
    }

    /// How many connections said goodbye (COM_QUIT) before closing: what a pool does when it is closed.
    pub fn quits(&self) -> usize {
        self.state.lock().expect("state").quits
    }
}

/// A loopback port nothing listens on.
pub fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("address")
        .port()
}

/// A loopback port whose server accepts every connection and says nothing, ever, or, with `bytes`, sends them at once
/// and closes. Returns its port.
pub fn raw_port(bytes: Option<&'static [u8]>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the fixture binds a loopback port");
    let port = listener.local_addr().expect("address").port();
    thread::spawn(move || {
        let mut held = Vec::new();
        for mut stream in listener.incoming().flatten() {
            match bytes {
                Some(bytes) => {
                    let _ = stream.write_all(bytes);
                }
                None => held.push(stream),
            }
        }
    });
    port
}

fn put_lenenc(out: &mut Vec<u8>, value: u64) {
    match value {
        0..=250 => out.push(value as u8),
        251..=0xffff => {
            out.push(0xfc);
            out.extend((value as u16).to_le_bytes());
        }
        0x1_0000..=0xff_ffff => {
            out.push(0xfd);
            out.extend(&(value as u32).to_le_bytes()[..3]);
        }
        _ => {
            out.push(0xfe);
            out.extend(value.to_le_bytes());
        }
    }
}

fn put_lenenc_str(out: &mut Vec<u8>, text: &str) {
    put_lenenc(out, text.len() as u64);
    out.extend(text.as_bytes());
}

/// A length-encoded integer at the start of `bytes`, and what follows it.
fn get_lenenc(bytes: &[u8]) -> (u64, &[u8]) {
    match bytes[0] {
        0xfc => (
            u64::from(u16::from_le_bytes([bytes[1], bytes[2]])),
            &bytes[3..],
        ),
        0xfd => (
            u64::from(u32::from_le_bytes([bytes[1], bytes[2], bytes[3], 0])),
            &bytes[4..],
        ),
        0xfe => (
            u64::from_le_bytes(bytes[1..9].try_into().expect("8 bytes")),
            &bytes[9..],
        ),
        first => (u64::from(first), &bytes[1..]),
    }
}

/// A packet's payload, read off the stream with its sequence number.
fn read_packet(stream: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut header = [0_u8; 4];
    stream.read_exact(&mut header)?;
    let mut body = vec![0_u8; u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize];
    stream.read_exact(&mut body)?;
    Ok((header[3], body))
}

/// A packet with its header: the payload's length and the sequence number, which counts up through a reply.
fn packet(sequence: &mut u8, payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_le_bytes()[..3].to_vec();
    out.push(*sequence);
    *sequence = sequence.wrapping_add(1);
    out.extend(payload);
    out
}

const STATUS_AUTOCOMMIT: u16 = 2;

fn ok(sequence: &mut u8, affected: u64) -> Vec<u8> {
    let mut payload = vec![0x00];
    put_lenenc(&mut payload, affected);
    put_lenenc(&mut payload, 0); // last insert id
    payload.extend(STATUS_AUTOCOMMIT.to_le_bytes());
    payload.extend(0_u16.to_le_bytes()); // warnings
    packet(sequence, &payload)
}

fn eof(sequence: &mut u8) -> Vec<u8> {
    let mut payload = vec![0xfe];
    payload.extend(0_u16.to_le_bytes());
    payload.extend(STATUS_AUTOCOMMIT.to_le_bytes());
    packet(sequence, &payload)
}

fn error(sequence: &mut u8, number: u16, state: &str, message: &str) -> Vec<u8> {
    let mut payload = vec![0xff];
    payload.extend(number.to_le_bytes());
    payload.push(b'#');
    payload.extend(state.as_bytes());
    payload.extend(message.as_bytes());
    packet(sequence, &payload)
}

fn column_definition(sequence: &mut u8, name: &str, column: &Kind) -> Vec<u8> {
    let mut payload = Vec::new();
    for text in ["def", "fixture", "t", "t", name, name] {
        put_lenenc_str(&mut payload, text);
    }
    payload.push(0x0c);
    payload.extend(column.charset.to_le_bytes());
    payload.extend(column.width.to_le_bytes());
    payload.push(column.code);
    payload.extend(column.flags.to_le_bytes());
    payload.push(0); // decimals
    payload.extend([0, 0]);
    packet(sequence, &payload)
}

fn handshake() -> Vec<u8> {
    // CLIENT_LONG_PASSWORD, LONG_FLAG, CONNECT_WITH_DB, PROTOCOL_41, TRANSACTIONS, SECURE_CONNECTION, PLUGIN_AUTH
    let capabilities: u32 = 1 | 4 | 8 | 512 | 8192 | (1 << 15) | (1 << 19);
    let mut payload = vec![10];
    payload.extend(b"8.0.0-fixture\0");
    payload.extend(7_u32.to_le_bytes()); // connection id
    payload.extend(b"abcdefgh"); // the first part of the nonce
    payload.push(0);
    payload.extend((capabilities as u16).to_le_bytes());
    payload.push(45); // utf8mb4_general_ci
    payload.extend(STATUS_AUTOCOMMIT.to_le_bytes());
    payload.extend(((capabilities >> 16) as u16).to_le_bytes());
    payload.push(21); // the nonce's length
    payload.extend([0_u8; 10]);
    payload.extend(b"ijklmnopqrst\0"); // the rest of the nonce
    payload.extend(b"mysql_native_password\0");
    let mut sequence = 0;
    packet(&mut sequence, &payload)
}

/// The type codes and bytes of the parameters of a COM_STMT_EXECUTE, `count` of them.
fn parameters(mut rest: &[u8], count: usize) -> (Vec<u8>, Vec<Option<Vec<u8>>>) {
    if count == 0 {
        return (Vec::new(), Vec::new());
    }
    let bitmap = &rest[..count.div_ceil(8)];
    rest = &rest[bitmap.len()..];
    assert_eq!(rest[0], 1, "the client sends the parameter types");
    rest = &rest[1..];
    let types: Vec<u8> = (0..count).map(|at| rest[at * 2]).collect();
    rest = &rest[count * 2..];
    let mut values = Vec::new();
    for (at, code) in types.iter().enumerate() {
        if bitmap[at / 8] & (1 << (at % 8)) != 0 {
            values.push(None);
            continue;
        }
        let length = match code {
            0x01 => 1,
            0x05 | 0x08 => 8,
            0xfc..=0xfe => {
                let (length, after) = get_lenenc(rest);
                rest = after;
                length as usize
            }
            other => panic!("the fixture does not read parameters of type {other}"),
        };
        values.push(Some(rest[..length].to_vec()));
        rest = &rest[length..];
    }
    (types, values)
}

/// A prepared statement of one connection.
struct Statement {
    sql: String,
    placeholders: usize,
}

fn serve(mut stream: TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    stream.write_all(&handshake())?;
    let (sequence, _login) = read_packet(&mut stream)?;
    let mut next = sequence + 1;
    stream.write_all(&ok(&mut next, 0))?;

    let mut statements: HashMap<u32, Statement> = HashMap::new();
    let mut ids = 0_u32;
    loop {
        let (_, command) = read_packet(&mut stream)?;
        let mut sequence = 1_u8;
        match command[0] {
            0x01 => {
                state.lock().expect("state").quits += 1;
                return Ok(());
            }
            0x0e => stream.write_all(&ok(&mut sequence, 0))?,
            // the session setup sqlx sends after connecting (`SET sql_mode=..., time_zone=..., NAMES ...`) is accepted;
            // no other text query is, so a statement can only be reached through the prepared statement commands
            0x03 => {
                let sql = String::from_utf8_lossy(&command[1..]).into_owned();
                if sql.starts_with("SET ") {
                    stream.write_all(&ok(&mut sequence, 0))?;
                } else {
                    let message =
                        format!("the fixture answers no text query but the session setup: {sql}");
                    stream.write_all(&error(&mut sequence, 1235, "42000", &message))?;
                }
            }
            0x16 => {
                let sql = String::from_utf8_lossy(&command[1..]).into_owned();
                let reply = state.lock().expect("state").replies.get(&sql).cloned();
                let Some(reply) = reply else {
                    let message = format!(
                        "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near '{sql}' at line 1"
                    );
                    stream.write_all(&error(&mut sequence, 1064, "42000", &message))?;
                    continue;
                };
                state.lock().expect("state").prepared.push(sql.clone());
                ids += 1;
                let placeholders = sql.matches('?').count();
                let columns = match &reply {
                    Reply::Rows { columns, .. } => columns.clone(),
                    _ => Vec::new(),
                };
                let mut payload = vec![0x00];
                payload.extend(ids.to_le_bytes());
                payload.extend((columns.len() as u16).to_le_bytes());
                payload.extend((placeholders as u16).to_le_bytes());
                payload.push(0);
                payload.extend(0_u16.to_le_bytes());
                let mut out = packet(&mut sequence, &payload);
                if placeholders > 0 {
                    for _ in 0..placeholders {
                        out.extend(column_definition(&mut sequence, "?", kind("varchar")));
                    }
                    out.extend(eof(&mut sequence));
                }
                if !columns.is_empty() {
                    for (name, column) in &columns {
                        out.extend(column_definition(&mut sequence, name, kind(column)));
                    }
                    out.extend(eof(&mut sequence));
                }
                stream.write_all(&out)?;
                statements.insert(ids, Statement { sql, placeholders });
            }
            0x17 => {
                let id = u32::from_le_bytes(command[1..5].try_into().expect("4 bytes"));
                let statement = &statements[&id];
                let (types, values) = parameters(&command[10..], statement.placeholders);
                let reply = {
                    let mut state = state.lock().expect("state");
                    state.seen.push(Seen {
                        sql: statement.sql.clone(),
                        types,
                        values,
                    });
                    state.replies[&statement.sql].clone()
                };
                match reply {
                    Reply::Rows {
                        columns,
                        rows,
                        affected,
                    } if columns.is_empty() => {
                        debug_assert!(rows.is_empty());
                        stream.write_all(&ok(&mut sequence, affected))?;
                    }
                    Reply::Rows { columns, rows, .. } => {
                        let mut payload = Vec::new();
                        put_lenenc(&mut payload, columns.len() as u64);
                        let mut out = packet(&mut sequence, &payload);
                        for (name, column) in &columns {
                            out.extend(column_definition(&mut sequence, name, kind(column)));
                        }
                        out.extend(eof(&mut sequence));
                        for row in &rows {
                            let mut payload = vec![0x00];
                            let mut bitmap = vec![0_u8; (columns.len() + 9) / 8];
                            for (at, value) in row.iter().enumerate() {
                                if value.is_none() {
                                    bitmap[(at + 2) / 8] |= 1 << ((at + 2) % 8);
                                }
                            }
                            payload.extend(bitmap);
                            for value in row.iter().flatten() {
                                payload.extend(value);
                            }
                            out.extend(packet(&mut sequence, &payload));
                        }
                        out.extend(eof(&mut sequence));
                        stream.write_all(&out)?;
                    }
                    Reply::Error {
                        number,
                        state,
                        message,
                    } => {
                        stream.write_all(&error(&mut sequence, number, &state, &message))?;
                    }
                    Reply::Hangup => return Ok(()),
                }
            }
            0x19 => {
                statements.remove(&u32::from_le_bytes(
                    command[1..5].try_into().expect("4 bytes"),
                ));
            }
            other => {
                let message = format!(
                    "the fixture speaks the prepared statement commands only (command {other})"
                );
                stream.write_all(&error(&mut sequence, 1235, "42000", &message))?;
            }
        }
    }
}
