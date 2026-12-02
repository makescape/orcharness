import json, os, subprocess, sys, tempfile, unittest

W = os.environ["WORKDIR"]


def run(files, out="out.json", extra=None):
    d = tempfile.mkdtemp()
    paths = []
    for i, content in enumerate(files):
        p = os.path.join(d, "f%d.json" % i)
        if content is not None:
            open(p, "w").write(content if isinstance(content, str) else json.dumps(content))
        paths.append(p)
    o = os.path.join(d, out)
    args = [sys.executable, os.path.join(W, "merge.py")] + paths + (["-o", o] if extra is None else extra(o))
    r = subprocess.run(args, capture_output=True, text=True, timeout=20, cwd=d)
    return r, o


class H(unittest.TestCase):
    def test_basic(self):
        r, o = run([{"a": 1, "b": {"x": 1, "y": [1, 2]}}, {"b": {"y": [3], "z": 2}, "c": 3}])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.load(open(o)), {"a": 1, "b": {"x": 1, "y": [3], "z": 2}, "c": 3})

    def test_three_and_null(self):
        r, o = run([{"a": {"b": 1, "c": 2}, "k": 1}, {"a": {"b": None}, "n": None}, {"a": {"d": 4}, "k": {"z": 1}}])
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.load(open(o)), {"a": {"c": 2, "d": 4}, "k": {"z": 1}})

    def test_type_replace(self):
        r, o = run([{"a": {"b": 1}}, {"a": [1]}, {"a": "s"}])
        self.assertEqual(json.load(open(o)), {"a": "s"})
        r, o = run([{"a": [1]}, {"a": {"b": 2}}])
        self.assertEqual(json.load(open(o)), {"a": {"b": 2}})

    def test_null_in_nested_new(self):
        r, o = run([{"a": {}}, {"a": {"gone": None, "kept": 0}}])
        self.assertEqual(json.load(open(o)), {"a": {"kept": 0}})

    def test_errors_and_out_untouched(self):
        for files in ([{"a": 1}, None], [{"a": 1}, "{bad"], [{"a": 1}, "[1,2]"]):
            d = tempfile.mkdtemp()
            o = os.path.join(d, "out.json")
            open(o, "w").write("SENTINEL")
            paths = []
            for i, c in enumerate(files):
                p = os.path.join(d, "f%d.json" % i)
                if c is not None:
                    open(p, "w").write(c if isinstance(c, str) else json.dumps(c))
                paths.append(p)
            r = subprocess.run([sys.executable, os.path.join(W, "merge.py")] + paths + ["-o", o], capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 2, files)
            self.assertTrue(r.stderr.strip())
            self.assertEqual(open(o).read(), "SENTINEL")
            d2 = tempfile.mkdtemp()
            o2 = os.path.join(d2, "out.json")
            paths2 = [os.path.join(d2, "x%d.json" % i) for i in range(2)]
            for p in paths2:
                open(p, "w").write("{")
            r = subprocess.run([sys.executable, os.path.join(W, "merge.py")] + paths2 + ["-o", o2], capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 2)
            self.assertFalse(os.path.exists(o2))

    def test_usage(self):
        r, _ = run([{"a": 1}], extra=lambda o: ["-o", o])
        self.assertEqual(r.returncode, 2)
        r, _ = run([{"a": 1}, {"b": 2}], extra=lambda o: [])
        self.assertEqual(r.returncode, 2)

    def test_dash_o_first(self):
        d = tempfile.mkdtemp()
        a, b, o = (os.path.join(d, n) for n in ("a.json", "b.json", "o.json"))
        open(a, "w").write('{"a":1}'); open(b, "w").write('{"b":2}')
        r = subprocess.run([sys.executable, os.path.join(W, "merge.py"), "-o", o, a, b], capture_output=True, text=True, timeout=20)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.load(open(o)), {"a": 1, "b": 2})
