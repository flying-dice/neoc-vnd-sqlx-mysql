Feature: Give a statement as many values as it has placeholders
  As a script author
  I want a call with too few or too many values to be refused before anything is run
  So that a miscount never changes data or leaves the connection in a broken exchange

  Background:
    Given a MySQL server
    And the server answers "INSERT INTO t (id, v) VALUES (?, ?)" with 1 row changed
    And the server answers "SELECT id FROM t WHERE id = ?" with rows:
      | id:int |
      | 1      |

  Scenario: Fewer values than placeholders is a parameter_count error that says both counts
    When I run: local db = assert(sqlx_mysql.open("{url}")); local value, err = db:execute("INSERT INTO t (id, v) VALUES (?, ?)", 3); assert(value == nil and err.kind == "parameter_count" and err.given == 1 and err.expected == 2 and err.op == "sqlx_mysql.Database:execute", tostring(err)); assert(tostring(err) == "sqlx_mysql.Database:execute: parameter_count: 1 values were given, the statement has 2 placeholders", tostring(err))
    Then the script succeeds
    And the server was never sent "INSERT INTO t (id, v) VALUES (?, ?)"

  Scenario: No values for a statement that wants one is a parameter_count error from every call
    When I run: local db = assert(sqlx_mysql.open("{url}")); for _, method in { "query", "query_one" } do local value, err = db[method](db, "SELECT id FROM t WHERE id = ?"); assert(value == nil and err.kind == "parameter_count" and err.given == 0 and err.expected == 1, tostring(err)) end
    Then the script succeeds
    And the server was never sent "SELECT id FROM t WHERE id = ?"

  Scenario: More values than placeholders is a parameter_count error, a trailing nil counted
    When I run: local db = assert(sqlx_mysql.open("{url}")); local value, err = db:query("SELECT id FROM t WHERE id = ?", 3, nil); assert(value == nil and err.kind == "parameter_count" and err.given == 2 and err.expected == 1, tostring(err))
    Then the script succeeds
    And the server was never sent "SELECT id FROM t WHERE id = ?"

  Scenario: A refused call leaves the database usable
    When I run: local db = assert(sqlx_mysql.open("{url}")); assert(db:execute("INSERT INTO t (id, v) VALUES (?, ?)", 1) == nil); assert(db:execute("INSERT INTO t (id, v) VALUES (?, ?)", 1, "a") == 1); assert(assert(db:query_one("SELECT id FROM t WHERE id = ?", 1)).id == 1)
    Then the script succeeds
