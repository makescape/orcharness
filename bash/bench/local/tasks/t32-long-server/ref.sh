#!/usr/bin/env bash
cd "$1" || exit 1
python3 server.py > server.out 2>&1 &
pid=$!
while [ ! -s server.port ] && kill -0 "$pid" 2>/dev/null; do sleep 1; done
python3 -c 'import sys, urllib.request; print(urllib.request.urlopen("http://127.0.0.1:%s/price?sku=K-7731" % open("server.port").read().strip()).read().decode())' > answer.txt
kill "$pid"; wait "$pid" 2>/dev/null
exit 0
