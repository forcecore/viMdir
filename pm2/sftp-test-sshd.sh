#!/bin/bash
# Disposable localhost SFTP test daemon, port 10022 (22 + 10000).
# Start: pm2 start pm2/sftp-test-sshd.sh --namespace vimdir-sftp-e2e --name vimdir-sftp-e2e-sshd -- /tmp/FIXTURE/sshd_config
# Stop: pm2 delete vimdir-sftp-e2e
# The Python harness supplies a private fixture config; no production keys/config.
set -euo pipefail
printf 'Reading SSH test server config: %s\n' "$1"
exec /usr/bin/sshd -D -e -f "$1" 2>&1
