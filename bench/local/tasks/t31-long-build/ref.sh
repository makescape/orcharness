#!/usr/bin/env bash
cd "$1" && ./build.sh && sed -n 's/^checksum: //p' dist/release.txt > answer.txt
