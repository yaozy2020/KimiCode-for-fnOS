#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
if ! command -v npm >/dev/null && [[ -d /vol2/@appcenter/nodejs_v24/bin ]]; then
    export PATH="/vol2/@appcenter/nodejs_v24/bin:$PATH"
fi

printf '%s\n' '核对 Git 索引中的可执行位'
python3 -B scripts/fpk_layout.py check-index

bash scripts/audit.sh --static
python3 -B scripts/test-check-upstream.py
python3 -B scripts/test-listen-addresses.py
python3 -B tools/test-resolve-fnpack.py
if [[ ${KIMICODE_SANDBOX_VERIFIED:-0} == 1 ]]; then
    printf '%s\n' '使用本次 CI 容器中已通过的 namespace 沙箱检查'
else
    python3 -B scripts/test-sandbox.py
    python3 -B scripts/test-runtime-environment.py
fi
printf '%s\n' '安装锁定的解析器和管理页构建依赖'
registry_args=()
if [[ -n ${NPM_REGISTRY:-} ]]; then
    registry_args+=(--registry="$NPM_REGISTRY")
fi
npm ci --prefix web "${registry_args[@]}" --no-audit --no-fund
python3 -B scripts/test-engine-store.py
python3 -B scripts/test-fpk-audit.py

printf '%s\n' '检查 Rust supervisor'
(
    cd supervisor
    cargo fmt --check
    cargo check --locked
    (
        # Development fixtures select projects and serve files by absolute path.
        # /var is restricted, and hidden components such as .local-dev are rejected.
        # The fnOS sandbox provides a private /tmp tmpfs without volume ACLs.
        umask 077
        test_tmp=$(mktemp -d /tmp/kimicode-test.XXXXXXXX)
        trap 'rm -rf -- "$test_tmp"' EXIT
        TMPDIR="$test_tmp" cargo test --locked
    )
    cargo clippy --locked -- -D warnings
)

printf '%s\n' '检查 Vue 安装引导状态'
node --test web/test/*.test.mjs

printf '%s\n' '构建 Vue 管理页'
npm run build --prefix web
