Feature: Run statements and read what they return
  As a script author
  I want to execute statements, query rows and fetch one row
  So that I can use a MySQL database from a script

  Background:
    Given a MySQL server

  Scenario: execute says how many rows a statement changed
    Given the server answers "CREATE TABLE users (id INT PRIMARY KEY, name VARCHAR(64))" with 0 rows changed
    And the server answers "INSERT INTO users (id, name) VALUES (?, ?)" with 1 row changed
    And the server answers "UPDATE users SET name = ?" with 2 rows changed
    And the server answers "DELETE FROM users WHERE id > 99" with 0 rows changed
    When I run:
      """
      local db = assert(sqlx_mysql.open("{url}"))
      assert(db:execute("CREATE TABLE users (id INT PRIMARY KEY, name VARCHAR(64))") == 0)
      assert(db:execute("INSERT INTO users (id, name) VALUES (?, ?)", 1, "alice") == 1)
      assert(db:execute("UPDATE users SET name = ?", "x") == 2)
      assert(db:execute("DELETE FROM users WHERE id > 99") == 0)
      """
    Then the script succeeds

  Scenario: query returns every row, in order, as tables from column name to value
    Given the server answers "SELECT id, name FROM users ORDER BY id" with rows:
      | id:int | name:varchar |
      | 1      | alice        |
      | 2      | bob          |
      | 3      | carol        |
    When I run:
      """
      local db = assert(sqlx_mysql.open("{url}"))
      local rows = assert(db:query("SELECT id, name FROM users ORDER BY id"))
      assert(#rows == 3)
      assert(rows[1].id == 1 and rows[1].name == "alice")
      assert(rows[2].id == 2 and rows[2].name == "bob")
      assert(rows[3].id == 3 and rows[3].name == "carol")
      """
    Then the script succeeds

  Scenario: query of nothing returns an empty list
    Given the server answers "SELECT * FROM users WHERE id > 99" with rows:
      | id:int | name:varchar |
    When I run: local db = assert(sqlx_mysql.open("{url}")); local rows, err = db:query("SELECT * FROM users WHERE id > 99"); assert(err == nil and #rows == 0)
    Then the script succeeds

  Scenario: query_one returns the first row, or nil and no error when there is none
    Given the server answers "SELECT id, name FROM users" with rows:
      | id:int | name:varchar |
      | 1      | alice        |
      | 2      | bob          |
    And the server answers "SELECT id FROM users WHERE id = ?" with rows:
      | id:int |
    When I run:
      """
      local db = assert(sqlx_mysql.open("{url}"))
      local row, err = db:query_one("SELECT id, name FROM users")
      assert(err == nil and row.id == 1 and row.name == "alice")
      local none, none_err = db:query_one("SELECT id FROM users WHERE id = ?", 999)
      assert(none == nil and none_err == nil)
      """
    Then the script succeeds

  Scenario: The same statement can run again and again
    Given the server answers "SELECT 1" with rows:
      | one:int |
      | 1       |
    When I run: local db = assert(sqlx_mysql.open("{url}")); for _ = 1, 20 do assert(assert(db:query_one("SELECT 1")).one == 1) end
    Then the script succeeds
    And the server was sent "SELECT 1" 20 times
