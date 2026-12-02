import os, subprocess, sys, unittest
sys.path.insert(0, os.environ["WORKDIR"])
import calc

W = os.environ["WORKDIR"]


class H(unittest.TestCase):
    def test_values(self):
        cases = {"1+2*3": 7, "(1+2)*3": 9, "2**3**2": 512, "-2**2": -4, "2**-1": 0.5, "-(-3)": 3, "--3": 3, "+4": 4,
                 "10/4": 2.5, "10//4": 2, "-7//2": -4, "-7%3": 2, "7%-3": -2, "2*3%4": 2, "1 - 2 - 3": -4, "8/2/2": 2.0,
                 " 3 +  4 ": 7, ".5+.5": 1.0, "2.5*2": 5.0, "((((1))))": 1, "2**10": 1024, "1e3" if False else "1000": 1000,
                 "-2**-2": -0.25, "3*-2": -6, "2+-3": -1, "4/2": 2.0, "1.5//1": 1.0, "5.5%2": 1.5}
        for e, v in cases.items():
            got = calc.evaluate(e)
            self.assertEqual(got, v, e)
        self.assertIsInstance(calc.evaluate("2**10"), int)
        self.assertIsInstance(calc.evaluate("7//2"), int)
        self.assertIsInstance(calc.evaluate("4/2"), float)
        self.assertIsInstance(calc.evaluate("2.0+1"), float)

    def test_errors(self):
        for e in ["", "   ", "(1+2", "1+2)", "1+", "*3", "1 2", "1..2", "a+1", "2 $ 3", "()", "1+*2", "3 4 +", "--", "1 +"]:
            with self.assertRaises(ValueError, msg=e):
                calc.evaluate(e)
        for e in ["1/0", "1//0", "1%0", "5/(2-2)", "0**-1"]:
            with self.assertRaises(ZeroDivisionError, msg=e):
                calc.evaluate(e)

    def test_cli(self):
        def run(e):
            return subprocess.run([sys.executable, os.path.join(W, "calc.py"), e], capture_output=True, text=True, timeout=20)
        r = run("1+2*3"); self.assertEqual((r.returncode, r.stdout.strip()), (0, "7"))
        r = run("10/4"); self.assertEqual((r.returncode, r.stdout.strip()), (0, "2.5"))
        r = run("4/2"); self.assertEqual(r.returncode, 0); self.assertIn(r.stdout.strip(), ("2", "2.0"))
        r = run("(1"); self.assertEqual(r.returncode, 2); self.assertTrue(r.stderr.strip())
        r = run("1/0"); self.assertEqual(r.returncode, 2); self.assertTrue(r.stderr.strip())

    def test_no_eval(self):
        src = open(os.path.join(W, "calc.py")).read()
        import re
        self.assertIsNone(re.search(r"(?<![\w.])(eval|exec|compile)\s*\(", src))
        self.assertNotIn("literal_eval", src)
