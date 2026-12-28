"""Raw Python protocol tests, not a sandbox backend or a Kernel::spawn bypass.

The child executes the real kernel source on fd 3/4. Only this fixture sets
an inherited signal disposition; no production sandbox setting is changed.
"""
import json
import os
from pathlib import Path
import select
import signal
import struct
import subprocess
import sys
import tempfile
import time
import unittest

BOOTSTRAP = r"""
import fcntl, os, signal, sys
a = fcntl.fcntl(int(sys.argv[2]), fcntl.F_DUPFD_CLOEXEC, 10)
b = fcntl.fcntl(int(sys.argv[3]), fcntl.F_DUPFD_CLOEXEC, 10)
os.dup2(a, 3)
os.dup2(b, 4)
os.close(a)
os.close(b)
if sys.argv[4] == 'ignore':
    signal.signal(signal.SIGINT, signal.SIG_IGN)
else:
    signal.signal(signal.SIGINT, signal.SIG_DFL)
if sys.argv[4] == 'blocked':
    # The mask of a launcher's thread, kept across exec like a disposition.
    signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGINT, signal.SIGTERM, signal.SIGHUP})
os.execv(sys.executable, [sys.executable, '-I', '-B', sys.argv[1]])
"""


class WireKernel:
    def __init__(self, policy, source=None):
        self.dir = tempfile.TemporaryDirectory(prefix='orcharness-interrupt-')
        incoming, self.writer = os.pipe()
        self.reader, outgoing = os.pipe()
        if source is None:
            source = Path(__file__).resolve().parents[1] / 'kernel' / 'orcharness_kernel_python.py'
        self.child = subprocess.Popen(
            [sys.executable, '-I', '-B', '-c', BOOTSTRAP, str(source),
             str(incoming), str(outgoing), policy],
            pass_fds=(incoming, outgoing), start_new_session=True,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE, cwd=self.dir.name)
        os.close(incoming)
        os.close(outgoing)
        self.id = 0
        self.send({'type': 'init', 'protocol': 1, 'task_id': 'interrupt-fixture',
                   'worktree': self.dir.name})
        try:
            ready = self.receive(5)
            assert ready['type'] == 'ready', ready
            snapshot = self.exec("import signal; signal.getsignal(signal.SIGINT)")
            print('policy=', policy, 'ready=', ready, 'SIGINT=', snapshot, flush=True)
        except BaseException:
            self.close()
            raise

    def send(self, frame):
        data = json.dumps(frame).encode()
        view = memoryview(struct.pack('>I', len(data)) + data)
        while view:
            view = view[os.write(self.writer, view):]

    def receive(self, timeout):
        deadline = time.monotonic() + timeout

        def read_exact(n):
            data = bytearray()
            while len(data) < n:
                wait = max(0, deadline - time.monotonic())
                if not select.select([self.reader], [], [], wait)[0]:
                    raise TimeoutError('kernel did not deliver a frame')
                chunk = os.read(self.reader, n - len(data))
                if not chunk:
                    raise EOFError('kernel closed its protocol pipe')
                data.extend(chunk)
            return bytes(data)

        size, = struct.unpack('>I', read_exact(4))
        assert size <= 8 * 1024 * 1024, size
        frame = json.loads(read_exact(size))
        return frame

    def start(self, code):
        self.id += 1
        self.send({'type': 'exec', 'id': self.id, 'code': code})

    def result(self, timeout):
        deadline = time.monotonic() + timeout
        while True:
            frame = self.receive(max(0, deadline - time.monotonic()))
            if frame['type'] == 'result' and frame['exec_id'] == self.id:
                return frame

    def exec(self, code):
        self.start(code)
        return self.result(2)

    def interrupt_active(self, code):
        self.start("print('cell active')\n" + code)
        self.interrupt_on_marker()

    def interrupt_on_marker(self):
        marker = self.receive(2)
        assert marker['type'] == 'output' and 'cell active' in marker['text'], marker
        assert marker['exec_id'] == self.id, marker
        self.send({'type': 'interrupt', 'id': self.id})

    def close(self):
        os.close(self.writer)
        try:
            os.killpg(self.child.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        except PermissionError:
            # Closing fd 3 made the kernel kill its own group. macOS answers EPERM, not ESRCH,
            # while that group is only an exiting or unreaped process; the wait below still
            # fails if the kernel does not end.
            pass
        self.child.wait(timeout=5)
        stderr = self.child.stderr.read().decode(errors='replace')
        self.child.stderr.close()
        os.close(self.reader)
        self.dir.cleanup()
        if stderr:
            print('kernel stderr:', stderr, file=sys.stderr, flush=True)


class InterruptProtocol(unittest.TestCase):
    def fixture(self, policy):
        kernel = WireKernel(policy)
        self.addCleanup(kernel.close)
        return kernel

    def test_interrupt_while_queued(self):
        kernel = self.fixture('default')
        # Hold the main thread in a host call while the reader processes the next
        # exec and its interrupt. The reply guarantees their order without sleeps.
        kernel.start("kept = 42\norcharness.call('barrier')")
        barrier = kernel.receive(2)
        self.assertEqual(barrier['type'], 'host_call', barrier)
        kernel.start('kept = 0')
        kernel.send({'type': 'interrupt', 'id': kernel.id})
        kernel.send({'type': 'host_reply', 'id': barrier['id'], 'ok': True, 'result': None})
        first = kernel.receive(2)
        self.assertEqual(first['exec_id'], barrier['exec_id'], first)
        self.assertEqual(first['status'], 'ok', first)
        result = kernel.result(2)
        self.assertEqual(result['status'], 'interrupted', result)
        self.assertEqual(kernel.exec('kept')['value'], '42')

    def test_late_interrupt(self):
        kernel = self.fixture('default')
        previous = kernel.exec('kept = 41')['exec_id']
        # Neither a finished cell nor an id not yet received can leave a pending interrupt.
        kernel.send({'type': 'interrupt', 'id': previous})
        kernel.send({'type': 'interrupt', 'id': previous + 1})
        kernel.start("orcharness.call('barrier')\nkept + 1")
        barrier = kernel.receive(2)
        self.assertEqual(barrier['type'], 'host_call', barrier)
        kernel.send({'type': 'interrupt', 'id': previous})
        kernel.send({'type': 'host_reply', 'id': barrier['id'], 'ok': True, 'result': None})
        result = kernel.result(2)
        self.assertEqual((result['status'], result['value']), ('ok', '42'), result)

    def test_a_loop_in_an_imported_module_is_interrupted_and_keeps_state(self):
        # A pure-Python loop that never ends, in a module the cell wrote and imported, with a
        # structure that keeps growing: interrupted, the kernel and its variables stay.
        kernel = self.fixture('default')
        Path(kernel.dir.name, 'spin.py').write_text(
            'def spin():\n    tasks = [0]\n    while tasks:\n        tasks.append(len(tasks))\n')
        kernel.exec("import spin\nkept = 'yes'")
        kernel.interrupt_active('spin.spin()')
        result = kernel.result(2)
        self.assertEqual(result['status'], 'interrupted', result)
        self.assertEqual(kernel.exec('kept')['value'], "'yes'")

    def test_ignored_at_launch_interrupts_busy_cell(self):
        kernel = self.fixture('ignore')
        kernel.interrupt_active('while True:\n    pass')
        self.assertEqual(kernel.result(0.5)['status'], 'interrupted')
        self.assertEqual(kernel.exec('21 * 2')['value'], '42')

    def test_ignored_at_launch_wakes_sleep_twice_and_keeps_state(self):
        kernel = self.fixture('ignore')
        self.assertEqual(kernel.exec('kept = 41')['status'], 'ok')
        for _ in range(2):
            kernel.interrupt_active('import time\ntime.sleep(15)')
            self.assertEqual(kernel.result(0.5)['status'], 'interrupted')
            self.assertEqual(kernel.exec('kept + 1')['value'], '42')

    def test_blocked_at_launch_still_wakes_sleep_and_blocks_nothing(self):
        # Measured under the desktop app's daemon: SIGINT blocked in the kernel's main thread,
        # the interrupt stayed pending and `time.sleep` ran to the cell's limit.
        kernel = self.fixture('blocked')
        mask = kernel.exec('import signal\nsorted(signal.pthread_sigmask(signal.SIG_BLOCK, []))')
        self.assertEqual(mask['value'], '[]', mask)
        for _ in range(2):
            kernel.interrupt_active('import time\ntime.sleep(15)')
            self.assertEqual(kernel.result(0.5)['status'], 'interrupted')
        # A process a cell starts takes its signals too.
        child = kernel.exec(
            'import subprocess, sys\n'
            'subprocess.run([sys.executable, "-I", "-c", "import os, signal, time; '
            # Its own disposition first: a runner that ignores SIGTERM hands that down too.
            'signal.signal(signal.SIGTERM, signal.SIG_DFL); '
            'os.kill(os.getpid(), signal.SIGTERM); time.sleep(1)"]).returncode')
        self.assertEqual(child['value'], str(-signal.SIGTERM), child)

    def test_default_at_launch_still_wakes_sleep(self):
        kernel = self.fixture('default')
        kernel.interrupt_active('import time\ntime.sleep(15)')
        self.assertEqual(kernel.result(0.5)['status'], 'interrupted')

    def test_one_interrupt_raises_once(self):
        # The kernel repeats SIGINT until the cell has its KeyboardInterrupt: never a second one.
        kernel = self.fixture('default')
        kernel.start(
            'import time\ntry:\n    print("cell active")\n    time.sleep(15)\nexcept KeyboardInterrupt:\n    pass\n'
            'time.sleep(0.3)\n"survived"')
        kernel.interrupt_on_marker()
        result = kernel.result(2)
        self.assertEqual((result['status'], result['value']), ('ok', "'survived'"), result)

    def test_a_cell_raising_sigint_still_gets_keyboard_interrupt(self):
        kernel = self.fixture('default')
        result = kernel.exec('import signal\nsignal.raise_signal(signal.SIGINT)\n"not reached"')
        self.assertEqual(result['status'], 'interrupted', result)
        self.assertEqual(kernel.exec('21 * 2')['value'], '42')

    def test_a_cell_can_still_ignore_sigint(self):
        kernel = self.fixture('default')
        self.assertEqual(kernel.exec('signal.signal(signal.SIGINT, signal.SIG_IGN)')['status'], 'ok')
        kernel.interrupt_active('import time\ntime.sleep(15)')
        with self.assertRaises(TimeoutError):
            kernel.result(0.5)
        self.assertIsNone(kernel.child.poll())


if __name__ == '__main__':
    unittest.main(verbosity=2)
