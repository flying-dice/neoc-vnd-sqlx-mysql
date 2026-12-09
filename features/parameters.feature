Feature: Bind values to a statement's placeholders
  As a script author
  I want the arguments after the SQL to be bound as typed parameters
  So that values reach the server as values, never as SQL text

  Background:
    Given a MySQL server

  Scenario Outline: A value binds as the type its Lua form says
    Given the server answers "INSERT INTO t VALUES (?)" with 1 row changed
    When I run: local db = assert(sqlx_mysql.open("{url}")); assert(db:execute("INSERT INTO t VALUES (?)", <value>) == 1)
    Then the server was sent "INSERT INTO t VALUES (?)" with the parameter types <type>

    Examples:
      | value           | type       |
      | true            | tiny       |
      | false           | tiny       |
      | 7               | longlong   |
      | -7              | longlong   |
      | 2 ^ 40          | longlong   |
      | 3.14            | double     |
      | 2 ^ 63          | double     |
      | -(2 ^ 63)       | longlong   |
      | 1 / 0           | double     |
      | "text"          | var_string |
      | ""              | var_string |
      | "héllo"         | var_string |
      | "\\255\\0"      | blob       |
      | nil             | longlong   |

  Scenario: Values are bound in order and reach the server byte for byte
    Given the server answers "INSERT INTO t VALUES (?, ?, ?)" with 1 row changed
    When I run: local db = assert(sqlx_mysql.open("{url}")); assert(db:execute("INSERT INTO t VALUES (?, ?, ?)", "first", "second", "third") == 1)
    Then the server was sent "INSERT INTO t VALUES (?, ?, ?)" with the parameter bytes 'first', 'second', 'third'

  Scenario: A statement without placeholders takes no parameters
    Given the server answers "DELETE FROM t" with 3 rows changed
    When I run: local db = assert(sqlx_mysql.open("{url}")); assert(db:execute("DELETE FROM t") == 3)
    Then the server was sent "DELETE FROM t" with no parameters

  Scenario: A nil in the middle and at the end binds NULL
    Given the server answers "INSERT INTO t VALUES (?, ?, ?)" with 1 row changed
    When I run: local db = assert(sqlx_mysql.open("{url}")); assert(db:execute("INSERT INTO t VALUES (?, ?, ?)", 1, nil, nil) == 1)
    Then the server was sent "INSERT INTO t VALUES (?, ?, ?)" with the parameter types longlong, longlong, longlong

  Scenario Outline: A value that is not a boolean, a number or a string is refused as an argument
    Given the server answers "SELECT 1" with 0 rows changed
    When I run: local db = assert(sqlx_mysql.open("{url}")); local ok, e = pcall(db.execute, db, "SELECT 1", <value>); assert(not ok and tostring(e):find("sqlx_mysql.Database:execute", 1, true), tostring(e))
    Then the script succeeds

    Examples:
      | value                   |
      | {}                      |
      | { 1, 2 }                |
      | function() end          |
      | coroutine.create(print) |

  Scenario: A buffer binds like the string of its bytes
    Given the server answers "INSERT INTO t VALUES (?, ?)" with 1 row changed
    When I run: local db = assert(sqlx_mysql.open("{url}")); assert(db:execute("INSERT INTO t VALUES (?, ?)", buffer.fromstring("raw"), buffer.fromstring("\255")) == 1)
    Then the server was sent "INSERT INTO t VALUES (?, ?)" with the parameter types var_string, blob

  Scenario: SQL that is not a string is refused as an argument
    When I run: local db = assert(sqlx_mysql.open("{url}")); for _, sql in { 5, {}, true } do local ok, e = pcall(db.query, db, sql); assert(not ok and tostring(e):find("sqlx_mysql.Database:query: argument #1 'sql'", 1, true), tostring(e)) end
    Then the script succeeds
