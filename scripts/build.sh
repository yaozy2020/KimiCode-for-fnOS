#!/bin/bash
set -euo pipefail

script_dir=$(cd -P -- "${BASH_SOURCE[0]%/*}" && pwd)
project=$(dirname -- "$script_dir")
export PATH="/vol2/@appcenter/nodejs_v24/bin:$PATH"

fail() {
    printf '构建失败：%s\n' "$1" >&2
    exit 1
}

[[ ${FPK_SIGN:-0} != 1 ]] || fail '当前为统一网关候选模式，完成真机验收并移除候选开关后才能签名发布。'
[[ $(uname -m) == x86_64 && $(uname -s) == Linux ]] || fail 'Kimi Code 2.7.3 FPK 需要 Linux x86_64 构建环境。'
for command in bash python3 cargo npm node corepack git fnpack zstd sha256sum timeout; do
    command -v "$command" >/dev/null || fail "找不到构建命令 $command。"
done
"$script_dir/audit.sh" --static
while IFS='=' read -r name value; do
    case $name in
        KIMI_VERSION|KIMI_PLATFORM|KIMI_ARTIFACT_URL|KIMI_ARCHIVE_SHA256|KIMI_BINARY_SHA256)
            printf -v "$name" '%s' "$value" ;;
    esac
done < "$script_dir/kimi-2.7.3.lock"

umask 022
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-0}"
work=$(mktemp -d -- "$script_dir/.build.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
stage="$work/stage"
mkdir -p -- "$stage" "$work/web" "$work/package"

printf '获取 Kimi Code %s 官方 %s 制品 …\n' "$KIMI_VERSION" "$KIMI_PLATFORM"
if [[ -n ${KIMI_ARTIFACT_FILE:-} ]]; then
    [[ -f $KIMI_ARTIFACT_FILE && -r $KIMI_ARTIFACT_FILE ]] || fail '指定的 Kimi 官方制品文件不可读。'
    cp -- "$KIMI_ARTIFACT_FILE" "$work/kimi.zst"
else
    command -v curl >/dev/null || fail '下载 Kimi 官方制品需要 curl。'
    curl --disable --fail --silent --show-error --location --retry 2 --retry-all-errors \
        --max-time 120 --proto '=https' --proto-redir '=https' \
        --output "$work/kimi.zst" "$KIMI_ARTIFACT_URL" || fail '无法取得锁定版本的 Kimi 官方制品。'
fi
printf '%s  %s\n' "$KIMI_ARCHIVE_SHA256" "$work/kimi.zst" | sha256sum --check --status ||
    fail 'Kimi 官方压缩制品 SHA-256 不符。'
zstd -q -d -o "$work/kimi-code" -- "$work/kimi.zst" || fail '无法解压 Kimi 官方制品。'
printf '%s  %s\n' "$KIMI_BINARY_SHA256" "$work/kimi-code" | sha256sum --check --status ||
    fail 'Kimi 官方二进制 SHA-256 不符。'
mkdir -m 700 -- "$work/kimi-home"
chmod 0555 -- "$work/kimi-code"
version=$(env -i PATH=/usr/bin:/bin HOME="$work/kimi-home" KIMI_CODE_HOME="$work/kimi-home" \
    KIMI_CODE_NO_AUTO_UPDATE=1 timeout 10 "$work/kimi-code" --version) || fail 'Kimi 官方制品无法运行。'
[[ $version == "$KIMI_VERSION" ]] || fail 'Kimi 程序报告的版本与锁定版本不符。'

printf '%s\n' '构建 Rust supervisor …'
cp -- "$project/supervisor/"{Cargo.toml,Cargo.lock} "$work/"
cp -a -- "$project/supervisor/src" "$work/src"
CARGO_TARGET_DIR="$work/target" cargo build --manifest-path "$work/Cargo.toml" --locked --release \
    --target x86_64-unknown-linux-musl || fail 'supervisor 构建失败。'
rust_binary="$work/target/x86_64-unknown-linux-musl/release/kimicode-supervisor"
[[ -x $rust_binary ]] || fail 'supervisor 编译产物缺失。'
rust_sha=$(sha256sum -- "$rust_binary")
rust_sha=${rust_sha%% *}

printf '%s\n' '构建 Vue 管理页 …'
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

printf '%s\n' '构建 fnOS 子路径 Kimi Web …'
kimi_commit=a8f643ad2e7f197d6ec4409b7cdad8a544afad86
kimi_source=${KIMI_SOURCE_DIR:-$script_dir/out/kimi-code-src}
if [[ ! -d $kimi_source/.git ]]; then
    mkdir -p -- "${kimi_source%/*}"
    git clone --filter=blob:none --no-checkout https://github.com/MoonshotAI/kimi-code.git "$kimi_source" || fail '无法取得 Kimi 上游源码。'
    git -C "$kimi_source" checkout --detach "$kimi_commit" || fail '无法检出锁定的 Kimi 源码。'
fi
[[ $(git -C "$kimi_source" rev-parse HEAD) == "$kimi_commit" ]] || fail 'Kimi 源码工作区不是锁定提交。'
patches=("$project/patches/kimi-code-2.7.3-fnos-web.patch" "$project/patches/kimi-code-2.7.3-fnos-web-tests.patch")
if ! git -C "$kimi_source" apply --check --reverse "${patches[@]}" 2>/dev/null; then
    git -C "$kimi_source" diff --quiet || fail 'Kimi 源码存在未审查的本地修改。'
    [[ ! -e $kimi_source/packages/app-client/test/sessionRoute.test.ts ]] || fail 'Kimi 测试补丁处于不完整状态。'
    git -C "$kimi_source" apply "${patches[@]}" || fail '无法应用 fnOS Web 补丁。'
fi
(
    cd -- "$kimi_source"
    corepack pnpm@10.33.0 install --frozen-lockfile --ignore-scripts
    esbuild=node_modules/.pnpm/@esbuild+linux-x64@0.25.12/node_modules/@esbuild/linux-x64/bin/esbuild
    tsgolint=node_modules/.pnpm/@oxlint-tsgolint+linux-x64@7.0.2007/node_modules/@oxlint-tsgolint/linux-x64/tsgolint
    [[ ! -f $esbuild ]] || chmod u+x "$esbuild"
    [[ ! -f $tsgolint ]] || chmod u+x "$tsgolint"
    corepack pnpm@10.33.0 exec vitest run --reporter=agent \
        apps/desktop/src/renderer/api/config.test.ts packages/app-client/test/sessionRoute.test.ts \
        packages/vite-preset/test/preset.test.ts
    corepack pnpm@10.33.0 --filter kimi-code-app run typecheck
    corepack pnpm@10.33.0 lint
    KIMI_CODE_BASE_PATH=/app/kimicode/web/ corepack pnpm@10.33.0 --filter kimi-code-app run build:web
) || fail '适配的 Kimi Web 构建或校验失败。'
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
install -m 0644 -- "$project/cmd/lifecycle" "$stage/cmd/lifecycle"
install -m 0755 -- "$rust_binary" "$stage/cmd/kimicode-supervisor"
install -m 0755 -- "$work/kimi-code" "$stage/cmd/kimi-code"
cp -a -- "$work/web/dist" "$stage/app/www"
cp -a -- "$kimi_source/apps/desktop/web-dist" "$stage/app/kimi-web"
find "$stage" -type d -exec chmod '=0755' -- {} +
find "$stage/app/www" "$stage/app/kimi-web" -type f -exec chmod 0644 -- {} +
"$script_dir/audit.sh" --stage "$stage"

case ${FPK_SIGN:-0} in
    0) pack_args=(--nosign) ;;
    1) fail '当前为统一网关候选模式，完成真机验收并移除候选开关后才能签名发布。' ;;
    *) fail 'FPK_SIGN 须为 0（本地调试包）或 1（开发者证书签名）。' ;;
esac
(
    cd -- "$work/package"
    fnpack build --directory "$stage" "${pack_args[@]}"
) || fail 'fnpack 打包失败。'
shopt -s nullglob
packages=("$work/package/"*.fpk "$stage/"*.fpk)
[[ ${#packages[@]} == 1 && -s ${packages[0]} ]] || fail 'fnpack 未生成唯一的有效 FPK。'
python3 "$script_dir/normalize-fpk.py" "${packages[0]}" "$work/package/normalized.fpk" || fail 'FPK 属主或目录权限归一化失败。'
packages=("$work/package/normalized.fpk")
"$script_dir/audit.sh" --supervisor-sha "$rust_sha" "${packages[0]}"

app_version=$(awk -F= '$1 ~ /^version[[:blank:]]*$/ { gsub(/[[:blank:]]/, "", $2); print $2 }' "$project/app/manifest")
artifact_dir=${FPK_OUT:-$script_dir/out}
mkdir -p -- "$artifact_dir"
output="$artifact_dir/kimicode-${app_version}-x86.fpk"
mv -T -- "${packages[0]}" "$output"
sha256sum -- "$output"
