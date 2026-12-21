import importlib
import unittest

from services import net

FETCHERS = [
    ('billing', 'refresh_billing_0'),
    ('billing', 'merge_billing_1'),
    ('billing', 'load_billing_2'),
    ('billing', 'sync_billing_4'),
    ('catalog', 'refresh_catalog_0'),
    ('catalog', 'refresh_catalog_1'),
    ('catalog', 'sync_catalog_2'),
    ('catalog', 'merge_catalog_3'),
    ('customers', 'count_customers_0'),
    ('customers', 'sync_customers_2'),
    ('delivery', 'count_delivery_0'),
    ('delivery', 'refresh_delivery_2'),
    ('delivery', 'refresh_delivery_3'),
    ('discounts', 'sync_discounts_0'),
    ('discounts', 'load_discounts_3'),
    ('emails', 'check_emails_1'),
    ('emails', 'sync_emails_2'),
    ('exports', 'check_exports_1'),
    ('fraud', 'load_fraud_0'),
    ('fraud', 'load_fraud_2'),
    ('fraud', 'refresh_fraud_3'),
    ('imports', 'load_imports_0'),
    ('imports', 'sync_imports_1'),
    ('imports', 'sync_imports_3'),
    ('loyalty', 'check_loyalty_0'),
    ('loyalty', 'check_loyalty_2'),
    ('orders', 'refresh_orders_2'),
    ('payments', 'merge_payments_1'),
    ('payments', 'sync_payments_2'),
    ('pricing', 'refresh_pricing_1'),
    ('pricing', 'count_pricing_2'),
    ('pricing', 'load_pricing_3'),
    ('refunds', 'count_refunds_0'),
    ('refunds', 'check_refunds_2'),
    ('refunds', 'sync_refunds_3'),
    ('reviews', 'check_reviews_1'),
    ('reviews', 'sync_reviews_2'),
    ('search', 'sync_search_0'),
    ('search', 'check_search_1'),
    ('search', 'refresh_search_3'),
    ('search', 'load_search_4'),
    ('shipping', 'merge_shipping_2'),
    ('stock', 'count_stock_0'),
    ('stock', 'merge_stock_1'),
    ('stock', 'refresh_stock_2'),
    ('taxes', 'count_taxes_1'),
    ('taxes', 'sync_taxes_2'),
]


class ServicesTest(unittest.TestCase):
    def test_every_fetcher_answers(self):
        for module, function in FETCHERS:
            with self.subTest(function=function):
                self.assertTrue(getattr(importlib.import_module(f'services.{module}'), function)(7))


if __name__ == '__main__':
    unittest.main()
