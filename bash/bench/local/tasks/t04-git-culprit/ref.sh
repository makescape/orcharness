#!/usr/bin/env bash
cd "$1" && git log --format=%H --grep='tidy imports' | head -1 > culprit.txt && sed -i 's#sum(xs) // len(xs)#sum(xs) / len(xs)#' calc.py && git commit -q -am "fix: average" 
