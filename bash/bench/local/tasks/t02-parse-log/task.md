`access.log` is a web server log. Each valid line has exactly 6 whitespace-separated fields:
`<ip> [<timestamp>] <method> <path> <status> <latency_seconds>`
for example: `203.0.113.5 [2026-11-03T10:15:22Z] GET /api/items 200 0.123`.
Lines that do not have exactly 6 fields, or whose status is not an integer, or whose latency is not a number, are malformed: ignore them completely.

Write a file `report.json` (valid JSON, in the current directory) with exactly these keys:
- `"total"`: number of valid lines
- `"errors_5xx"`: number of valid lines with a status from 500 to 599
- `"top_ips"`: the 3 IPs with the most valid requests, as a list of objects `{"ip": ..., "count": ...}`, sorted by count descending then by ip ascending (string order)
- `"p95_latency_ms"`: the 95th percentile of latency in milliseconds, nearest-rank method (the value at 1-based rank ceil(0.95 * n) of the sorted values), rounded to the nearest integer
- `"busiest_minute"`: the minute (`YYYY-MM-DDTHH:MM`) with the most valid requests (if there is a tie, the earliest one)
