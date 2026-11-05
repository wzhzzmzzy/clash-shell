"""Exercise opt-in hosting through the release TUI in an isolated macOS/Linux PTY."""
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import urllib.request

binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release/clash-shell").resolve()
core = Path(os.environ["MIHOMO_TEST_BINARY"]).resolve()
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def get_json(url, token, data=None):
    request = urllib.request.Request(url, data=None if data is None else json.dumps(data).encode(),
                                     headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
    with opener.open(request, timeout=3) as response:
        return json.load(response)


class Terminal:
    def __init__(self, config, *arguments):
        self.master, self.slave = pty.openpty()
        self.output = bytearray()
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))

        def session():
            os.setsid()
            fcntl.ioctl(self.slave, termios.TIOCSCTTY, 0)

        wrapper = """import subprocess, sys, termios
before = termios.tcgetattr(0)
code = subprocess.call(sys.argv[1:])
restored = termios.tcgetattr(0) == before
print('PTY_ATTRIBUTES_RESTORED' if restored else 'PTY_ATTRIBUTES_CHANGED', flush=True)
sys.exit(code if restored else 88)
"""
        self.child = subprocess.Popen([sys.executable, "-c", wrapper, str(binary), "--config", str(config), *arguments],
                                      stdin=self.slave, stdout=self.slave, stderr=self.slave, preexec_fn=session,
                                      env={**os.environ, "TERM": "xterm-256color"})

    def receive(self, seconds=0.15):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if select.select([self.master], [], [], 0.04)[0]:
                self.output.extend(os.read(self.master, 65536))

    def send(self, value):
        os.write(self.master, value if isinstance(value, bytes) else value.encode())
        self.receive()

    def until(self, predicate):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            self.receive()
            try:
                if predicate():
                    return
            except (OSError, KeyError, ValueError):
                pass
        raise AssertionError(self.output.decode(errors="replace")[-3000:])

    def close(self):
        if self.child.poll() is None:
            self.child.kill()
            self.child.wait()
        os.close(self.master)
        os.close(self.slave)


with tempfile.TemporaryDirectory(prefix="clash-shell-managed-pty-") as work:
    root = Path(work).resolve() / "managed"
    config = Path(work) / "client.json"
    source = Path(work) / "source.yaml"
    source.write_text("mode: rule\nrules: ['MATCH,DIRECT']\n")
    terminal = None
    controller_pid = None

    def controller_process():
        # Locate only the daemon launched for this exact disposable directory.
        for row in subprocess.check_output(["ps", "-axo", "pid=,command="], text=True).splitlines():
            pid, command = row.strip().split(None, 1)
            if command == f"{binary} --managed-daemon {root}":
                return int(pid)
        return None

    def state():
        return json.loads((root / "state.json").read_text())

    def status():
        endpoint = json.loads((root / "controller.json").read_text())
        reply = get_json(f"http://127.0.0.1:{endpoint['port']}/command", endpoint["token"], {"action": "status"})
        assert reply["error"] is None, reply["error"]
        return reply["status"]

    def mode():
        saved = state()
        return get_json(f"http://127.0.0.1:{saved['api_port']}/configs", saved["secret"])["mode"]

    try:
        terminal = Terminal(config, "--managed", "--managed-dir", str(root), "--core-binary", str(core))
        terminal.until(lambda: state()["binary"] == str(core))
        terminal.receive(0.5)
        controller_pid = controller_process()
        assert controller_pid is not None
        terminal.send(",lllll")  # Startup stays on the dashboard; open Backend explicitly.
        terminal.receive(0.3)
        terminal.send("jjjj\rLocal\t" + str(source) + "\r")
        terminal.until(lambda: len(state()["profiles"]) == 1)
        terminal.receive(0.2)
        terminal.send("jjj\r")
        terminal.until(lambda: status()["backend"] is not None and mode() == "rule")
        terminal.receive(0.5)
        terminal.send(",")  # Core settings
        terminal.until(lambda: b"Persistent" in terminal.output)
        terminal.receive(0.4)
        terminal.send("\r")  # Enter editing before sending the value change.
        terminal.send("l")  # rule -> global
        terminal.send("\r")
        terminal.until(lambda: state()["overrides"].get("mode") == "global" and mode() == "global")
        terminal.receive(0.2)
        terminal.send("qq")
        terminal.child.wait(timeout=4)
        terminal.receive()
        assert terminal.child.returncode == 0
        assert b"PTY_ATTRIBUTES_RESTORED" in terminal.output
        assert status()["backend"] is not None and mode() == "global"
        terminal.close()
        terminal = Terminal(config)  # saved opt-in reconnects without flags
        terminal.until(lambda: b"Connected" in terminal.output)
        assert mode() == "global"
        terminal.send(",lllll")
        terminal.receive(0.3)
        terminal.send("jjj\r")  # Stop -> default No
        terminal.send("h\r")
        terminal.until(lambda: status()["backend"] is None)
        terminal.receive(0.2)
        terminal.send("kkk\r")  # Return to External, save mode choice
        terminal.until(lambda: json.loads(config.read_text()).get("managed_root") is None)
        terminal.send("qq")
        terminal.child.wait(timeout=4)
        terminal.receive()
        assert terminal.child.returncode == 0
        assert b"PTY_ATTRIBUTES_RESTORED" in terminal.output
        assert source.read_text() == "mode: rule\nrules: ['MATCH,DIRECT']\n"
        print("PASS: 80x24 managed import, activate, persistent Core setting, quit leaves core running, saved-mode reconnect, explicit stop, return to External, terminal restored")
    finally:
        if terminal:
            terminal.close()
        controller_pid = controller_pid or controller_process()
        if controller_pid is not None:
            os.kill(controller_pid, signal.SIGTERM)
            deadline = time.monotonic() + 4
            while (root / "controller.json").exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            assert not (root / "controller.json").exists(), "managed controller cleanup timed out"
