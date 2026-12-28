#!/usr/bin/env python3
"""Stands before a fake `codex app-server` (`<name>.real` next to it) and records in `wire.log` all
that the harness writes on its input, from a session of its own: it outlives the engine that the
harness kills, and so knows what was written last. `wire.done` once the input is closed.
"""
import os
import sys

here = os.path.dirname(os.path.realpath(__file__))
real = os.path.realpath(__file__) + ".real"
if sys.argv[1:2] == ["app-server"]:
    read, write = os.pipe()
    if os.fork() == 0:
        os.setsid()
        os.close(1)
        with open(os.path.join(here, "wire.log"), "ab", 0) as log:
            while chunk := os.read(0, 65536):
                log.write(chunk)
                try:
                    os.write(write, chunk)
                except OSError:
                    pass
        open(os.path.join(here, "wire.done"), "w").close()
        os._exit(0)
    os.close(write)
    os.dup2(read, 0)
os.execv(real, [real, *sys.argv[1:]])
