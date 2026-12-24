#!/bin/bash
# Run open-source Mozc on a held-out TSV inside WSL Ubuntu, as a normal user.
# One-time setup (as root in WSL):
#   apt-get install -y emacs-mozc-bin mozc-data && useradd -m jpk
# Usage (from Windows):
#   wsl -d Ubuntu -u root -- bash /mnt/c/.../tests/mozc/run_mozc.sh /mnt/c/.../tests/holdout_romaji.tsv /mnt/c/.../mozc_out.tsv
# Then score with the same rules as our engine:
#   jpk score mozc_out.tsv
# Mozc exits silently (code 255) if ~/.config is missing, hence the mkdir.
set -e
HERE="$(cd "$(dirname "$0")" && pwd)"
su - jpk -c "mkdir -p ~/.config; python3 '$HERE/mozc_run.py' '$1' /tmp/mozc_out.tsv"
cp /tmp/mozc_out.tsv "$2"
pkill -u jpk mozc_server || true
