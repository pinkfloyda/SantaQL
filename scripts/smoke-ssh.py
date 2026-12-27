"""Verify batch and interactive SantaQL through a temporary, loopback-only SSH server."""

import errno
import fcntl
import getpass
import json
import os
from pathlib import Path
import pty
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
    with tempfile.TemporaryDirectory(prefix="santaql-ssh-") as directory:
        root = Path(directory)
        for name in ("client", "host"):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", root / name], check=True)
        (root / "known_hosts").write_text("santaql-smoke " + (root / "host.pub").read_text())
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        config = root / "sshd_config"
        config.write_text(f"""Port {port}
ListenAddress 127.0.0.1
PidFile {root / 'sshd.pid'}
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
            subprocess.run(["sudo", "-n", "install", "-d", "-m", "755", "/run/sshd"], check=True)
        server = (["sudo", "-n"] if linux else []) + [sshd, "-D", "-e", "-f", str(config)]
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

            def wait_for(marker):
                until = time.monotonic() + 12
                while marker not in output:
                    remaining = until - time.monotonic()
                    if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
                        raise AssertionError(f"Missing {marker!r} in SSH terminal output: {bytes(output[-4500:])!r}")
                    try:
                        chunk = os.read(master, 65536)
                    except OSError as error:
                        if error.errno != errno.EIO:
                            raise
                        chunk = b""
                    if not chunk:
                        raise AssertionError(f"SSH ended before {marker!r}: {bytes(output[-4500:])!r}")
                    output.extend(chunk)

            try:
                # The status is contiguous even when redraws position each word
                # of the load report separately with cursor escapes.
                wait_for(b"2 tables")
                assert b"\x1b[?1049h" in output
                os.write(master, b"query\r")
                wait_for(b"Draft")
                os.write(master, b"\x1b[200~Hotel { name } | order by name\x1b[201~\x12")
                wait_for(b"Harbor")
                wait_for(b"Park")
                os.write(master, b"\x03quit\r")
                wait_for(b"\x1b[?1049l")
                assert process.wait(timeout=10) == 0
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                os.close(master)

        finally:
            if daemon.poll() is None:
                daemon.terminate()
                daemon.wait(timeout=5)

    print("OpenSSH smoke test passed: batch JSON, PTY startup, Ctrl+R, Ctrl+C and terminal restoration.")


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
