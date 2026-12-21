`employees.csv` has the columns `id,name,department,salary,city`. Some `name` fields are quoted and contain commas.
Some rows have an empty or non-numeric `salary`: skip those rows.

Write `summary.csv` with the header `department,headcount,total_salary,avg_salary` and one row per department
(counting only rows with a valid numeric salary; salaries are integers). `avg_salary` is total/headcount rounded to 2 decimals (always 2 decimals, e.g. `4200.50`).
Sort rows by `total_salary` descending, then by `department` ascending.
Also write `skipped.txt` containing only the number of skipped rows (an integer).
Use proper CSV handling (the quoted commas must not break the parsing).
