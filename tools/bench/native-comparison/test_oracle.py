"""Validate the acceptance oracle against a reference and deliberate regressions."""
import importlib.util
import io
import pathlib
import sys
import types
import unittest


def valid_map(value):
    if not isinstance(value, dict):
        raise ValueError("not a dict")
    if any(not isinstance(k, str) or not k or type(v) is not int or v < 0
           for k, v in value.items()):
        raise ValueError("invalid map")


def reference_batch(stock, operations):
    valid_map(stock)
    if not isinstance(operations, list):
        raise ValueError("not a list")
    result = stock.copy()
    for operation in operations:
        if not isinstance(operation, dict) or set(operation) != {"product", "delta"}:
            raise ValueError("invalid operation")
        product, delta = operation["product"], operation["delta"]
        if not isinstance(product, str) or not product or type(delta) is not int:
            raise ValueError("invalid operation")
        result[product] = result.get(product, 0) + delta
        if result[product] < 0:
            raise ValueError("negative stock")
    return result


def reference_summary(stock, prices):
    valid_map(stock)
    valid_map(prices)
    if any(product not in prices for product in stock):
        raise ValueError("missing price")
    return {"units": sum(stock.values()),
            "valueCents": sum(q * prices[p] for p, q in stock.items()),
            "products": sum(q > 0 for q in stock.values())}


class OracleSelfTest(unittest.TestCase):
    def accepts(self, batch=reference_batch, summary=reference_summary):
        module = types.ModuleType("inventory")
        module.apply_batch, module.summarize = batch, summary
        old = sys.modules.get("inventory")
        sys.modules["inventory"] = module
        try:
            path = pathlib.Path(__file__).parent / "cases/inventory/oracle.py"
            spec = importlib.util.spec_from_file_location("acceptance", path)
            oracle = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(oracle)
            suite = unittest.defaultTestLoader.loadTestsFromTestCase(oracle.HiddenInventoryTest)
            return unittest.TextTestRunner(stream=io.StringIO()).run(suite).wasSuccessful()
        finally:
            if old is None:
                sys.modules.pop("inventory", None)
            else:
                sys.modules["inventory"] = old

    def test_reference_passes(self):
        self.assertTrue(self.accepts())

    def test_stub_rejected(self):
        def stub(*_):
            raise NotImplementedError
        self.assertFalse(self.accepts(batch=stub))

    def test_mutation_rejected(self):
        def mutating(stock, ops):
            result = reference_batch(stock, ops)
            stock.update(result)
            return stock
        self.assertFalse(self.accepts(batch=mutating))

    def test_net_only_validation_rejected(self):
        def net_only(stock, ops):
            combined = {}
            for op in ops:
                combined[op["product"]] = combined.get(op["product"], 0) + op["delta"]
            return reference_batch(stock, [{"product": p, "delta": d} for p, d in combined.items()])
        self.assertFalse(self.accepts(batch=net_only))

    def test_zero_stock_missing_price_rejected(self):
        def ignores_zero(stock, prices):
            return reference_summary({p: q for p, q in stock.items() if q}, prices)
        self.assertFalse(self.accepts(summary=ignores_zero))


if __name__ == "__main__":
    unittest.main()
