#!/usr/bin/env python
"""Opt-in SFTP/rsync terminal tests using existing passwordless ssh localhost.

Run: source ~/usr/activate_python.sh; python tests/sftp_localhost.py
Requires ssh localhost already trusted, same user/filesystem, remote rsync/gzip,
and local cargo, Bash, ssh, rsync, gzip, and logzero. No daemon is started or stopped.
All data and wrappers live under /tmp/vimdir-{UID}/vimdir-sftp-localhost-*,
removed even after failure. OpenSSH consumes existing config/keys; this script
never reads private keys or changes SSH configuration/known-host files.
"""

import asyncio
import os
import shlex
import shutil
import sys
import tempfile
import uuid
from pathlib import Path

from logzero import logger

ROOT = Path(__file__).resolve().parents[1]
SSH_OPTIONS = (
    "-oBatchMode=yes",
    "-oStrictHostKeyChecking=yes",
    "-oUpdateHostKeys=no",
    "-oConnectTimeout=5",
    "-oControlMaster=no",
    "-oControlPath=none",
)


async def command(*arguments: str, timeout_s: float = 60) -> None:
    process = await asyncio.create_subprocess_exec(*arguments, cwd=ROOT)
    status = await asyncio.wait_for(process.wait(), timeout_s)
    assert status == 0, f"Command failed ({status}): {arguments[0]}"


def write(path: Path, text: str) -> None:
    logger.info("Writing %s", path)
    path.write_text(text)


async def main() -> int:
    for executable in ("ssh", "rsync", "gzip", "bash", "cargo"):
        if shutil.which(executable) is None:
            logger.warning("SKIP: %s missing", executable)
            return 0
    await command("cargo", "test", "--locked", "--offline", "--no-run", timeout_s=180)
    process = await asyncio.create_subprocess_exec(
        str(ROOT / "target/debug/vimdir"),
        "--print-temp-dir",
        stdout=asyncio.subprocess.PIPE,
    )
    stdout, _ = await asyncio.wait_for(process.communicate(), 5)
    assert process.returncode == 0 and stdout.endswith(b"\n"), (
        "Private temp root unavailable"
    )
    temporary_root = Path(os.fsdecode(stdout.removesuffix(b"\n")))
    logger.info("Using private temporary directory %s", temporary_root)
    with tempfile.TemporaryDirectory(
        prefix="vimdir-sftp-localhost-", dir=temporary_root
    ) as temporary:
        fixture = Path(temporary)
        logger.info("Creating isolated localhost fixture %s", fixture)
        try:
            sentinel = fixture / "shared-filesystem-token"
            token = uuid.uuid4().hex
            write(sentinel, token + "\n")
            logger.info("Checking ssh localhost user and shared fixture %s", sentinel)
            # Prove localhost resolves to this user and filesystem before any
            # mutation test. No private keys/configuration are inspected here.
            remote_check = f"cat -- {shlex.quote(str(sentinel))} && id -u && command -v rsync >/dev/null && command -v gzip >/dev/null"
            process = await asyncio.create_subprocess_exec(
                "/usr/bin/ssh",
                *SSH_OPTIONS,
                "localhost",
                remote_check,
                stdout=asyncio.subprocess.PIPE,
            )
            stdout, _ = await asyncio.wait_for(process.communicate(), 15)
            assert process.returncode == 0, (
                "Passwordless, already-trusted ssh localhost and remote rsync/gzip are required"
            )
            assert stdout == f"{token}\n{os.getuid()}\n".encode(), (
                "localhost must reach the same user and shared /tmp filesystem"
            )
            logger.info("Reading local negative control %s", sentinel)
            assert sentinel.read_text() == token + "\n", (
                "SSH preflight altered the sentinel"
            )
            (fixture / "bin").mkdir()
            # Do not supply -F or identity options: authentication and aliases
            # come from the user's normal OpenSSH configuration. Pin host-key
            # policy for the test so no known_hosts updates can occur.
            write(
                fixture / "bin/ssh",
                '#!/bin/sh\nexec /usr/bin/ssh -oBatchMode=yes -oStrictHostKeyChecking=yes -oUpdateHostKeys=no "$@"\n',
            )
            (fixture / "bin/ssh").chmod(0o700)
            write(
                fixture / "bin/rsync",
                '#!/bin/sh\npwd -P > "$VIMDIR_SFTP_FIXTURE/rsync-cwd"\nexec /usr/bin/rsync "$@"\n',
            )
            (fixture / "bin/rsync").chmod(0o700)
            await command(
                "env",
                f"VIMDIR_SFTP_FIXTURE={fixture}",
                "VIMDIR_SFTP_TEST_HOST=localhost",
                "cargo",
                "test",
                "--locked",
                "--offline",
                "sftp_remote_",
                "--",
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            )
            logger.info("Reading unchanged outer sentinel %s", sentinel)
            assert sentinel.read_text() == token + "\n", (
                "Remote operations escaped the selected sync directories"
            )
            logger.info(
                "PASS: localhost SFTP/rsync round trip, cancellation, mutations, directory browsing, sync options and remote preview"
            )
        finally:
            logger.info("Removing localhost fixture %s", fixture)
    assert not fixture.exists(), "Localhost fixture was not removed"
    return 0


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
