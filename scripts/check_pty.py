"""Smoke the real Crossterm loop and terminal restoration in a macOS/Linux PTY."""
import fcntl
import json
import urllib.request
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time
import tempfile

root = Path(__file__).resolve().parents[1]
binary = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else root / "target/debug/clash-shell"


def run(exit_key, backend_port=None):
    config_dir = tempfile.TemporaryDirectory(prefix="clash-shell-pty-")
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 120, 0, 0))

    def session():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    # Keep the controlling session alive until attributes are checked (macOS).
    wrapper = """import subprocess, sys, termios
before = termios.tcgetattr(0)
code = subprocess.call(sys.argv[1:])
restored = termios.tcgetattr(0) == before
print('PTY_ATTRIBUTES_RESTORED' if restored else 'PTY_ATTRIBUTES_CHANGED', flush=True)
sys.exit(code if restored else 88)
"""
    arguments=[str(binary),"--config",str(Path(config_dir.name)/"config.json")]
    if backend_port is not None:
        arguments += ["--port",str(backend_port),"--secret",""]
    child = subprocess.Popen(
        [sys.executable, "-c", wrapper, *arguments], stdin=slave, stdout=slave, stderr=slave,
        env={**os.environ, "TERM": "xterm-256color"}, preexec_fn=session,
    )
    output = bytearray()

    def receive(seconds):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if select.select([master], [], [], 0.05)[0]:
                output.extend(os.read(master, 65536))

    def send(data):
        os.write(master, data)
        receive(0.12)

    def resize(width, height):
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))
        os.killpg(child.pid, signal.SIGWINCH)
        receive(0.2)

    try:
        deadline = time.monotonic() + 3
        while b"MIHOMO" not in output and child.poll() is None and time.monotonic() < deadline:
            receive(0.1)
        assert b"MIHOMO" in output, f"initial frame missing: {output.decode(errors='replace')[-2000:]}"
        if backend_port is None:
            send(b"\t\rq")  # Connect -> Name -> edit; q is text
            assert child.poll() is None, "q inside text editing exited"
            send(b"\x1b")
            send(b"\x1b")
            send(b"cpor")
        else:
            receive(0.8)
            assert b"Connected" in output, "core connection missing"
            send(b"/main")
            assert b"Filter:" in output, "global filter input missing"
            send(b"\rcp")
            send(b"\x1b")  # Clear global filter, preserving the selected group.
            send(b"?")
            assert b"Keyboard" in output, "question-mark help missing"
            send(b"\x04\x15")  # Ctrl+d / Ctrl+u scroll help.
            send(b"\x1b")
            send(b"cup ")  # Pause activity, switch to Proxy and expand.
            assert b"nodes" in output, "expanded proxy grid missing"
            send(b"\x1b")
            send(b"r")
            assert b"Runtime" in output, "Rules pane missing"
            send("，ｌｌｌｌ".encode("utf-8"))
            assert b"Providers" in output, "Provider settings missing"
            send(b"i")
            send(b"\x1b[F")  # Full provider JSON extends below the viewport.
            assert b"vehicleType" in output, "Provider details missing"
            send(b"q")
            assert child.poll() is None, "q in Provider info exited"
            send(b",ll\rq")
            assert child.poll() is None, "q in test URL editing exited"
            send(b"\x1b")
            send(b"\x1b")
        send(b"\x1b[<0;48;10M\x1b[<0;48;10m")
        send(b"?")
        resize(79, 24)
        assert b"Terminaltoosmall" in re.sub(rb"\s+", b"", re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", output))
        send(b"q")
        assert child.poll() is None, "q in a hidden overlay exited"
        send(b"\r")
        resize(120, 36)
        send(b"?")
        assert b"Keyboard" in output, "? help shortcut missing"
        send(b"\x04\x15jjq")
        assert child.poll() is None, "q in Help exited"
        for close in (b"q", b"\x1b"):
            send(b"/core\r,")
            send(close)
            assert child.poll() is None, "closing filtered Settings exited"
            send(b"\x1b")  # The retained Filter is cleared after the overlay closes.
            assert child.poll() is None, "Settings consumed the Filter before closing"
        send(b",hh")
        assert b"Catppuccin" in output and b"Monokai" in output, "palette choices missing"
        send(b"j\r")
        receive(0.3)
        saved = json.loads((Path(config_dir.name) / "config.json").read_text())
        assert saved["color_scheme"] == "monokai", saved
        send(b"kq")  # Cancel a Catppuccin preview; Monokai remains saved.
        assert child.poll() is None, "q in Palette exited"
        assert saved["profiles"] == [], "Palette changed backend profiles"
        send(exit_key)
        child.wait(timeout=3)
        receive(0.1)
        assert child.returncode == 0, output.decode(errors="replace")[-2000:]
        assert b"PTY_ATTRIBUTES_RESTORED" in output, "terminal attributes not restored"
        assert b"\x1b[?1049l" in output, "alternate screen not restored"
        assert b"\x1b[?1000l" in output, "mouse capture not disabled"
        return len(output)
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
        os.close(master)
        os.close(slave)
        config_dir.cleanup()


for key, label in [(b"q", "q"), (b"\x1b", "Esc"), (b"\x03", "Ctrl+C")]:
    size = run(key)
    print(f"PASS: PTY key/mouse/resize smoke; {label} exits 0 and restores terminal ({size} output bytes)")

if core_binary := os.environ.get("MIHOMO_TEST_BINARY"):
    import socket
    with tempfile.TemporaryDirectory(prefix="clash-shell-routing-pty-") as work:
        with socket.socket() as port_socket:
            port_socket.bind(("127.0.0.1",0))
            api_port=port_socket.getsockname()[1]
        config={"external-controller":f"127.0.0.1:{api_port}","mixed-port":0,"log-level":"silent","dns":{"enable":False},
            "proxy-groups":[{"name":"main","type":"select","proxies":["DIRECT","REJECT"]}],
            "proxy-providers":{"inline":{"type":"inline","payload":[{"name":"local direct","type":"direct"}]}},
            "rule-providers":{"inline":{"type":"inline","behavior":"domain","payload":["example.test"]}},
            "rules":["DOMAIN,example.test,DIRECT","MATCH,main"]}
        config_path=Path(work)/"config.yaml"
        config_path.write_text(json.dumps(config))
        with open(Path(work)/"core.log","wb") as log:
            core=subprocess.Popen([core_binary,"-d",work,"-f",str(config_path)],stdout=log,stderr=log)
            try:
                opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
                deadline=time.monotonic()+5
                while True:
                    try:
                        with opener.open(f"http://127.0.0.1:{api_port}/version",timeout=0.3) as response:
                            assert response.status==200
                        break
                    except OSError:
                        if time.monotonic()>deadline: raise
                        time.sleep(0.05)
                size=run(b"q",api_port)
                print(f"PASS: connected PTY Filter/help/palette, proxy grid, Rules, tabbed Settings, Provider details, preference editing and terminal restoration ({size} output bytes)")
            finally:
                core.terminate()
                core.wait(timeout=3)
