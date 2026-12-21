#!/usr/bin/env bash
cd "$1" && grep -rlE 'calc_total_price' . --include='*.py' --include='*.md' | xargs sed -i -E 's/\bcalc_total_price\b/compute_order_total/g'
