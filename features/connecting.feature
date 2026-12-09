Feature: Open a pool of connections to a MySQL database
  As a script author
  I want to open a database from a URL and be told why it could not be opened
  So that I can tell a mistyped URL from a server that is down

  Scenario: A URL that is not a MySQL URL is refused with its reason
    When I run: local db, err = sqlx_mysql.open("not-a-url"); assert(db == nil and err.kind == "invalid_url" and err.op == "sqlx_mysql.open" and #err.reason > 0, tostring(err)); assert(tostring(err):find("sqlx_mysql.open: invalid_url: ", 1, true), tostring(err))
    Then the script succeeds

  Scenario: A URL that is not a string is refused as an argument
    When I call sqlx_mysql.open(5)
    Then the call raises "sqlx_mysql.open: argument #1 'url'"

  Scenario: A server that answers opens a database
    Given a MySQL server
    And the server answers "SELECT 1" with rows:
      | one:int |
      | 1       |
    When I run: local db, err = sqlx_mysql.open("{url}"); assert(err == nil and db ~= nil); assert(assert(db:query_one("SELECT 1")).one == 1)
    Then the script succeeds

  Scenario: A server that does not speak MySQL is a connect error
    When I run: local db, err = sqlx_mysql.open("mysql://fixture@127.0.0.1:{garbage}/fixture"); assert(db == nil and err.kind == "connect" and err.op == "sqlx_mysql.open" and #err.reason > 0, tostring(err))
    Then the script succeeds

  # sqlx keeps trying a refused connection until its 30 second wait for a connection ends, so this scenario takes that long
  Scenario: Nothing listening is a connect error, after sqlx's wait
    When I run: local db, err = sqlx_mysql.open("mysql://fixture@127.0.0.1:{closed}/fixture"); assert(db == nil and err.kind == "connect" and err.message == err.reason and #err.reason > 0, tostring(err))
    Then the script succeeds
