#!/usr/bin/env python
"""Real SFTP/rsync terminal tests with a disposable pm2-owned SSH server.

Run: source ~/usr/activate_python.sh; python tests/sftp_e2e.py
Prerequisites: pm2, sshd, ssh-keygen, rsync, gzip, cargo, hashed_util, logzero.
Recovery: pm2 delete vimdir-sftp-e2e; the logged temporary fixture is disposable.
Uses generated fixture keys only. Never reads ~/.ssh or production credentials.
"""

import asyncio
import os
import pwd
import shutil
import sys
import tempfile
from pathlib import Path

from hashed_util import pm2 as pm2mod
from logzero import logger

ROOT = Path(__file__).resolve().parents[1]
NAMESPACE = "vimdir-sftp-e2e"
SERVER = f"{NAMESPACE}-sshd"


async def command(*arguments: str, timeout_s: float = 60) -> None:
    process = await asyncio.create_subprocess_exec(*arguments, cwd=ROOT)
    status = await asyncio.wait_for(process.wait(), timeout_s)
    assert status == 0, f"Command failed ({status}): {arguments[0]}"


def write(path: Path, text: str) -> None:
    logger.info("Writing %s", path)
    path.write_text(text)


async def cleanup() -> None:
    workers = await pm2mod.jlist()
    if any(
        worker.get("pm2_env", {}).get("namespace") == NAMESPACE for worker in workers
    ):
        await pm2mod.flush_logs(SERVER)
        await pm2mod.delete_worker(NAMESPACE)


async def main() -> int:
    for executable in ("pm2", "sshd", "ssh-keygen", "rsync", "gzip", "cargo"):
        if shutil.which(executable) is None:
            logger.warning("SKIP: %s missing", executable)
            return 0
    await command("cargo", "test", "--locked", "--offline", "--no-run", timeout_s=180)
    await cleanup()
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
        prefix="vimdir-sftp-e2e-", dir=temporary_root
    ) as temporary:
        fixture = Path(temporary)
        logger.info("Creating disposable SSH fixture %s", fixture)
        try:
            for name in ("client", "host"):
                logger.info("Generating disposable key pair %s", fixture / name)
                await command(
                    "ssh-keygen",
                    "-q",
                    "-t",
                    "ed25519",
                    "-N",
                    "",
                    "-f",
                    str(fixture / name),
                )
            host_public = fixture / "host.pub"
            logger.info("Reading disposable public host key %s", host_public)
            host_key = " ".join(host_public.read_text().split()[:2])
            write(fixture / "known_hosts", f"[127.0.0.1]:10022 {host_key}\n")
            username = pwd.getpwuid(os.getuid()).pw_name
            write(
                fixture / "sshd_config",
                f"""Port 10022
ListenAddress 127.0.0.1
HostKey {fixture}/host
AuthorizedKeysFile {fixture}/client.pub
StrictModes no
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
PidFile none
AllowUsers {username}
Subsystem sftp internal-sftp
LogLevel VERBOSE
""",
            )
            write(
                fixture / "ssh_config",
                f"""Host vimdir-e2e
  HostName 127.0.0.1
  Port 10022
  User {username}
  IdentityFile {fixture}/client
  IdentitiesOnly yes
  UserKnownHostsFile {fixture}/known_hosts
  StrictHostKeyChecking yes
  BatchMode yes
""",
            )
            (fixture / "bin").mkdir()
            write(
                fixture / "bin/ssh",
                '#!/bin/sh\nexec /usr/bin/ssh -F "$VIMDIR_SFTP_FIXTURE/ssh_config" "$@"\n',
            )
            (fixture / "bin/ssh").chmod(0o700)
            write(
                fixture / "bin/rsync",
                '#!/bin/sh\npwd -P > "$VIMDIR_SFTP_FIXTURE/rsync-cwd"\nexec /usr/bin/rsync "$@"\n',
            )
            (fixture / "bin/rsync").chmod(0o700)
            await pm2mod.start_process(
                str(ROOT / "pm2/sftp-test-sshd.sh"),
                pm2_name=SERVER,
                pm2_namespace=NAMESPACE,
                args=[str(fixture / "sshd_config")],
                interpreter="none",
            )
            deadline = asyncio.get_running_loop().time() + 10
            while True:
                state = await pm2mod.proc_state(SERVER)
                assert state is not None and state.restart_time == 0, (
                    "Test SSH server crashed/restarted"
                )
                process = await asyncio.create_subprocess_exec(
                    "/usr/bin/ssh",
                    "-F",
                    str(fixture / "ssh_config"),
                    "-oConnectTimeout=1",
                    "vimdir-e2e",
                    "true",
                    stdout=asyncio.subprocess.DEVNULL,
                    stderr=asyncio.subprocess.DEVNULL,
                )
                if await asyncio.wait_for(process.wait(), 3) == 0:
                    break
                assert asyncio.get_running_loop().time() < deadline, (
                    "SSH fixture never became reachable"
                )
                await asyncio.sleep(0.1)
            await command(
                "env",
                f"VIMDIR_SFTP_FIXTURE={fixture}",
                "VIMDIR_SFTP_TEST_HOST=vimdir-e2e",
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
            logger.info(
                "PASS: real SFTP/rsync, SSH alias/key configuration, content and cancellation checks"
            )
            await pm2mod.stop_process(SERVER)
            await command(
                "env",
                f"VIMDIR_SFTP_FIXTURE={fixture}",
                "cargo",
                "test",
                "--locked",
                "--offline",
                "sftp_absent_server_fails_without_changing_files",
                "--",
                "--ignored",
                "--test-threads=1",
                "--nocapture",
                timeout_s=15,
            )
            logger.info("PASS: absent server fails without modifying local data")
        except AssertionError as error:
            logger.error("FAILED: %s", error)
            logger.error("SSH test log:\n%s", await pm2mod.read_logs(SERVER, 50))
            return 1
        finally:
            await cleanup()
            logger.info("Removing disposable SSH fixture %s", fixture)
    workers = await pm2mod.jlist()
    assert not any(
        worker.get("pm2_env", {}).get("namespace") == NAMESPACE for worker in workers
    ), "Test namespace leaked"
    return 0


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
