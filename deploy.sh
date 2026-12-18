#!/usr/bin/env bash
# Root deployment entrypoint for Git Untangle / GitScope (gitscope.cognotik.com).
# Delegates to gitscope/scripts/deploy.sh, forwarding all arguments.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec bash "${ROOT_DIR}/gitscope/scripts/deploy.sh" "$@"
