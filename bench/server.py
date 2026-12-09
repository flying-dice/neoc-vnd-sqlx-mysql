"""The loopback MySQL server the bench of sqlx_mysql measures against (see bench/workloads.lua).

    python3 -u server.py        # prints its port on the first line, then serves on 127.0.0.1 only

A synthetic peer of MySQL's wire protocol, the same one tests/support/mysqlwire.rs is for the spec, written again in
Python's standard library because the kit's bench runs scripts, not Rust test support. Like that fixture it speaks the
version 10 handshake (mysql_native_password, no TLS, any user and any password accepted: the bench's are dummies), the
prepared statement commands sqlx sends (COM_STMT_PREPARE, COM_STMT_EXECUTE, COM_STMT_CLOSE), COM_PING, COM_QUIT and the
session setup text query (`SET ...`); and it also answers the text protocol (COM_QUERY) for the one reference client,
lua-resty-mysql, which has no prepared statements. Both answer the same statements of workloads.lua, by their exact text,
in the way each client asks: sqlx's binary rows, lua-resty-mysql's text rows. Text it does not know is refused the way a
server refuses SQL it cannot parse (error 1064, SQLSTATE 42000), so a client that asks the wrong thing fails instead of
passing on silence.

It is not a database: no tables, no SQL. The INSERT is answered (one row changed) only when it carries the parameters
workloads.lua binds (1 and "alice": bound by sqlx, written into the text by the reference). It listens on 127.0.0.1 on a
free port, refuses any peer that is not on loopback, runs one thread per connection, and never leaves the machine. It
ends when a client sends the statement QUIT, and 60 seconds after its last message.
"""

import os
import socket
import struct
import threading
import time

IDLE_SECONDS = 60
SMALL, LARGE = 10, 1000  # bench/workloads.lua's sizes

STATUS_AUTOCOMMIT = 2
NUM, BLOB, BINARY = 32768, 16, 128
UTF8, BINARY_SET = 255, 63

# name, protocol type, flags, collation, display width (the parts of a column definition that make sqlx name its type:
# the TINYINT(1) is BOOLEAN)
COLUMNS = [
    ("id", 0x03, NUM, BINARY_SET, 11),  # INT: lua-resty-mysql turns an INT into a number but leaves a BIGINT a string
    ("name", 0xFD, 0, UTF8, 256),  # VARCHAR
    ("score", 0x05, NUM, BINARY_SET, 22),  # DOUBLE
    ("active", 0x01, NUM, BINARY_SET, 1),  # TINYINT(1): BOOLEAN
    ("blob", 0xFC, BLOB | BINARY, BINARY_SET, 65535),  # BLOB
]

last_message = time.monotonic()


def lenenc(value):
    if value < 251:
        return bytes([value])
    if value < 0x10000:
        return b"\xfc" + struct.pack("<H", value)
    if value < 0x1000000:
        return b"\xfd" + struct.pack("<I", value)[:3]
    return b"\xfe" + struct.pack("<Q", value)


def lenenc_str(data):
    return lenenc(len(data)) + data


def get_lenenc(data, at):
    first = data[at]
    if first == 0xFC:
        return struct.unpack_from("<H", data, at + 1)[0], at + 3
    if first == 0xFD:
        return int.from_bytes(data[at + 1 : at + 4], "little"), at + 4
    if first == 0xFE:
        return struct.unpack_from("<Q", data, at + 1)[0], at + 9
    return first, at + 1


class Packets:
    """Packets of one reply: the payload's length and a sequence number that counts up from 1 (a reply to a command)."""

    def __init__(self, sequence=1):
        self.sequence = sequence
        self.out = []

    def add(self, payload):
        self.out.append(struct.pack("<I", len(payload))[:3] + bytes([self.sequence & 255]) + payload)
        self.sequence += 1

    def bytes(self):
        return b"".join(self.out)


def ok(affected=0):
    return b"\x00" + lenenc(affected) + lenenc(0) + struct.pack("<HH", STATUS_AUTOCOMMIT, 0)


def eof():
    return b"\xfe" + struct.pack("<HH", 0, STATUS_AUTOCOMMIT)


def error(number, state, message):
    return b"\xff" + struct.pack("<H", number) + b"#" + state.encode() + message.encode()


def column_definition(name, code, flags, charset, width):
    payload = b"".join(lenenc_str(text.encode()) for text in ("def", "bench", "t", "t", name, name))
    payload += b"\x0c" + struct.pack("<HIBHB", charset, width, code, flags, 0) + b"\x00\x00"
    return payload


def row(i):
    """Row i, as bench/workloads.lua's `row` says: the values of its five columns."""
    return i, b"user-%d" % i, i / 2, i % 2 == 0, bytes([i % 256]) * 16


def binary_row(i):
    """Row i in the binary protocol (COM_STMT_EXECUTE's answer): a header byte, the NULL bitmap, the values."""
    ident, name, score, active, blob = row(i)
    return (
        b"\x00\x00"  # the header and the bitmap (two bits of offset, five columns: one byte, none NULL)
        + struct.pack("<i", ident)
        + lenenc_str(name)
        + struct.pack("<d", score)
        + (b"\x01" if active else b"\x00")
        + lenenc_str(blob)
    )


def text_row(i):
    """Row i in the text protocol (COM_QUERY's answer): every value as the text MySQL prints, each with its length."""
    ident, name, score, active, blob = row(i)
    spelled = repr(score)
    spelled = spelled[:-2] if spelled.endswith(".0") else spelled
    return b"".join(
        lenenc_str(value) for value in (b"%d" % ident, name, spelled.encode(), b"1" if active else b"0", blob)
    )


def result_set(rows_of, count, spelled):
    """A result set: the column count, the columns, EOF, the rows, EOF."""
    reply = Packets()
    reply.add(lenenc(len(COLUMNS)))
    for column in COLUMNS:
        reply.add(column_definition(*column))
    reply.add(eof())
    for i in range(1, count + 1):
        reply.add(spelled(i))
    reply.add(eof())
    return reply.bytes()


# The statements of workloads.lua: the SQL, and what each client is sent for it. The INSERT is not the same text on both
# sides: sqlx binds its parameters to the placeholders, lua-resty-mysql has no placeholders and writes them (quoted) into
# the text, so each client's SQL is its own spelling of the one statement.
INSERT_BOUND = "INSERT INTO bench (id, name) VALUES (?, ?)"
INSERT_TEXT = "INSERT INTO bench (id, name) VALUES (1, 'alice')"
SELECTS = {
    "SELECT id, name, score, active, blob FROM bench_one": 1,
    "SELECT id, name, score, active, blob FROM bench_small": SMALL,
    "SELECT id, name, score, active, blob FROM bench_large": LARGE,
}

_insert = Packets()
_insert.add(ok(1))
TEXT_ANSWERS = {INSERT_TEXT: _insert.bytes()}
BINARY_ANSWERS = {}
for _sql, _count in SELECTS.items():
    TEXT_ANSWERS[_sql] = result_set(text_row, _count, text_row)
    BINARY_ANSWERS[_sql] = result_set(binary_row, _count, binary_row)


def prepare_reply(statement_id, sql):
    """COM_STMT_PREPARE's answer: the statement's id, its parameters and its columns, as a server describes them."""
    placeholders = sql.count("?")
    columns = COLUMNS if sql in SELECTS else []
    reply = Packets()
    reply.add(b"\x00" + struct.pack("<IHHBH", statement_id, len(columns), placeholders, 0, 0))
    if placeholders:
        for _ in range(placeholders):
            reply.add(column_definition("?", 0xFD, 0, UTF8, 256))
        reply.add(eof())
    if columns:
        for column in columns:
            reply.add(column_definition(*column))
        reply.add(eof())
    return reply.bytes()


def handshake():
    # CLIENT_LONG_PASSWORD, LONG_FLAG, CONNECT_WITH_DB, PROTOCOL_41, TRANSACTIONS, SECURE_CONNECTION, PLUGIN_AUTH
    capabilities = 1 | 4 | 8 | 512 | 8192 | (1 << 15) | (1 << 19)
    payload = b"\x0a" + b"8.0.0-bench\x00" + struct.pack("<I", 7) + b"abcdefgh" + b"\x00"
    payload += struct.pack("<H", capabilities & 0xFFFF) + bytes([45]) + struct.pack("<H", STATUS_AUTOCOMMIT)
    payload += struct.pack("<H", capabilities >> 16) + bytes([21]) + bytes(10) + b"ijklmnopqrst\x00"
    payload += b"mysql_native_password\x00"
    reply = Packets(0)
    reply.add(payload)
    return reply.bytes()


def parameters(rest, count):
    """The types and values of a COM_STMT_EXECUTE's `count` parameters, or None when they are not ones this reads."""
    if count == 0:
        return [], []
    bitmap, rest = rest[: (count + 7) // 8], rest[(count + 7) // 8 :]
    if rest[0] != 1:  # the client sends the parameter types
        return None
    rest = rest[1:]
    types = [rest[at * 2] for at in range(count)]
    rest = rest[count * 2 :]
    values = []
    for at, code in enumerate(types):
        if bitmap[at // 8] & (1 << (at % 8)):
            values.append(None)
        elif code == 0x01:
            values.append(rest[0])
            rest = rest[1:]
        elif code in (0x05, 0x08):
            values.append(struct.unpack_from("<d" if code == 0x05 else "<q", rest)[0])
            rest = rest[8:]
        elif code in (0xFC, 0xFD, 0xFE):
            length, at_value = get_lenenc(rest, 0)
            values.append(rest[at_value : at_value + length].decode(errors="replace"))
            rest = rest[at_value + length :]
        else:
            return None
    return types, values


def read_exact(connection, count):
    data = b""
    while len(data) < count:
        chunk = connection.recv(count - len(data))
        if not chunk:
            raise EOFError
        data += chunk
    return data


def read_packet(connection):
    header = read_exact(connection, 4)
    return header[3], read_exact(connection, int.from_bytes(header[:3], "little"))


def touch():
    global last_message
    last_message = time.monotonic()


def refused(sql):
    reply = Packets()
    reply.add(
        error(
            1064,
            "42000",
            "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for "
            f"the right syntax to use near '{sql}' at line 1",
        )
    )
    return reply.bytes()


def serve(connection):
    connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    connection.sendall(handshake())
    sequence, _login = read_packet(connection)  # any user, any password
    reply = Packets(sequence + 1)
    reply.add(ok())
    connection.sendall(reply.bytes())
    statements = {}  # id -> SQL
    ids = 0
    while True:
        _, command = read_packet(connection)
        touch()
        kind = command[0]
        if kind == 0x01:  # COM_QUIT
            return
        if kind == 0x0E:  # COM_PING
            reply = Packets()
            reply.add(ok())
            connection.sendall(reply.bytes())
        elif kind == 0x03:  # COM_QUERY: the session setup text, or the text protocol's statements
            sql = command[1:].decode(errors="replace")
            if sql == "QUIT":
                os._exit(0)
            if sql.startswith("SET "):
                reply = Packets()
                reply.add(ok())
                connection.sendall(reply.bytes())
            else:
                connection.sendall(TEXT_ANSWERS.get(sql) or refused(sql))
        elif kind == 0x16:  # COM_STMT_PREPARE
            sql = command[1:].decode(errors="replace")
            if sql == "QUIT":
                os._exit(0)
            if sql != INSERT_BOUND and sql not in SELECTS:
                connection.sendall(refused(sql))
                continue
            ids += 1
            statements[ids] = sql
            connection.sendall(prepare_reply(ids, sql))
        elif kind == 0x17:  # COM_STMT_EXECUTE
            sql = statements[struct.unpack_from("<I", command, 1)[0]]
            if sql == INSERT_BOUND:
                bound = parameters(command[10:], 2)
                reply = Packets()
                if bound and bound[0] == [0x08, 0xFD] and bound[1] == [1, "alice"]:
                    reply.add(ok(1))
                else:
                    reply.add(error(1210, "HY000", f"the bench binds (1, 'alice') as (BIGINT, VARCHAR): got {bound}"))
                connection.sendall(reply.bytes())
            else:
                connection.sendall(BINARY_ANSWERS[sql])
        elif kind == 0x19:  # COM_STMT_CLOSE: no reply
            statements.pop(struct.unpack_from("<I", command, 1)[0], None)
        else:
            reply = Packets()
            reply.add(error(1235, "42000", f"the bench server speaks the commands of tests/support/mysqlwire.rs only ({kind})"))
            connection.sendall(reply.bytes())


def handle(connection):
    try:
        serve(connection)
    except (EOFError, OSError):
        pass
    finally:
        connection.close()


def watch():
    while True:
        time.sleep(1)
        if time.monotonic() - last_message > IDLE_SECONDS:
            os._exit(0)


def main():
    listener = socket.socket()
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("127.0.0.1", 0))
    listener.listen(16)
    print(listener.getsockname()[1], flush=True)
    touch()
    threading.Thread(target=watch, daemon=True).start()
    while True:
        connection, (peer, _port) = listener.accept()
        touch()
        if not peer.startswith("127."):
            connection.close()
            continue
        threading.Thread(target=handle, args=(connection,), daemon=True).start()


if __name__ == "__main__":
    main()
