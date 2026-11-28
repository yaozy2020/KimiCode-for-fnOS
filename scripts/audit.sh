#!/bin/bash
set -euo pipefail

script_dir=$(cd -P -- "${BASH_SOURCE[0]%/*}" && pwd)
exec python3 "$script_dir/audit.py" "$@"
