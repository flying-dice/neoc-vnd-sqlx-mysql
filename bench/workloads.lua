-- The statements sqlx_mysql is measured with, defined once. Plain Lua (it loads under neoc's Luau, under the kit's LuaJIT
-- and under OpenResty's LuaJIT, where the reference runs): bench.lua times them through the module against
-- bench/server.py, a loopback server that speaks MySQL's wire protocol (the synthetic peer of
-- tests/support/mysqlwire.rs, in Python) and answers exactly these statements. It has no tables: a statement's text
-- picks its answer.
--
-- The rows (row i of any result set) are the same on every side, and the server's copies of `row` are checked by
-- `digest`, which every side's answer must agree with:
--   id     INT      i
--   name   VARCHAR  "user-<i>"
--   score  DOUBLE   i / 2
--   active TINYINT(1), a BOOLEAN   i is even
--   blob   BLOB     16 bytes, each string.char(i % 256)
local workloads = {}

-- Small enough that the cost of a call shows, large enough that the cost per row does.
workloads.sizes = { one = 1, small = 10, large = 1000 }

-- The dummy credentials of the loopback server, which accepts any.
workloads.user = "bench"
workloads.password = "dummy-bench-only"
workloads.database = "bench"

workloads.sql = {
	-- sqlx binds the two values to the placeholders; lua-resty-mysql has no placeholders (see `insert_text`)
	insert = "INSERT INTO bench (id, name) VALUES (?, ?)",
	one = "SELECT id, name, score, active, blob FROM bench_one",
	small = "SELECT id, name, score, active, blob FROM bench_small",
	large = "SELECT id, name, score, active, blob FROM bench_large",
}

-- The same INSERT as the reference sends it: its client writes the values into the text, the string quoted by `quote`
-- (OpenResty's ngx.quote_sql_str), as the client's users do.
function workloads.insert_text(id, name, quote)
	return string.format("INSERT INTO bench (id, name) VALUES (%d, %s)", id, quote(name))
end

-- Row i, as the module returns it.
function workloads.row(i)
	return {
		id = i,
		name = "user-" .. i,
		score = i / 2,
		active = i % 2 == 0,
		blob = string.rep(string.char(i % 256), 16),
	}
end

-- A BOOLEAN is a boolean to the module, which reads its column's type, and a number (0 or 1) to lua-resty-mysql, which
-- converts the numeric types and not that one: both spell the same value, and the check below takes either.
local function truth(value)
	if value == true or value == 1 then
		return true
	elseif value == false or value == 0 then
		return false
	end
	return value
end

-- What a side reports for the rows of an answer, identical on every side that answered it right: the count, the ids'
-- sum, the active rows, the bytes of every name and blob, and the last row. A row that is not the one `row(i)` says is
-- an error, so that two sides that are both wrong can never agree on the text.
function workloads.digest(name, rows)
	local ids, active, bytes = 0, 0, 0
	for i, got in ipairs(rows) do
		local want = workloads.row(i)
		for key, value in pairs(want) do
			local have = got[key]
			if key == "active" then
				have = truth(have)
			end
			if have ~= value then
				error(string.format("%s: row %d column %s is %s, expected %s", name, i, key, tostring(have), tostring(value)), 2)
			end
		end
		ids = ids + got.id
		if truth(got.active) then
			active = active + 1
		end
		bytes = bytes + #got.name + #got.blob
	end
	return string.format("%s rows=%d ids=%d active=%d bytes=%d", name, #rows, ids, active, bytes)
end

-- The server's script: it waits (at most 10 s) until the server has written its port, and prints it with anything else the
-- server printed. The server runs on after the script, ends when a client sends the statement `QUIT` (see
-- `workloads.stop`), and ends by itself 60 s after its last message. It is started from the folder bench/ is staged in,
-- and listens on 127.0.0.1 only.
local START = 'f=$(mktemp); python3 -u server.py > "$f" 2>&1 < /dev/null & i=0; '
	.. 'while [ ! -s "$f" ] && [ "$i" -lt 500 ]; do sleep 0.02; i=$((i+1)); done; cat "$f"; rm -f "$f"'

local function port_of(stdout, stderr)
	local port = tonumber(string.match(stdout, "^(%d+)\n"))
	assert(port, "the loopback server did not start: " .. stdout .. stderr)
	return port
end

-- Starts the server with `process.run` of `@lute/process`, and returns the URL of its database.
function workloads.start(process)
	local done = process.run({ "sh", "-c", START })
	return string.format(
		"mysql://%s:%s@127.0.0.1:%d/%s",
		workloads.user,
		workloads.password,
		port_of(done.stdout, done.stderr),
		workloads.database
	)
end

-- The same under OpenResty's LuaJIT, which has no `@lute/process`: `io.popen`. Returns the server's port.
function workloads.start_popen()
	local pipe = assert(io.popen(START, "r"))
	local stdout = pipe:read("*a")
	pipe:close()
	return port_of(stdout, "")
end

-- Ends the server: the statement QUIT makes it exit, so the call fails with a connection error, which is ignored.
-- `stop` is given a client's way of running a statement.
function workloads.stop(run)
	pcall(run, "QUIT")
end

return workloads
