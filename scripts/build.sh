#!/bin/bash
set -euo pipefail

script_dir=$(cd -P -- "${BASH_SOURCE[0]%/*}" && pwd)
project=$(dirname -- "$script_dir")
if [[ -d /vol2/@appcenter/nodejs_v24/bin ]]; then
    export PATH="/vol2/@appcenter/nodejs_v24/bin:$PATH"
fi

fail() {
    printf '构建失败：%s\n' "$1" >&2
    exit 1
}

[[ $(uname -m) == x86_64 && $(uname -s) == Linux ]] || fail 'Kimi Code FPK 需要 Linux x86_64 构建环境。'
for command in bash python3 cargo npm node corepack git fnpack sha256sum; do
    command -v "$command" >/dev/null || fail "找不到构建命令 $command。"
done
"$script_dir/audit.sh" --static

umask 022
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-0}"
work=$(mktemp -d -- "$script_dir/.build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
stage="$work/stage"
mkdir -p -- "$stage" "$work/web" "$work/package"
python3 "$project/tools/resolve-fnpack.py" --verify "$(command -v fnpack)" > "$work/fnpack.json" ||
    fail 'fnpack 身份校验失败。'

printf '%s\n' '构建 Rust supervisor …'
# reqwest 的 TLS 后端 ring 需要 musl C 编译器。这里只提供 CC，保持 rustc 自带的 musl
# 自包含链接；覆盖链接器（例如 musl-gcc 的 specs）会产出无法启动的非 PIE 二进制。
if [[ -z ${CC_x86_64_unknown_linux_musl:-} ]]; then
    for candidate in x86_64-linux-musl-gcc musl-gcc; do
        if command -v "$candidate" >/dev/null; then
            export CC_x86_64_unknown_linux_musl=$candidate
            break
        fi
    done
fi
[[ -n ${CC_x86_64_unknown_linux_musl:-} ]] ||
    fail '缺少 musl C 编译器（x86_64-linux-musl-gcc 或 musl-gcc），无法编译 ring。'
cp -- "$project/supervisor/"{Cargo.toml,Cargo.lock} "$work/"
cp -a -- "$project/supervisor/src" "$work/src"
CARGO_TARGET_DIR="$work/target" cargo build --manifest-path "$work/Cargo.toml" --locked --release \
    --target x86_64-unknown-linux-musl || fail 'supervisor 构建失败。'
rust_binary="$work/target/x86_64-unknown-linux-musl/release/kimicode-supervisor"
[[ -x $rust_binary ]] || fail 'supervisor 编译产物缺失。'
rust_sha=$(sha256sum -- "$rust_binary")
rust_sha=${rust_sha%% *}

printf '%s\n' '构建 Vue 管理页 …'
# 管理页展示的外壳版本以 app/manifest 为准；Vite 会把 VITE_ 前缀的环境变量注入 import.meta.env。
app_version=$(awk -F= '$1 ~ /^version[[:blank:]]*$/ { gsub(/[[:blank:]]/, "", $2); print $2 }' "$project/app/manifest")
[[ $app_version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9]+)?$ ]] || fail 'app/manifest 缺少合法的 version。'
export VITE_APP_VERSION=$app_version
cp -- "$project/web/"{package.json,package-lock.json,index.html,tsconfig.json,vite.config.ts} "$work/web/"
cp -a -- "$project/web/src" "$work/web/src"
if [[ -d $project/web/public ]]; then
    cp -a -- "$project/web/public" "$work/web/public"
fi
(
    cd -- "$work/web"
    npm ci --no-audit --no-fund
    npm run build
) || fail '管理页构建失败。'
[[ -s $work/web/dist/index.html ]] || fail 'web/dist/index.html 未生成。'

printf '%s\n' '构建 fnOS 子路径 Kimi 基线 Web …'
kimi_commit=''
while IFS='=' read -r name value; do
    case $name in
        KIMI_SOURCE_COMMIT) kimi_commit=$value ;;
    esac
done < "$script_dir/kimi-2.10.0.lock"
[[ $kimi_commit =~ ^[0-9a-f]{40}$ ]] || fail '锁定文件缺少合法的 KIMI_SOURCE_COMMIT。'
kimi_source=${KIMI_SOURCE_DIR:-$script_dir/out/kimi-code-src-2.10.0}
if [[ ! -d $kimi_source/.git ]]; then
    mkdir -p -- "${kimi_source%/*}"
    git clone --filter=blob:none --no-checkout https://github.com/MoonshotAI/kimi-code.git "$kimi_source" || fail '无法取得 Kimi 上游源码。'
    git -C "$kimi_source" checkout --detach "$kimi_commit" || fail '无法检出锁定的 Kimi 源码。'
fi
[[ $(git -C "$kimi_source" rev-parse HEAD) == "$kimi_commit" ]] || fail 'Kimi 源码工作区不是锁定提交。'
patched() {
    grep -q 'function webBasePath' -- "$kimi_source/apps/desktop/src/renderer/api/config.ts" \
        && grep -q 'fnos-instance' -- "$kimi_source/apps/desktop/src/renderer/api/config.ts" \
        && grep -q 'fnOS base path' -- "$kimi_source/apps/desktop/src/renderer/api/config.test.ts" \
        && grep -q 'KIMI_CODE_BASE_PATH' -- "$kimi_source/apps/desktop/vite.web.config.ts" \
        && grep -q '/app/kimicode/web' -- "$kimi_source/packages/app-client/src/client/sessionRoute.ts" \
        && grep -q 'SOURCE_DATE_EPOCH' -- "$kimi_source/packages/vite-preset/src/index.ts" \
        && [[ -f $kimi_source/packages/vite-preset/vitest.config.ts ]]
}
patch_fingerprint=$(sha256sum -- "$project/patches/kimi-code-2.7.3-fnos-web.patch" \
    "$project/patches/kimi-code-2.7.3-fnos-web-tests.patch" \
    "$project/patches/kimi-code-fnos-instance.patch" | sha256sum)
patch_fingerprint=${patch_fingerprint%% *}
patch_marker="$kimi_source/.git/fnos-patch-fingerprint"
cached_fingerprint=''
if [[ -f $patch_marker ]]; then
    read -r cached_fingerprint < "$patch_marker"
fi
if patched; then
    [[ $cached_fingerprint == "$patch_fingerprint" ]] ||
        fail 'fnOS Web 补丁已变化或缓存缺少指纹；请使用新的 KIMI_SOURCE_DIR，避免复用旧实现。'
else
    git -C "$kimi_source" diff --quiet || fail 'Kimi 源码存在未审查的本地修改。'
    [[ ! -e $kimi_source/packages/app-client/test/sessionRoute.test.ts ]] || fail 'Kimi 测试补丁处于不完整状态。'
    for patch in kimi-code-2.7.3-fnos-web.patch kimi-code-2.7.3-fnos-web-tests.patch \
        kimi-code-fnos-instance.patch; do
        git -C "$kimi_source" apply -- "$project/patches/$patch" || fail "无法应用 fnOS Web 补丁 $patch。"
    done
    patched || fail 'fnOS Web 补丁未完整生效。'
    printf '%s\n' "$patch_fingerprint" > "$patch_marker"
fi
(
    set -e
    cd -- "$kimi_source"
    corepack pnpm@10.33.0 install --frozen-lockfile --ignore-scripts
    shopt -s nullglob
    executables=(node_modules/.pnpm/@esbuild+linux-x64@*/node_modules/@esbuild/linux-x64/bin/esbuild \
        node_modules/.pnpm/@tsrs+linux-x64-gnu@*/node_modules/@tsrs/linux-x64-gnu/tsrs)
    [[ ${#executables[@]} -ge 2 ]] || fail '上游 Linux 构建工具不完整。'
    chmod u+x -- "${executables[@]}"
    corepack pnpm@10.33.0 exec vitest run --config apps/desktop/vite.web.config.ts --reporter=agent \
        apps/desktop/src/renderer/api/config.test.ts
    (
        cd packages/app-client
        corepack pnpm@10.33.0 exec vitest run --config vitest.config.ts --reporter=agent \
            test/sessionRoute.test.ts
    )
    (
        cd packages/vite-preset
        corepack pnpm@10.33.0 exec vitest run --config vitest.config.ts --reporter=agent test/preset.test.ts
    )
    corepack pnpm@10.33.0 --filter kimi-code-app run typecheck
    corepack pnpm@10.33.0 lint
    KIMI_CODE_BASE_PATH=/app/kimicode/web/ corepack pnpm@10.33.0 --filter kimi-code-app run build:web
)
[[ -s $kimi_source/apps/desktop/web-dist/index.html && -s $kimi_source/apps/desktop/web-dist/boot.js ]] ||
    fail '适配的 Kimi Web 产物不完整。'
python3 - "$kimi_source/apps/desktop/web-dist/index.html" <<'PY'
import pathlib, sys
html = pathlib.Path(sys.argv[1]).read_text()
for asset in ('/app/kimicode/web/boot.js', '/app/kimicode/web/assets/', '/app/kimicode/web/favicon.ico'):
    if asset not in html:
        raise SystemExit(f'Kimi Web 入口缺少受控路径 {asset}')
PY

for size in 64 256; do
    install -D -m 0644 -- "$project/app/ui/images/icon_$size.png" "$stage/app/ui/images/icon_$size.png"
done
install -m 0644 -- "$project/app/ui/images/icon_64.png" "$stage/ICON.PNG"
install -m 0644 -- "$project/app/ui/images/icon_256.png" "$stage/ICON_256.PNG"
install -m 0644 -- "$project/app/manifest" "$stage/manifest"
install -m 0644 -- "$project/app/LICENSE.kimi-code" "$stage/LICENSE"
install -m 0644 -- "$project/app/ui/config" "$stage/app/ui/config"
for name in privilege resource; do
    install -D -m 0644 -- "$project/app/config/$name" "$stage/config/$name"
done
for name in install upgrade uninstall; do
    install -D -m 0644 -- "$project/wizard/$name" "$stage/wizard/$name"
done
for name in main install_init install_callback upgrade_init upgrade_callback uninstall_init \
    uninstall_callback config_init config_callback kimi-code-managed kimi-code-sandbox; do
    install -D -m 0755 -- "$project/cmd/$name" "$stage/cmd/$name"
done
install -m 0644 -- "$project/cmd/lifecycle" "$project/cmd/engine-store.py" "$project/cmd/runtime-environment.py" "$stage/cmd/"
install -m 0755 -- "$rust_binary" "$stage/cmd/kimicode-supervisor"
cp -a -- "$work/web/dist" "$stage/app/www"
cp -a -- "$kimi_source/apps/desktop/web-dist" "$stage/app/kimi-web"
find "$stage" -type d -exec chmod '=0755' -- {} +
find "$stage/app/www" "$stage/app/kimi-web" -type f -exec chmod 0644 -- {} +
"$script_dir/audit.sh" --stage "$stage"

if [[ -n ${FPK_SIGN:-} ]]; then
    [[ $FPK_SIGN == 1 && -f ${FPK_KEY:-} && -f ${FPK_CERT:-} ]] ||
        fail '签名构建必须设置 FPK_SIGN=1，并通过 FPK_KEY、FPK_CERT 指定匹配的开发密钥和证书。'
fi
signing_args=(--nosign)
if [[ -n ${FPK_SIGN:-} ]]; then
    signing_args=(--key "$FPK_KEY" --cert "$FPK_CERT")
fi
(
    cd -- "$work/package"
    fnpack build --directory "$stage" "${signing_args[@]}"
) || fail 'fnpack 打包失败。'
shopt -s nullglob
packages=("$work/package/"*.fpk "$stage/"*.fpk)
[[ ${#packages[@]} == 1 && -s ${packages[0]} ]] || fail 'fnpack 未生成唯一的有效 FPK。'
if [[ -n ${FPK_SIGN:-} ]]; then
    packages=("$work/package/kimicode.fpk")
    [[ ${#packages[@]} == 1 && -s ${packages[0]} ]] || fail '签名包未生成。'
else
    python3 "$script_dir/normalize-fpk.py" "${packages[0]}" "$work/package/normalized.fpk" || fail 'FPK 属主或目录权限归一化失败。'
    packages=("$work/package/normalized.fpk")
fi
"$script_dir/audit.sh" --supervisor-sha "$rust_sha" "${packages[0]}"

artifact_dir=${FPK_OUT:-$script_dir/out}
mkdir -p -- "$artifact_dir"
output="$artifact_dir/kimicode-${app_version}-x86.fpk"
mv -T -- "${packages[0]}" "$output"
install -m 0644 -- "$work/fnpack.json" "$output.fnpack.json"
sha256sum -- "$output"
