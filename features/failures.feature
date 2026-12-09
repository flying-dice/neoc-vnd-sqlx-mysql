Feature: Know why a statement failed
  As a script author
  I want a failure to be a typed error that says what went wrong
  So that my script can tell a constraint from a syntax error from a broken connection

  Background:
    Given a MySQL server

  Scenario Outline: A statement the server refuses is a database error with its SQLSTATE, from every call
    When I run: local db = assert(sqlx_mysql.open("{url}")); local value, err = db:<method>("NOT VALID SQL"); assert(value == nil and err.kind == "database" and err.code == "42000" and err.op == "sqlx_mysql.Database:<method>", tostring(err)); assert(#err.reason > 0 and err.message == err.reason)
    Then the script succeeds

    Examples:
      | method    |
      | execute   |
      | query     |
      | query_one |

  Scenario Outline: A constraint the server enforces is a constraint error naming which
    Given the server answers "INSERT INTO t VALUES (1)" with the error <number> 23000 "<message>"
    When I run: local db = assert(sqlx_mysql.open("{url}")); local n, err = db:execute("INSERT INTO t VALUES (1)"); assert(n == nil and err.kind == "constraint" and err.violation == "<violation>" and err.code == "23000" and err.reason == "<message>", tostring(err)); assert(tostring(err) == "sqlx_mysql.Database:execute: constraint: <message>", tostring(err))
    Then the script succeeds

    Examples:
      | number | violation   | message                                           |
      | 1062   | unique      | Duplicate entry '1' for key 't.PRIMARY'           |
      | 1452   | foreign_key | Cannot add or update a child row                  |
      | 1048   | not_null    | Column 'v' cannot be null                         |
      | 3819   | check       | Check constraint 'positive' is violated.          |

  Scenario: Any other error the server gives is a database error with its code
    Given the server answers "SELECT boom" with the error 1365 22012 "Division by 0"
    When I run: local db = assert(sqlx_mysql.open("{url}")); local rows, err = db:query("SELECT boom"); assert(rows == nil and err.kind == "database" and err.code == "22012" and err.reason == "Division by 0", tostring(err))
    Then the script succeeds

  Scenario: A failure leaves the database usable
    Given the server answers "SELECT boom" with the error 1365 22012 "Division by 0"
    And the server answers "SELECT 1" with rows:
      | one:int |
      | 1       |
    When I run: local db = assert(sqlx_mysql.open("{url}")); assert(db:query("SELECT boom") == nil); assert(assert(db:query_one("SELECT 1")).one == 1)
    Then the script succeeds

  Scenario: A connection that breaks is a connection error
    Given the server answers "SELECT hangup" by hanging up
    When I run: local db = assert(sqlx_mysql.open("{url}")); local rows, err = db:query("SELECT hangup"); assert(rows == nil and err.kind == "connection" and #err.reason > 0, tostring(err))
    Then the script succeeds
