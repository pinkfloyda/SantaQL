"""Verify batch and interactive SantaQL through a temporary, loopback-only SSH server."""

import base64
import errno
import fcntl
import getpass
import json
import os
from pathlib import Path
import pty
import re
import select
import shlex
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import time


def check(binary, data):
    sshd = shutil.which("sshd") or "/usr/sbin/sshd"
    user = getpass.getuser()
    linux = sys.platform.startswith("linux")
    sudo = ["sudo", "-n"] if linux and os.geteuid() != 0 else []
    with tempfile.TemporaryDirectory(prefix="santaql-ssh-") as directory:
        root = Path(directory)
        for name in ("client", "host"):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", root / name], check=True)
        (root / "known_hosts").write_text("santaql-smoke " + (root / "host.pub").read_text())
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        config = root / "sshd_config"
        pid_file = root / "sshd.pid"
        config.write_text(f"""Port {port}
ListenAddress 127.0.0.1
PidFile {pid_file}
HostKey {root / 'host'}
AuthorizedKeysFile {root / 'client.pub'}
StrictModes no
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM {'yes' if linux else 'no'}
AllowUsers {user}
DisableForwarding yes
""")
        if linux:
            subprocess.run([*sudo, "install", "-d", "-m", "755", "/run/sshd"], check=True)
        server = [*sudo, sshd, "-D", "-e", "-f", str(config)]
        ssh = [
            "ssh", "-F", "/dev/null", "-e", "none",
            "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
            "-o", "StrictHostKeyChecking=yes", "-o", f"UserKnownHostsFile={root / 'known_hosts'}",
            "-o", "HostKeyAlias=santaql-smoke", "-p", str(port),
            "-i", str(root / "client"),
        ]
        destination = [f"{user}@127.0.0.1"]
        remote = shlex.join(["env", "TERM=xterm-256color", "NO_COLOR=1", str(binary), str(data)])
        daemon = subprocess.Popen(server)
        try:
            deadline = time.monotonic() + 5
            while True:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=.3):
                        break
                except OSError:
                    if daemon.poll() is not None or time.monotonic() >= deadline:
                        raise
                    time.sleep(.1)
            batch = subprocess.check_output(
                [*ssh, "-T", *destination, remote + " -q " + shlex.quote("Hotel { name } | order by name")],
                timeout=15,
            )
            assert json.loads(batch) == [{"name": "Harbor Hotel"}, {"name": "Park Hotel"}]

            master, slave = pty.openpty()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 35, 132, 0, 0))
            try:
                process = subprocess.Popen(
                    [*ssh, "-tt", *destination, remote], stdin=slave, stdout=slave, stderr=slave
                )
            finally:
                os.close(slave)

            output = bytearray()
            read_position = 0

            def read_until(pattern):
                nonlocal read_position
                until = time.monotonic() + 12
                while True:
                    match = pattern.search(output, read_position)
                    if match:
                        read_position = match.end()
                        return match.groups()
                    remaining = until - time.monotonic()
                    if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
                        raise AssertionError(f"Missing {pattern.pattern!r} in SSH terminal output: {bytes(output[-4500:])!r}")
                    try:
                        chunk = os.read(master, 65536)
                    except OSError as error:
                        if error.errno != errno.EIO:
                            raise
                        chunk = b""
                    if not chunk:
                        raise AssertionError(f"SSH ended before {pattern.pattern!r}: {bytes(output[-4500:])!r}")
                    output.extend(chunk)

            def wait_for(marker):
                read_until(re.compile(re.escape(marker)))

            def paste(text):
                os.write(master, b"\x1b[200~" + text + b"\x1b[201~")

            def escape_to_normal():
                os.write(master, b"\x1b")
                wait_for(b"NORM")  # The unchanged suffix of the mode is not always redrawn.

            def copied_text(keys=b"", *, select_all=True):
                selection = b"\x01" if select_all else b""  # Ctrl+A
                os.write(master, keys + selection + b"\x03")  # Ctrl+C
                (payload,) = read_until(re.compile(rb"\x1b\]52;c;([A-Za-z0-9+/=]+)(?:\x07|\x1b\\)"))
                return base64.b64decode(payload, validate=True)

            try:
                wait_for(b"\x1b[?1049h")
                # The status is contiguous even when redraws position each word
                # of the load report separately with cursor escapes.
                wait_for(b"2 tables")
                first = b"Hotel { name }\n| order by name"
                second = b"alpha   beta gamma\nnext"
                os.write(master, b"\x14")  # Ctrl+T
                wait_for(b"Query 1")
                paste(first)
                os.write(master, b"\x12")  # Ctrl+R
                wait_for(b"Harbor")
                wait_for(b"Park")

                for key, marker in (
                    (b"\x1b", b"NORMAL"),
                    (b"i", b"INSERT"),
                    (b"\x1b", b"Ctrl+V Paste"),  # Dismiss the suggestion popup first.
                    (b"\x1b", b"NORMAL"),
                ):
                    os.write(master, key)
                    wait_for(marker)
                assert copied_text(b"0v", select_all=False) == b"|", "v should select one character"
                escape_to_normal()
                assert copied_text(b"V", select_all=False) == b"\n| order by name", "V should select the current line"
                assert copied_text() == first, "Ctrl+A and Ctrl+C should copy the whole draft"
                os.write(master, b"\x16")  # Ctrl+V points users to the terminal's Paste command over SSH.
                wait_for(b"terminal's")
                assert copied_text() == first, "Ctrl+V over SSH should leave the draft intact"
                expected_rows = [{"name": "Harbor Hotel"}, {"name": "Park Hotel"}]
                assert json.loads(copied_text(b"\x1b[Z")) == expected_rows, "Shift+Tab should focus results"
                assert copied_text(b"\x1b[Z\x1b[Z") == first, "Shift+Tab should cycle through the prompt to the draft"

                os.write(master, b"\x14")  # Ctrl+T
                wait_for(b"Query 2")
                paste(second)
                assert copied_text() == second, "Ctrl+T should open a separate draft"
                assert copied_text(b"\x10") == first, "Ctrl+P should select the previous tab"
                assert copied_text(b"\x0e") == second, "Ctrl+N should select the next tab"
                assert copied_text(b"\x10") == first, "Ctrl+P should return to the first tab"
                assert copied_text(b"\x1d") == second, "Ctrl+] should select the next tab"
                escape_to_normal()
                assert copied_text(b"gg0dw") == b"beta gamma\nnext", "dw should cut the word and trailing spaces"
                escape_to_normal()
                assert copied_text(b"P") == second, "P should restore the cut word"
                escape_to_normal()
                assert copied_text(b"0wwd$") == b"alpha   beta \nnext", "d$ should cut to the end of the line"
                escape_to_normal()
                assert copied_text(b"p") == second, "p should restore the cut text"
                escape_to_normal()
                assert copied_text(b"u") == b"alpha   beta \nnext", "u should undo the paste"
                os.write(master, b"\x04")  # Ctrl+D asks once more before discarding text.
                wait_for(b"unsaved")
                assert copied_text(b"\x04") == first, "A second Ctrl+D should close the active tab"
                os.write(master, b"\x0c\x1b[Z")  # Ctrl+L, then Shift+Tab to focus the cleared output.
                wait_for(b"Output")
                os.write(master, b"\x1b[Z")  # Shift+Tab to the command prompt.
                paste(b"stale-input")
                wait_for(b"stale-input")
                os.write(master, b"\x1b")  # Esc clears the pending command.
                wait_for(b" " * len(b"stale-input"))
                os.write(master, b"catalog\r")
                wait_for(b"Booking")  # The catalog should run without the discarded prefix.
                os.write(master, b"\x1b[20~")  # F9 closes the remaining tab after a second press.
                wait_for(b"unsaved")
                os.write(master, b"\x1b[20~")
                wait_for(b"2 tables")
                os.write(master, b"quit\r")
                wait_for(b"\x1b[?1049l")
                assert process.wait(timeout=10) == 0
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                os.close(master)

        finally:
            if daemon.poll() is None:
                if sudo and pid_file.is_file():
                    # Target the listener. The sudo supervisor can ignore TERM.
                    listener_pid = int(pid_file.read_text())
                    subprocess.run([*sudo, "kill", "-TERM", str(listener_pid)], check=True)
                else:
                    daemon.terminate()
                daemon.wait(timeout=5)

    print("OpenSSH smoke test passed: PTY startup, query execution, Vim modes, clipboard, tabs, focus and exit.")


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
