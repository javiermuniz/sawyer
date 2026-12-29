"""Switch the real CLI to Plan mode after it discovers the tool catalog."""
import os
from pathlib import Path
import sys

from terminal_driver import Terminal

with Terminal(sys.argv[1:], Path.cwd(), dict(os.environ)) as term:
    term.until(b"catalog-ready")
    term.command("/plan", b"research")
    term.command("check the remote tools", b"lookup-finished")
    term.send(b"\x04")
    term.wait_success()
