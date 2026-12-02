"""Hidden acceptance tests for t23-big-spec. Run with WORKDIR=<copy of the workdir>."""

import os
import sys
import unittest
from fractions import Fraction as F

sys.path.insert(0, os.environ["WORKDIR"])

import miniq  # noqa: E402

TABLES = {
    "people": 'id,name,age,city,score\n1,Ann,34,Paris,12.5\n2,bob,27,Lyon,8\n3,Céline,41,Paris,\n'
              '4,Dan,,Nice,15.25\n5,Eve,27,Lyon,9.75\n6,Fay,52,,-3\n7,"Smith, Jo",34,Paris,0.50\n',
    "orders": "oid,pid,item,qty,price\n1,1,pen,3,1.20\n2,2,ink,1,7\n3,1,pad,2,2.5\n4,5,pen,10,1.20\n"
              "5,9,pen,,1.20\n6,1,pen,1,1.10\n",
    "mixed": "k,v\n1,10\n2,abc\n3,\n4,2.5\n5,Zed\n",
    "sym": "v\na.c\nabc\na+c\n(x)\n50%\n5x0\n",
    "quotes": "v\nit's\nits\n",
    "crlf": "a,b\r\n1,x\r\n\r\n2,y\r\n",
    "types": "v\n007\n-5\n1.50\n+5\n 5\n1.\nabc\n",
    "cs": "Name,name,_x1\nA,b,1\n",
    "empty": "a,b\n",
    "nulls": "a,b\n1,\n2,\n",
}

# (sql, expected rows) ; expected columns checked separately below.
ROWS = [
    ("select name from people where id = 2", [("bob",)]),
    ("SeLeCt name FROM people WHERE age > 40", [("Céline",), ("Fay",)]),
    ("SELECT name FROM people WHERE age >= 34 AND city = 'Paris'", [("Ann",), ("Céline",), ("Smith, Jo",)]),
    ("SELECT name FROM people WHERE city = 'Lyon' OR score > 15", [("bob",), ("Dan",), ("Eve",)]),
    ("SELECT id FROM people WHERE city = 'Nice' OR city = 'Lyon' AND age > 30", [(4,)]),
    ("SELECT id FROM people WHERE (city = 'Nice' OR city = 'Lyon') AND age > 20", [(2,), (5,)]),
    ("SELECT id FROM people WHERE NOT age > 30", [(2,), (4,), (5,)]),
    ("SELECT id FROM people WHERE NOT NOT city = 'Lyon'", [(2,), (5,)]),
    ("SELECT id FROM people WHERE age != 34", [(2,), (3,), (5,), (6,)]),
    ("SELECT id FROM people WHERE age <> 34", [(2,), (3,), (5,), (6,)]),
    ("SELECT id FROM people WHERE score = 0.5", [(7,)]),
    ("SELECT id FROM people WHERE score = 8.0", [(2,)]),
    ("SELECT id FROM people WHERE score < -2.5", [(6,)]),
    ("SELECT id FROM people WHERE score >= -3 AND score <= 9", [(2,), (6,), (7,)]),
    ("SELECT id FROM people WHERE score > -3.5 AND score < -1", [(6,)]),
    ("SELECT name FROM people WHERE name < 'B'", [("Ann",)]),
    ("SELECT name FROM people WHERE name > 'a'", [("bob",)]),
    ("SELECT id FROM people WHERE name = 'Céline'", [(3,)]),
    ("SELECT id FROM people WHERE age > score", [(1,), (2,), (5,), (6,), (7,)]),
    ("SELECT id FROM people WHERE 30 < age", [(1,), (3,), (6,), (7,)]),
    ("SELECT COUNT(*) FROM people WHERE 1 = 1", [(7,)]),
    ("SELECT COUNT(*) FROM people WHERE 'a' = 'b'", [(0,)]),
    ("SELECT name FROM people WHERE name LIKE 'A%'", [("Ann",)]),
    ("SELECT name FROM people WHERE name LIKE '%e'", [("Céline",), ("Eve",)]),
    ("SELECT name FROM people WHERE name LIKE '_ob'", [("bob",)]),
    ("SELECT name FROM people WHERE name LIKE 'B%'", []),
    ("SELECT name FROM people WHERE name LIKE 'An'", []),
    ("SELECT id FROM people WHERE city LIKE '%'", [(1,), (2,), (3,), (4,), (5,), (7,)]),
    ("SELECT id FROM people WHERE city NOT LIKE 'P%'", [(2,), (4,), (5,)]),
    ("SELECT id FROM people WHERE NOT (city LIKE 'P%')", [(2,), (4,), (5,), (6,)]),
    ("SELECT v FROM sym WHERE v LIKE 'a.c'", [("a.c",)]),
    ("SELECT v FROM sym WHERE v LIKE '(x)'", [("(x)",)]),
    ("SELECT v FROM sym WHERE v LIKE '_+_'", [("a+c",)]),
    ("SELECT v FROM sym WHERE v LIKE '50%'", [("50%",)]),
    ("SELECT v FROM quotes WHERE v = 'it''s'", [("it's",)]),
    ("SELECT id FROM people WHERE score IS NULL", [(3,)]),
    ("SELECT id FROM people WHERE city IS NOT NULL", [(1,), (2,), (3,), (4,), (5,), (7,)]),
    ("SELECT id FROM people WHERE age is null", [(4,)]),
    ("SELECT a FROM nulls WHERE b > 5 OR b < 'x'", []),
    ("SELECT name FROM people ORDER BY age", [("Dan",), ("bob",), ("Eve",), ("Ann",), ("Smith, Jo",), ("Céline",), ("Fay",)]),
    ("SELECT id FROM people ORDER BY age DESC", [(6,), (3,), (1,), (7,), (2,), (5,), (4,)]),
    ("SELECT id FROM people ORDER BY city, age DESC", [(6,), (2,), (5,), (4,), (3,), (1,), (7,)]),
    ("SELECT id FROM people ORDER BY city ASC, id DESC", [(6,), (5,), (2,), (4,), (7,), (3,), (1,)]),
    ("SELECT name FROM people ORDER BY score DESC LIMIT 2", [("Dan",), ("Ann",)]),
    ("SELECT k FROM mixed ORDER BY v", [(3,), (4,), (1,), (5,), (2,)]),
    ("SELECT k FROM mixed ORDER BY v DESC", [(2,), (5,), (1,), (4,), (3,)]),
    ("SELECT name AS n, age AS score FROM people ORDER BY score LIMIT 3", [("Dan", None), ("bob", 27), ("Eve", 27)]),
    ("SELECT id FROM people LIMIT 2 OFFSET 3", [(4,), (5,)]),
    ("SELECT id FROM people LIMIT 0", []),
    ("SELECT id FROM people LIMIT 5 OFFSET 10", []),
    ("SELECT id FROM people ORDER BY id DESC LIMIT 3 OFFSET 1", [(6,), (5,), (4,)]),
    ("SELECT city, COUNT(*) FROM people GROUP BY city", [("Paris", 3), ("Lyon", 2), ("Nice", 1), (None, 1)]),
    ("SELECT city, COUNT(score) AS n FROM people GROUP BY city", [("Paris", 2), ("Lyon", 2), ("Nice", 1), (None, 1)]),
    ("SELECT city, SUM(score) FROM people GROUP BY city", [("Paris", 13), ("Lyon", F(71, 4)), ("Nice", F(61, 4)), (None, -3)]),
    ("SELECT city, AVG(age) FROM people GROUP BY city", [("Paris", F(109, 3)), ("Lyon", 27), ("Nice", None), (None, 52)]),
    ("SELECT MIN(score), MAX(score) FROM people", [(-3, F(61, 4))]),
    ("SELECT MIN(name), MAX(name) FROM people", [("Ann", "bob")]),
    ("SELECT COUNT(*), COUNT(age), SUM(age), AVG(age) FROM people", [(7, 6, 215, F(215, 6))]),
    ("SELECT COUNT(*), SUM(age), MIN(name) FROM people WHERE id > 100", [(0, None, None)]),
    ("SELECT city, COUNT(*) FROM people WHERE id > 100 GROUP BY city", []),
    ("SELECT city, COUNT(*) AS n FROM people GROUP BY city HAVING COUNT(*) > 1", [("Paris", 3), ("Lyon", 2)]),
    ("SELECT city FROM people GROUP BY city HAVING city LIKE 'L%' OR city IS NULL", [("Lyon",), (None,)]),
    ("SELECT COUNT(*) FROM people HAVING COUNT(*) > 10", []),
    ("SELECT COUNT(*) FROM people HAVING COUNT(*) > 5", [(7,)]),
    ("SELECT city FROM people GROUP BY city ORDER BY SUM(score) DESC", [("Lyon",), ("Nice",), ("Paris",), (None,)]),
    ("SELECT city, COUNT(*) AS n FROM people GROUP BY city ORDER BY n, city", [(None, 1), ("Nice", 1), ("Lyon", 2), ("Paris", 3)]),
    ("SELECT city, MAX(age) FROM people GROUP BY city ORDER BY MAX(age) DESC", [(None, 52), ("Paris", 41), ("Lyon", 27), ("Nice", None)]),
    ("SELECT city FROM people GROUP BY city", [("Paris",), ("Lyon",), ("Nice",), (None,)]),
    ("SELECT pid, item, COUNT(*), SUM(qty) FROM orders GROUP BY pid, item",
     [(1, "pen", 2, 4), (2, "ink", 1, 1), (1, "pad", 1, 2), (5, "pen", 1, 10), (9, "pen", 1, None)]),
    ("SELECT item, SUM(qty) AS total FROM orders WHERE price < 2 GROUP BY item ORDER BY total DESC", [("pen", 14)]),
    ("SELECT SUM(price), AVG(price) FROM orders", [(F(71, 5), F(71, 30))]),
    ("SELECT MIN(v), MAX(v) FROM mixed WHERE k = 1 OR k = 4", [(F(5, 2), 10)]),
    ("SELECT MIN(v), MAX(v) FROM mixed WHERE k = 2 OR k = 5", [("Zed", "abc")]),
    ("SELECT SUM(score), COUNT(score) FROM people WHERE id = 3", [(None, 0)]),
    ("SELECT name, name FROM people WHERE id = 1", [("Ann", "Ann")]),
    ("SELECT name FROM people WHERE id = 7", [("Smith, Jo",)]),
    ("SELECT b FROM crlf WHERE a = 2", [("y",)]),
    ("SELECT v FROM types", [(7,), (-5,), (F(3, 2),), ("+5",), (" 5",), ("1.",), ("abc",)]),
    ("SELECT\tname\nFROM people\r\nWHERE id=1", [("Ann",)]),
    ("SELECT name, Name, _x1 FROM cs", [("b", "A", 1)]),
    ("SELECT COUNT(*) FROM empty", [(0,)]),
    ("SELECT * FROM empty", []),
]

COLUMNS = [
    ("SELECT * FROM people LIMIT 1", ["id", "name", "age", "city", "score"], [(1, "Ann", 34, "Paris", F(25, 2))]),
    ("select count(*), sum(qty), Min(price) from orders", ["COUNT(*)", "SUM(qty)", "MIN(price)"], [(6, 17, F(11, 10))]),
    ("SELECT name AS n, age AS score FROM people LIMIT 1", ["n", "score"], [("Ann", 34)]),
    ("SELECT city, COUNT(score) AS n FROM people GROUP BY city LIMIT 1", ["city", "n"], [("Paris", 2)]),
    ("SELECT name, name FROM people LIMIT 1", ["name", "name"], [("Ann", "Ann")]),
    ("SELECT * FROM empty", ["a", "b"], []),
]


def at(sql, marker, nth=0):
    """Offset of the nth occurrence of marker in sql (marker None: end of input)."""
    if marker is None:
        return len(sql)
    pos = -1
    for _ in range(nth + 1):
        pos = sql.index(marker, pos + 1)
    return pos


ERRORS = [
    ("SELECT FROM people", "syntax", "FROM", 0),
    ("SELECT name FROM people WHERE", "syntax", None, 0),
    ("SELECT name FROM people WHERE name = 'Ann", "syntax", "'", 0),
    ("SELECT name FROM people WHERE age > 3 ;", "syntax", ";", 0),
    ("SELECT name FROM people WHERE age > 1.", "syntax", ".", 0),
    ("SELECT name FROM people LIMIT -1", "syntax", "-1", 0),
    ("SELECT name FROM people LIMIT 1.5", "syntax", "1.5", 0),
    ("SELECT name FROM people OFFSET 2", "syntax", "OFFSET", 0),
    ("SELECT name FROM people ORDER BY age LIMIT 2 WHERE age > 1", "syntax", "WHERE", 0),
    ("SELECT name FROM people WHERE age = NULL", "syntax", "NULL", 0),
    ("SELECT name FROM people WHERE name LIKE name", "syntax", "name", 2),
    ("SELECT SUM(*) FROM people", "syntax", "*", 0),
    ("SELECT name FROM people WHERE (age > 1", "syntax", None, 0),
    ("SELECT name, FROM people", "syntax", "FROM", 0),
    ("SELECT select FROM people", "syntax", "select", 0),
    ("SELECT name FROM people people", "syntax", "people", 1),
    ("SELECT name FROM people WHERE age > - 3", "syntax", "-", 0),
    ("SELECT name FROM people WHERE NOT", "syntax", None, 0),
    ("SELECT name FROM people WHERE age > 1 AND", "syntax", None, 0),
    ("SELECT name FROM people WHERE age IS NOT 3", "syntax", "3", 0),
    ("SELECT name AS FROM people", "syntax", "FROM", 0),
    ("SELECT name FROM people GROUP city", "syntax", "city", 0),
    ("SELECT name FROM nobody", "name", "nobody", 0),
    ("SELECT nam FROM people", "name", "nam", 0),
    ("SELECT bad1, name FROM nobody WHERE bad2 = 1", "name", "nobody", 0),
    ("SELECT name FROM people WHERE Age > 3", "name", "Age", 0),
    ("SELECT name FROM people ORDER BY nope", "name", "nope", 0),
    ("SELECT name FROM people GROUP BY nope", "group", "name", 0),
    ("SELECT city FROM people GROUP BY city, nope", "name", "nope", 0),
    ("SELECT city, COUNT(*) AS n FROM people GROUP BY city HAVING n > 1", "name", "n >", 0),
    ("SELECT SUM(nope) FROM people", "name", "nope", 0),
    ("SELECT x FROM people WHERE y = 1 ORDER BY z", "name", "x", 0),
    ("SELECT name, COUNT(*) FROM people", "group", "name", 0),
    ("SELECT * FROM people GROUP BY city", "group", "*", 0),
    ("SELECT city FROM people WHERE COUNT(*) > 1 GROUP BY city", "group", "COUNT", 0),
    ("SELECT city FROM people GROUP BY city HAVING age > 3", "group", "age", 0),
    ("SELECT city FROM people GROUP BY city ORDER BY age", "group", "age", 0),
    ("SELECT name FROM people ORDER BY COUNT(*)", "group", "name", 0),
    ("SELECT name FROM people HAVING name = 'x'", "group", "name", 0),
    ("SELECT name FROM people WHERE name > 5", "type", ">", 0),
    ("SELECT id FROM people WHERE id > 0 OR name > 5", "type", ">", 1),
    ("SELECT id FROM people WHERE id < 0 AND name = 5", "type", "=", 0),
    ("SELECT id FROM people WHERE age LIKE '3%'", "type", "LIKE", 0),
    ("SELECT id FROM people WHERE age NOT LIKE '3%'", "type", "LIKE", 0),
    ("SELECT SUM(name) FROM people", "type", "SUM", 0),
    ("SELECT city, AVG(city) FROM people GROUP BY city", "type", "AVG", 0),
    ("SELECT MIN(v) FROM mixed", "type", "MIN", 0),
    ("SELECT v FROM types WHERE v = '+5'", "type", "=", 0),
    ("SELECT id FROM people WHERE score IS NULL OR city = 3", "type", "=", 0),
    ("SELECT city FROM people GROUP BY city HAVING MIN(name) > 3", "type", ">", 0),
]


class Rows(unittest.TestCase):
    def test_rows(self):
        for sql, expected in ROWS:
            with self.subTest(sql=sql):
                self.assertEqual(miniq.query(sql, TABLES).rows, expected)

    def test_columns(self):
        for sql, columns, rows in COLUMNS:
            with self.subTest(sql=sql):
                res = miniq.query(sql, TABLES)
                self.assertIsInstance(res, miniq.Result)
                self.assertEqual((list(res.columns), res.rows), (columns, rows))

    def test_value_types(self):
        row = miniq.query("SELECT id, score, AVG(age) FROM people WHERE id = 2 GROUP BY id, score", TABLES).rows[0]
        self.assertEqual([type(v) for v in row], [int, int, F])
        row = miniq.query("SELECT score, name FROM people WHERE id = 1", TABLES).rows[0]
        self.assertEqual([type(v) for v in row], [F, str])
        self.assertIsInstance(miniq.query("SELECT AVG(qty) FROM orders", TABLES).rows[0][0], F)

    def test_rows_are_tuples(self):
        self.assertTrue(all(type(r) is tuple for r in miniq.query("SELECT * FROM people", TABLES).rows))


class Errors(unittest.TestCase):
    def test_errors(self):
        for sql, kind, marker, nth in ERRORS:
            with self.subTest(sql=sql):
                with self.assertRaises(miniq.QueryError) as cm:
                    miniq.query(sql, TABLES)
                self.assertEqual((cm.exception.kind, cm.exception.pos), (kind, at(sql, marker, nth)))


if __name__ == "__main__":
    unittest.main()
