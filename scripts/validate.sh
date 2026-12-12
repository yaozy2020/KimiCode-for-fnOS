#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
if ! command -v npm >/dev/null && [[ -d /vol2/@appcenter/nodejs_v24/bin ]]; then
    export PATH="/vol2/@appcenter/nodejs_v24/bin:$PATH"
fi

printf '%s\n' '核对 Git 索引中的可执行位'
for file in cmd/main cmd/install_init cmd/install_callback cmd/upgrade_init \
            cmd/upgrade_callback cmd/uninstall_init cmd/uninstall_callback \
            cmd/config_init cmd/config_callback cmd/kimi-code-managed \
            cmd/kimi-code-sandbox scripts/build.sh scripts/audit.sh tools/resolve-fnpack.py; do
    mode=$(git ls-files -s -- "$file" | awk '{print $1}')
    if [[ $mode != 100755 ]]; then
        printf '%s 应为 100755，当前为 %s\n' "$file" "${mode:-未跟踪}" >&2
        exit 1
    fi
done

bash scripts/audit.sh --static
python3 -B scripts/test-check-upstream.py
python3 -B tools/test-resolve-fnpack.py
if [[ ${KIMICODE_SANDBOX_VERIFIED:-0} == 1 ]]; then
    printf '%s\n' '使用本次 CI 容器中已通过的 namespace 沙箱检查'
else
    python3 -B scripts/test-sandbox.py
    python3 -B scripts/test-runtime-environment.py
fi
python3 -B scripts/test-engine-store.py
python3 -B scripts/test-fpk-audit.py

printf '%s\n' '检查 Rust supervisor'
(
    cd supervisor
    cargo fmt --check
    cargo check --locked
    cargo test --locked
    cargo clippy --locked -- -D warnings
)

printf '%s\n' '检查 Vue 安装引导状态'
node --test web/test/setup.test.mjs

printf '%s\n' '构建 Vue 管理页'
registry_args=()
if [[ -n ${NPM_REGISTRY:-} ]]; then
    registry_args+=(--registry="$NPM_REGISTRY")
fi
npm ci --prefix web "${registry_args[@]}" --no-audit --no-fund
npm run build --prefix web
