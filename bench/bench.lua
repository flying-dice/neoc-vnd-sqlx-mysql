-- sqlx_mysql's operations for the kit's bench: this module under neoc, calling bench/server.py, a loopback server that
-- speaks MySQL's wire protocol (workloads.lua); and, as the reference, a real MySQL client for the same operations
-- against the same server.
--
-- The reference is lua-resty-mysql, OpenResty's MySQL client (the copy the kit's image ships with its OpenResty, so the
-- image's tag is its pin; bench/kit.toml), run as published in a real OpenResty: the kit starts this script on its
-- LuaJIT, which has no `ngx.socket.tcp`, so the script runs itself again inside a real nginx (the image has no `resty`
-- command, so `relay` below writes the few lines of configuration `resty` would), where lua-resty-mysql has its cosockets,
-- and prints what that run wrote. Nothing is stubbed or imitated: every byte lua-resty-mysql sends and parses is its own,
-- over a real nginx socket.
--
-- What is the same work on both sides: the statements of workloads.lua, over the loopback, each answered by the server
-- in the way its client asks (sqlx: prepared statements, binary rows, parameters bound to placeholders; lua-resty-mysql:
-- text queries, text rows, the values written into the INSERT), and every result decoded into Lua values and checked by
-- the same digest, so a side that decodes a row wrongly fails instead of being fast. What differs and cannot be made the
-- same: the protocol each client speaks (lua-resty-mysql has no prepared statements), and the session setup `SET`
-- statement sqlx sends after it connects. Neither is hidden: it is how each client works.
local harness = require("harness")
local workloads = require("workloads")

-- The side the kit started under the kit's LuaJIT, which is not the reference: it has no OpenResty to run it in. It runs
-- this script again as the init_worker timer of a single-process nginx (`daemon off; master_process off`, which is what
-- `resty` starts), with the same arguments (the runtime, the nonce), prints what that run wrote and ends this one with
-- that run's status. OpenResty missing is an error, not a reason to skip the reference.
local function relay()
	local function quote(text)
		return "'" .. string.gsub(text, "'", "'\\''") .. "'"
	end
	local function shell(command)
		local pipe = assert(io.popen(command, "r"))
		local output = pipe:read("*a")
		return pipe:close(), output
	end
	local _, here = shell("pwd")
	here = string.gsub(here, "\n$", "")
	local _, prefix = shell("mktemp -d")
	prefix = string.gsub(prefix, "\n$", "")
	assert(prefix ~= "", "mktemp -d made no folder")
	-- nginx opens <prefix>/logs/error.log before it reads the configuration; the folder keeps that open from failing
	os.execute("mkdir -p " .. quote(prefix .. "/logs"))
	local lualib = "/usr/local/openresty/lualib"
	local function write(name, text)
		local file = assert(io.open(prefix .. "/" .. name, "w"))
		file:write(text)
		file:close()
	end
	write(
		"nginx.conf",
		string.format(
			[[
daemon off;
master_process off;
worker_processes 1;
error_log stderr warn;
pid %s/nginx.pid;
events { worker_connections 64; }
http {
	lua_package_path "%s/?.lua;%s/?.lua;;";
	lua_package_cpath "%s/?.so;;";
	init_worker_by_lua_block { ngx.timer.at(0, function() return assert(loadfile("%s/runner.lua"))() end) }
}
]],
			prefix,
			here,
			lualib,
			lualib,
			prefix
		)
	)
	-- print writes to nginx's error log, so the run writes what it prints to a file of its own
	write(
		"runner.lua",
		string.format(
			[[
local output = assert(io.open(%q, "w"))
arg = %s
print = function(...)
	local words = {}
	for i = 1, select("#", ...) do
		words[i] = tostring((select(i, ...)))
	end
	output:write(table.concat(words, "\t"), "\n")
end
-- loadfile and a call, not dofile: dofile is a C function, and the cosockets of lua-resty-mysql cannot yield across it
local ok, err = pcall(function()
	return assert(loadfile(%q))()
end)
output:close()
if not ok then
	io.stderr:write(tostring(err), "\n")
end
os.exit(ok and 0 or 1)
]],
			prefix .. "/stdout",
			(function()
				local words = { [0] = string.format("%q", arg[0]) }
				for i = 1, #arg do
					words[i] = string.format("%q", arg[i])
				end
				local parts = { "[0]=" .. words[0] }
				for i = 1, #arg do
					parts[#parts + 1] = words[i]
				end
				return "{" .. table.concat(parts, ",") .. "}"
			end)(),
			here .. "/" .. arg[0]
		)
	)
	local openresty = os.getenv("KIT_OPENRESTY") or "/usr/local/openresty/bin/openresty"
	local ok = shell(
		string.format("%s -p %s -c %s/nginx.conf 2>%s/stderr", quote(openresty), quote(prefix), quote(prefix), quote(prefix))
	)
	local function slurp(name)
		local file = io.open(prefix .. "/" .. name, "r")
		local text = file and file:read("*a") or ""
		if file then
			file:close()
		end
		return text
	end
	local stdout, stderr = slurp("stdout"), slurp("stderr")
	os.execute("rm -rf " .. quote(prefix))
	io.write(stdout)
	if ok ~= true or stdout == "" then
		io.stderr:write("the reference run under OpenResty failed:\n", stderr)
		os.exit(1)
	end
	os.exit(0)
end

-- A side's client: its way to connect and disconnect, to run an INSERT (the affected rows), to query (the rows), to
-- query one row, and to end the server.
local client
-- Under neoc the module and @lute/process (which starts the server) load; under OpenResty's LuaJIT, ngx is there.
local found, process = pcall(require, "@lute/process")
if found then
	local sqlx_mysql = require("sqlx_mysql")
	local url = workloads.start(process)
	local db = assert(sqlx_mysql.open(url))
	client = {
		connect = function()
			assert(sqlx_mysql.open(url)):close()
			return true
		end,
		execute = function(statement, ...)
			return assert(db:execute(statement, ...))
		end,
		query = function(statement)
			return assert(db:query(statement))
		end,
		query_one = function(statement)
			return assert(db:query_one(statement))
		end,
		stop = function()
			workloads.stop(function(statement)
				return db:execute(statement)
			end)
		end,
	}
elseif ngx then
	local mysql = require("resty.mysql")
	local port = workloads.start_popen()
	local function connect()
		local db = assert(mysql:new())
		db:set_timeout(10000) -- milliseconds: a server that stops answering fails the bench instead of hanging it
		assert(db:connect({
			host = "127.0.0.1",
			port = port,
			database = workloads.database,
			user = workloads.user,
			password = workloads.password,
		}))
		return db
	end
	local db = connect()
	client = {
		connect = function()
			assert(connect():close())
			return true
		end,
		execute = function(_, id, name)
			return assert(db:query(workloads.insert_text(id, name, ngx.quote_sql_str))).affected_rows
		end,
		query = function(statement)
			return assert(db:query(statement))
		end,
		query_one = function(statement)
			return assert(db:query(statement))[1]
		end,
		stop = function()
			workloads.stop(function(statement)
				return db:query(statement)
			end)
		end,
	}
else
	relay()
end

local sql = workloads.sql
local operations = {
	{
		name = "open_close",
		fn = function()
			return client.connect()
		end,
		check = function(connected)
			return "open_close connected=" .. tostring(connected)
		end,
	},
	{
		name = "execute_insert",
		fn = function()
			return client.execute(sql.insert, 1, "alice")
		end,
		check = function(affected)
			return "execute_insert affected=" .. affected
		end,
	},
	{
		name = "query_one",
		fn = function()
			return client.query_one(sql.one)
		end,
		check = function(row)
			return workloads.digest("query_one", { row })
		end,
	},
	{
		name = "query_small",
		fn = function()
			return client.query(sql.small)
		end,
		check = function(rows)
			return workloads.digest("query_small", rows)
		end,
	},
	{
		name = "query_large",
		fn = function()
			return client.query(sql.large)
		end,
		check = function(rows)
			return workloads.digest("query_large", rows)
		end,
	},
}
harness.run(operations)
client.stop()
