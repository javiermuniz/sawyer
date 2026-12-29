"""Drive a Unix terminal and answer its capability queries during rendering."""
import errno
import fcntl
import os
import pty
import re
import resource
import select
import signal
import struct
import termios
import time


class Terminal:
    def __init__(self, argv, cwd, env, file_limit=None):
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.chdir(cwd)
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 42, 110, 0, 0))
            if file_limit is not None:
                signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
                resource.setrlimit(resource.RLIMIT_FSIZE, (file_limit, file_limit))
            os.execve(argv[0], argv, env)
        self.screen = bytearray()
        self.cursor = 0
        self.answered = 0
        self.exited = False

    def __enter__(self):
        return self

    def __exit__(self, *args):
        if not self.exited:
            os.kill(self.pid, signal.SIGKILL)
        os.close(self.fd)
        if not self.exited:
            os.waitpid(self.pid, 0)

    def send(self, keys):
        os.write(self.fd, keys)

    def until(self, marker):
        deadline = time.monotonic() + 12
        while marker not in self.screen[self.cursor:]:
            assert time.monotonic() < deadline, (marker, self.screen[-3000:])
            self.read_output()
        self.cursor = self.screen.index(marker, self.cursor) + len(marker)

    def read_output(self):
        if not select.select([self.fd], [], [], 0.1)[0]:
            return
        try:
            data = os.read(self.fd, 65536)
        except OSError as error:
            if error.errno != errno.EIO:
                raise
            data = b""
        assert data, self.screen[-1500:]
        self.screen.extend(data)
        end = self.answered
        for query in re.finditer(rb"\x1b\[(?:6n|0?c)", self.screen[self.answered:]):
            self.send(b"\x1b[1;1R" if query[0].endswith(b"n") else b"\x1b[?1;2c")
            end = self.answered + query.end()
        self.answered = end

    def command(self, text, marker):
        self.send(text.encode() + b"\r")
        self.until(marker)

    def wait_success(self):
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            child, status = os.waitpid(self.pid, os.WNOHANG)
            if child:
                self.exited = True
                assert os.waitstatus_to_exitcode(status) == 0, status
                return
            # macOS can wait for the reader to drain the last frame before the child exits.
            if select.select([self.fd], [], [], 0.01)[0]:
                try:
                    self.screen.extend(os.read(self.fd, 65536))
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
        raise AssertionError(("terminal did not exit", self.screen[-1500:]))
