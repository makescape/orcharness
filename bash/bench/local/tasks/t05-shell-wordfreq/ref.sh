#!/usr/bin/env bash
cd "$1" && cat > solve.sh <<'SH'
#!/usr/bin/env bash
grep -oE '[A-Za-z]+' "$1" | tr 'A-Z' 'a-z' | sort | uniq -c | sort -k1,1nr -k2,2 | head -5 | awk '{print $1" "$2}'
SH
chmod +x solve.sh
