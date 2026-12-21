import os
import sys
import unittest
from fractions import Fraction

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
import miniq  # noqa: E402

TABLES = {
    "fruit": "name,color,price,stock\napple,red,1.20,10\nbanana,yellow,0.5,\ncherry,red,4,3\nkiwi,green,0.75,25\n",
}


def q(sql):
    return miniq.query(sql, TABLES)


class MiniqTest(unittest.TestCase):
    def test_select_star(self):
        res = q("SELECT * FROM fruit LIMIT 1")
        self.assertEqual(res.columns, ["name", "color", "price", "stock"])
        self.assertEqual(res.rows, [("apple", "red", Fraction(6, 5), 10)])

    def test_where_and(self):
        self.assertEqual(q("SELECT name FROM fruit WHERE color = 'red' AND price < 2").rows, [("apple",)])

    def test_order_by_desc_nulls_last(self):
        self.assertEqual(q("SELECT name FROM fruit ORDER BY stock DESC").rows,
                         [("kiwi",), ("apple",), ("cherry",), ("banana",)])

    def test_group_by_count(self):
        res = q("SELECT color, COUNT(*) FROM fruit GROUP BY color")
        self.assertEqual(res.columns, ["color", "COUNT(*)"])
        self.assertEqual(res.rows, [("red", 2), ("yellow", 1), ("green", 1)])

    def test_avg_is_exact(self):
        self.assertEqual(q("SELECT AVG(price) AS p FROM fruit").rows, [(Fraction(129, 80),)])

    def test_like(self):
        self.assertEqual(q("SELECT name FROM fruit WHERE name LIKE '%an%'").rows, [("banana",)])

    def test_limit_offset(self):
        self.assertEqual(q("SELECT name FROM fruit ORDER BY name LIMIT 2 OFFSET 1").rows, [("banana",), ("cherry",)])

    def test_syntax_error_position(self):
        with self.assertRaises(miniq.QueryError) as cm:
            q("SELECT name FROM fruit WHERE")
        self.assertEqual((cm.exception.kind, cm.exception.pos), ("syntax", 28))


if __name__ == "__main__":
    unittest.main()
