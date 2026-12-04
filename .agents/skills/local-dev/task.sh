#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf '%s\n' 'bash task.sh start "任务标题" "可观察的验收条件"' \
        'bash task.sh check <记录路径> <命令> [参数...]'
}

case ${1:-} in
    -h|--help) usage; exit 0 ;;
    start) [[ $# == 3 && -n $2 && -n $3 ]] || { usage >&2; exit 2; } ;;
    check) [[ $# -ge 3 ]] || { usage >&2; exit 2; } ;;
    *) usage >&2; exit 2 ;;
esac

root=$(git rev-parse --show-toplevel)
cd -- "$root"
records="$root/.local-dev"
if [[ $1 == start ]]; then
    umask 077
    mkdir -p -- "$records"
    if [[ ! -e $records/.gitignore ]]; then
        printf '*\n' > "$records/.gitignore"
    fi
    record=$(mktemp -- "$records/$(date +%Y%m%d-%H%M%S)-XXXXXX.md")
    head=$(git rev-parse --verify HEAD 2>/dev/null || printf '尚无提交')
    cat > "$record" <<EOF
# $2

## 验收条件

$3

开始时的 HEAD 为 $head。

## 场景证据

<!-- 写下入口、操作、修复前后实际结果。 -->

## 结论与待验

<!-- 核对验收条件、评审发现、影响与恢复，列出仍待验证的场景。 -->

## 检查记录
EOF
    printf '%s\n' "$record"
    exit 0
fi

record=$2
if [[ ! -f $record || -L $record || $record != *.md || ! $record -ef "$records/${record##*/}" ]]; then
    printf '请指定当前项目 .local-dev/ 下已有的 Markdown 记录。\n' >&2
    exit 2
fi
shift 2
status=0
( "$@" ) || status=$?
printf -v invocation '%q ' "$@"
printf '\n- %s · 退出码 %d · `%s`\n' "$(date '+%Y-%m-%d %H:%M:%S %z')" "$status" "${invocation% }" >> "$record"
exit "$status"
