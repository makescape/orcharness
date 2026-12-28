#!/bin/bash
# A `docker` for the tests: no daemon, no container. It logs what it was given beside itself.
here=$(dirname "$0")
{
  printf 'args'; printf ' <%s>' "$@"; echo
  echo "cwd $PWD"
  env | sed 's/^/env /'
} >>"$here/docker.log"
case "$1" in
  --version) echo "Docker version 99" ;;
  run) case " $* " in
    *" -i "*) echo "run read $(cat | wc -c | tr -d ' ')" ;;
    *) echo "container-id" ;;
  esac ;;
  logs) for n in 1 2; do echo "to stdout $n"; echo "to stderr $n" >&2; done ;;
  exec) if [ "$2" = -i ]; then cat; else echo "accepting connections"; fi ;;
  fail) exit 7 ;;
  cp|import) echo "$1 read $(cat | wc -c | tr -d ' ')" ;;
  slow) sleep "$2"; echo built ;;
  build)
    if [ "$2" = --pull ]; then echo "build read $(cat | wc -c | tr -d ' ')"; exit; fi
    # The second line only once the first one was seen.
    echo first
    until [ -e go ]; do sleep 0.05; done
    echo second ;;
  wait) echo $$ >"$here/docker.pid"; exec sleep 300 ;;
  # A helper that keeps Docker's output and outlives a CLI that exits by itself.
  leave) sleep 300 & echo $! >"$here/helper.pid"; echo left ;;
  # A helper of its own (a plugin, a credential helper) that outlives a CLI ended at once.
  helper)
    sleep 300 & echo $! >"$here/helper.pid"
    trap 'exit 143' TERM
    while :; do sleep 0.05; done ;;
esac
