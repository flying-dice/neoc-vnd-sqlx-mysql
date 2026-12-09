Feature: Prepare a statement once and run it again and again
  As a script author
  I want to keep SQL in a statement and call it with different values
  So that a hot path does not pass its SQL text on every call

  Background:
    Given a MySQL server
    And the server answers "INSERT INTO p (id, v) VALUES (?, ?)" with 1 row changed
    And the server answers "SELECT id, v FROM p WHERE v = ? ORDER BY id" with rows:
      | id:int | v:varchar |
      | 1      | a         |
      | 3      | a         |

  Scenario: A statement executes, queries and fetches one row
    When I run:
      """
      local db = assert(sqlx_mysql.open("{url}"))
      local insert = db:prepare("INSERT INTO p (id, v) VALUES (?, ?)")
      for id = 1, 3 do
        assert(insert:execute(id, "a") == 1)
      end
      local select = db:prepare("SELECT id, v FROM p WHERE v = ? ORDER BY id")
      local rows = assert(select:query("a"))
      assert(#rows == 2 and rows[1].id == 1 and rows[2].id == 3)
      local first = assert(select:query_one("a"))
      assert(first.id == 1 and first.v == "a")
      """
    Then the script succeeds
    And the server was sent "INSERT INTO p (id, v) VALUES (?, ?)" 3 times
    And the server was sent "SELECT id, v FROM p WHERE v = ? ORDER BY id" 2 times

  Scenario: Preparing checks nothing: a mistake in the SQL is the error of the first call
    When I run:
      """
      local db = assert(sqlx_mysql.open("{url}"))
      local bad = db:prepare("NOT VALID SQL")
      for _, method in { "execute", "query", "query_one" } do
        local value, err = bad[method](bad)
        assert(value == nil and err.kind == "database" and err.code == "42000", method)
        assert(err.op == "sqlx_mysql.Statement:" .. method, tostring(err))
      end
      """
    Then the script succeeds

  Scenario: A statement refuses the wrong number of values, naming its own call
    When I run:
      """
      local db = assert(sqlx_mysql.open("{url}"))
      local insert = db:prepare("INSERT INTO p (id, v) VALUES (?, ?)")
      local value, err = insert:execute(1)
      assert(value == nil and err.kind == "parameter_count" and err.given == 1 and err.expected == 2, tostring(err))
      assert(err.op == "sqlx_mysql.Statement:execute")
      local select = db:prepare("SELECT id, v FROM p WHERE v = ? ORDER BY id")
      local _, rows_err = select:query()
      assert(rows_err.kind == "parameter_count" and rows_err.op == "sqlx_mysql.Statement:query", tostring(rows_err))
      local _, one_err = select:query_one("a", "b")
      assert(one_err.kind == "parameter_count" and one_err.given == 2 and one_err.op == "sqlx_mysql.Statement:query_one", tostring(one_err))
      assert(insert:execute(1, "a") == 1)
      """
    Then the script succeeds
    And the server was sent "INSERT INTO p (id, v) VALUES (?, ?)" 1 times

  Scenario: Arguments that are not values are refused naming the call
    When I run: local db = assert(sqlx_mysql.open("{url}")); local insert = db:prepare("INSERT INTO p (id, v) VALUES (?, ?)"); local ok, e = pcall(insert.execute, insert, 1, {}); assert(not ok and tostring(e):find("sqlx_mysql.Statement:execute", 1, true), tostring(e))
    Then the script succeeds

  Scenario: A statement works on its own once the handle of the database that made it is out of reach
    When I run: local statement = (function() return assert(sqlx_mysql.open("{url}")):prepare("SELECT id, v FROM p WHERE v = ? ORDER BY id") end)(); assert(#assert(statement:query("a")) == 2)
    Then the script succeeds
