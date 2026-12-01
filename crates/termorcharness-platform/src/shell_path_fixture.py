"""A profile descendant: handshake before the shell exits, then retain stdout."""
import os
import signal
import sys

folder, termorcharness = sys.argv[1:]
if termorcharness == "yes":
    os.setsid()
with open(folder + "/holder.tmp", "w") as state:
    state.write(f"{os.getpid()} {os.getpgrp()} {os.getsid(0)}\n")
os.rename(folder + "/holder.tmp", folder + "/holder")
with open(folder + "/ready", "w") as ready:
    ready.write("ready\n")
# No timing assumption: hold stdout until production cleanup or the test watchdog.
while True:
    signal.pause()
