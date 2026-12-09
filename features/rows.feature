Feature: Read a row's values as Lua values
  As a script author
  I want each column to arrive as the Lua value its type calls for
  So that I never decode bytes by hand

  Background:
    Given a MySQL server

  Scenario Outline: A column of <type> is a <lua>
    Given the server answers "SELECT v FROM typed" with rows:
      | v:<type> |
      | <value>  |
    When I run: local db = assert(sqlx_mysql.open("{url}")); local row = assert(db:query_one("SELECT v FROM typed")); assert(row.v == <expected> and type(row.v) == "<lua>", tostring(row.v))
    Then the script succeeds

    Examples:
      | type            | lua     | value         | expected             |
      | bool            | boolean | true          | true                 |
      | bool            | boolean | false         | false                |
      | tinyint         | number  | -7            | -7                   |
      | smallint        | number  | 300           | 300                  |
      | int             | number  | 100000        | 100000               |
      | int unsigned    | number  | 65535         | 65535                |
      | bigint          | number  | 1099511627776 | 2 ^ 40               |
      | bigint unsigned | number  | 5             | 5                    |
      | float           | number  | 0.5           | 0.5                  |
      | double          | number  | 3.14          | 3.14                 |
      | decimal         | string  | 12.50         | "12.50"              |
      | varchar         | string  | héllo         | "héllo"              |
      | char            | string  | abc           | "abc"                |
      | text            | string  | some text     | "some text"          |
      | json            | string  | {"a": 1}      | '{"a": 1}'           |
      | enum            | string  | green         | "green"              |
      | blob            | string  | \\x00010203fe | "\\0\\1\\2\\3\\254"  |
      | varbinary       | string  | \\x00ff       | "\\0\\255"           |
      | binary          | string  | \\x61620000   | "ab\\0\\0"           |

  Scenario: NULL is nil, so the key is absent
    Given the server answers "SELECT a, b FROM nulls" with rows:
      | a:int | b:varchar |
      | 1     | NULL      |
    When I run: local db = assert(sqlx_mysql.open("{url}")); local row = assert(db:query_one("SELECT a, b FROM nulls")); assert(row.a == 1 and row.b == nil and next(row, "a") == nil)
    Then the script succeeds

  Scenario: Text that is not UTF-8 in a text column is a decode error naming the column
    Given the server answers "SELECT n, t FROM broken" with rows:
      | n:int | t:varchar |
      | 1     | \\xff     |
    When I run: local db = assert(sqlx_mysql.open("{url}")); local rows, err = db:query("SELECT n, t FROM broken"); assert(rows == nil and err.kind == "decode" and err.column == "t", tostring(err)); assert(tostring(err):find("sqlx_mysql.Database:query: decode: column t: ", 1, true), tostring(err))
    Then the script succeeds
