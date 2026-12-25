import argparse
import base64
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile


from fpk_layout import (
    APP_CONFIG_COPIES, APP_FILES, EXECUTABLES, OUTER_FILES, PARSER_FILES, ROOT,
    SHELL_PROGRAMS, SOURCE_FILES, STAGE_FILES, SUPERVISOR, check_source_layout, file_mode,
)

SCRIPTS = Path(__file__).resolve().parent
NATIVE = "cmd/kimi-code"
ARTIFACT = "https://code.kimi.com/kimi-code/binaries/2.10.1/kimi-code-linux-x64.zst"
WEB_ASSET = re.compile(r"app/www/assets/[A-Za-z0-9_-]+-[A-Za-z0-9_-]{8,}\.(?:js|css|png|gif|svg|webp|ico|woff2?)")
KIMI_WEB_ASSET = re.compile(r"app/kimi-web/(?:index\.html|boot\.js|favicon\.ico|assets/[A-Za-z0-9_.-]+\.(?:js|css|png|ttf|woff2?))")
SECRET_PATTERNS = [
    rb"-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----\s+[A-Za-z0-9+/]{32,}",
    rb"\b(?:gh[pousr]_[a-zA-Z0-9]{36,}|github_pat_[a-zA-Z0-9_]{30,}|xox[baprs]-[0-9A-Za-z-]{18,}|(?:AKIA|ASIA)[A-Z0-9]{16})\b",
    rb"\bsk-(?![a-z-]+\b)[A-Za-z0-9_-]{20,}\b",
    rb"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{12,}\b",
    rb"(?i:\bBearer)[ \t]+[A-Za-z0-9_-]{24,}\b",
    rb'''(?i:\b(?:api[_-]?key|access[_-]?token|refresh[_-]?token|device[_-]?code|client[_-]?secret|trim_api_token|token|password))["']?\s*[:=]\s*(?:["'][A-Za-z0-9._+/=-]{16,}["']|[A-Za-z0-9._+/=-]{20,}\b)''',
]
SECRETS = re.compile(b"|".join(SECRET_PATTERNS))
MAX_SIZE = 256 * 1024 * 1024


def require(condition, message):
    if not condition:
        raise ValueError(message)


def settings(contents):
    result = {}
    for line in contents.decode("utf-8").splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        key, separator, value = line.partition("=")
        key = key.strip()
        require(separator and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key) and key not in result,
                "设置包含无效或重复的字段")
        result[key] = value.strip()
    return result


def locked_artifact():
    lock = settings((SCRIPTS / "kimi-2.10.1.lock").read_bytes())
    require(lock.get("KIMI_VERSION") == "2.10.1" and lock.get("KIMI_PLATFORM") == "linux-x64"
            and lock.get("KIMI_ARTIFACT_URL") == ARTIFACT, "Kimi 官方制品地址、版本或平台不符")
    for key in ("KIMI_ARCHIVE_SHA256", "KIMI_BINARY_SHA256", "KIMI_LICENSE_SHA256"):
        require(re.fullmatch(r"[0-9a-f]{64}", lock.get(key, "")), f"缺少合法的官方校验字段 {key}")
    return lock


def manifest_info(contents):
    info = settings(contents)
    for key, expected in {
        "appname": "kimicode", "display_name": "Kimi Code", "source": "thirdparty",
        "maintainer": "KimiCode-for-fnOS",
        "maintainer_url": "https://github.com/yaozy2020/KimiCode-for-fnOS",
        "platform": "x86", "desktop_uidir": "ui", "micro_app": "true",
        "desktop_applaunchname": "kimicode.console", "checkport": "false", "ctl_stop": "true",
        "disable_authorization_path": "false", "os_min_version": "1.2.1200",
    }.items():
        require(info.get(key) == expected, f"manifest 的 {key} 不符合 FPK 入口契约")
    for key in ("desc", "changelog"):
        require(info.get(key, "").strip(), f"manifest 缺少上架字段 {key}")
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9]+)?", info.get("version", "")), "FPK 版本格式无效")
    return info


def scan_stream(stream, name, expected=None):
    sha = hashlib.sha256()
    overlap = b""
    while chunk := stream.read(1024 * 1024):
        sha.update(chunk)
        if name != NATIVE:
            buffer = overlap + chunk
            require(SECRETS.search(buffer) is None, f"发现疑似凭证或令牌，文件为 {name!r}")
            overlap = buffer[-8192:]
    if expected:
        require(sha.hexdigest() == expected, f"{name!r} SHA-256 不符")
    return sha.hexdigest()


def check_elf(stream, name, static=False):
    header = stream.read(64)
    require(len(header) == 64 and header[:7] == b"\x7fELF\x02\x01\x01"
            and int.from_bytes(header[18:20], "little") == 62, f"{name} 不是 Linux x86_64 ELF")
    if static:
        require(int.from_bytes(header[16:18], "little") == 3,
                f"{name} 必须是 static-pie（ELF 类型 DYN）；覆盖 rustc 自带 musl 链接会产出无法启动的二进制")
        phoff = struct.unpack_from("<Q", header, 32)[0]
        entry_size, count = struct.unpack_from("<HH", header, 54)
        require(0 < count <= 128 and 56 <= entry_size <= 128 and 64 <= phoff < MAX_SIZE,
                f"{name} ELF 程序头无效")
        stream.seek(phoff)
        for _ in range(count):
            program_header = stream.read(entry_size)
            require(len(program_header) == entry_size and int.from_bytes(program_header[:4], "little") != 3,
                    f"{name} 需要动态解释器或 ELF 程序头无效")


def check_desktop(contents):
    entries = json.loads(contents)[".url"]
    paths = {"kimicode.console": "/app/kimicode/", "kimicode.main": "/app/kimicode/web/"}
    require(entries.keys() == paths.keys(), "桌面入口清单不符")
    for name, path in paths.items():
        entry = entries[name]
        require(entry["url"] == path and entry["gatewayPrefix"] == "/app/kimicode"
                and entry["gatewaySocket"] == "app.sock" and entry["type"] == "iframe"
                and entry["allUsers"] is False and entry["icon"] == "images/icon_{0}.png"
                and entry["control"] == {"accessPerm": "readonly"}
                and entry.get("noDisplay", False) == (name == "kimicode.main"),
                f"桌面入口 {name} 的路径、网关、目录权限或显示规则不符")


def check_wizard(name, contents):
    steps = json.loads(contents)
    require(isinstance(steps, list) and steps and all(isinstance(step.get("items"), list) for step in steps),
            f"{name} 的向导格式无效")
    if name in ("wizard/install", "wizard/upgrade"):
        # The fnOS APP can validate install-only file fields during an upgrade.
        items = [item for step in steps for item in step["items"]]
        require(items and all(isinstance(item, dict) and item.get("type") == "tips"
                              and "field" not in item and item.get("helpText") for item in items),
                f"{name} 仅允许提示，项目目录请在安装后的管理页授权")
    if name == "wizard/uninstall":
        choices = [item for step in steps for item in step["items"] if item.get("field") == "wizard_keep_data"]
        require(len(choices) == 1 and choices[0]["initValue"] == "keep"
                and {option["value"] for option in choices[0]["options"]} == {"keep", "remove"},
                "卸载向导必须默认保留数据")


def check_sources():
    lock = locked_artifact()
    check_source_layout(ROOT)
    for name, relative in SOURCE_FILES.items():
        file = ROOT / relative
        require(file.is_file() and not file.is_symlink(), f"缺少源文件 {relative}")
        executable = bool(file.stat().st_mode & 0o111)
        require(executable == (name in EXECUTABLES), f"{relative} 的执行位不符")
        with file.open("rb") as stream:
            scan_stream(stream, name, lock["KIMI_LICENSE_SHA256"] if name == "LICENSE" else None)
        if name.startswith("wizard/"):
            check_wizard(name, file.read_bytes())
        if name in SHELL_PROGRAMS or name == 'cmd/lifecycle':
            subprocess.run(["bash", "-n", file], check=True)
    for script in ("build.sh", "audit.sh"):
        subprocess.run(["bash", "-n", SCRIPTS / script], check=True)
    source_manifest = manifest_info((ROOT / "app/manifest").read_bytes())
    require(source_manifest.get('install_dep_apps') == 'nodejs_v24>24.16.0:python312',
            '清单须声明飞牛 Node.js v24（24.16.0 及以上）和 Python 3.12 套件依赖')
    check_desktop((ROOT / "app/ui/config").read_bytes())
    require(json.loads((ROOT / "app/config/privilege").read_bytes()) == {"defaults": {"run-as": "package"}},
            "FPK 必须使用默认的低权限包账号")
    resource = json.loads((ROOT / "app/config/resource").read_bytes())
    require(resource.get("api-scope") == ["trim.file.sharedAccess", "trim.file.userAccess", "trim.file.userAcl"],
            "共享目录、用户文件授权与文件权限检查资源配置不符")
    require(resource.get("data-share") == {"shares": [{"name": "kimicode"}]},
            "应用文件共享目录必须与包标识一致")
    for size in (64, 256):
        icon = (ROOT / f"app/ui/images/icon_{size}.png").read_bytes()
        require(icon.startswith(b"\x89PNG\r\n\x1a\n") and struct.unpack_from("!II", icon, 16) == (size, size),
                f"桌面图标尺寸须为 {size}×{size}")
    return lock, source_manifest


def check_inventory(entries, required, web=False, signed=False):
    files, directories = set(), set()
    if signed:
        required = required | {"META-INF/checksums.json", "META-INF/developer.crt", "META-INF/signature.json"}
    for name, mode, directory, size in entries:
        require(name not in files and name not in directories, f"包内路径重复 {name!r}")
        require(not re.search(r"[\x00-\x1f\\]", name) and not name.startswith("/")
                and all(part not in ("", ".", "..") for part in name.split("/")), f"包内路径无效 {name!r}")
        require(name != NATIVE, "轻量 FPK 不得内置官方 cmd/kimi-code，引擎只随候选在 NAS 侧安装")
        if directory:
            require(mode == 0o755, f"目录 {name!r} 的权限须为 0755")
            directories.add(name)
            continue
        require(name in required or (web and (WEB_ASSET.fullmatch(name) or KIMI_WEB_ASSET.fullmatch(name))),
                f"包内出现白名单外文件 {name!r}")
        require(0 < size <= MAX_SIZE, f"包内文件尺寸无效 {name!r}")
        expected_mode = file_mode(name)
        require(mode == expected_mode, f"文件 {name!r} 的权限须为 {expected_mode:04o}")
        files.add(name)
    if signed:
        require({"META-INF/checksums.json", "META-INF/signature.json", "META-INF/developer.crt"} <= files,
                "签名 FPK 缺少校验、签名或开发者证书")
    require(required <= files, f"包内缺少文件 {sorted(required - files)}")
    expected_dirs = {parent.as_posix() for path in files for parent in PurePosixPath(path).parents if parent.parts}
    require(directories == expected_dirs, "包内存在白名单外目录或目录条目缺失")
    if web:
        require(any(name.startswith("app/www/assets/") and name.endswith(".js") for name in files),
                "缺少 Vite 编译后的管理页脚本")
    return files


def check_contents(files, open_file, lock, *, packed=False, supervisor_sha=None):
    for name in sorted(files):
        if name == "app.tgz" or (packed and name == "manifest"):
            continue
        expected = PARSER_FILES[name][1] if name in PARSER_FILES else None
        if name == SUPERVISOR and supervisor_sha is not None:
            expected = supervisor_sha
        source = SOURCE_FILES.get(name) or APP_CONFIG_COPIES.get(name)
        if source:
            expected = hashlib.sha256((ROOT / source).read_bytes()).hexdigest()
        with open_file(name) as stream:
            if name == SUPERVISOR:
                check_elf(stream, name, static=True)
                stream.seek(0)
            scan_stream(stream, name, expected)
        if name == "app/www/index.html":
            with open_file(name) as stream:
                html = stream.read()
            urls = re.findall(rb'''(?:src|href)=["'](/app/kimicode/assets/[^"']+)["']''', html)
            require(urls and all("app/www/" + url.decode().removeprefix("/app/kimicode/") in files for url in urls),
                    "管理页的 Vite 资源未使用网关子路径或资源缺失")
        if name == "app/kimi-web/index.html":
            with open_file(name) as stream:
                html = stream.read()
            require(b"/app/kimicode/web/boot.js" in html and b"/app/kimicode/web/favicon.ico" in html,
                    "Kimi Web 入口未使用受控子路径")
            urls = re.findall(rb'''(?:src|href)=["'](/app/kimicode/web/[^"']+)["']''', html)
            require(urls and all("app/kimi-web/" + url.decode().removeprefix("/app/kimicode/web/") in files for url in urls),
                    "Kimi Web 的编译资源缺失")


def audit_stage(stage, lock):
    entries = []
    for parent, directories, files in os.walk(stage, followlinks=False):
        for name in (*directories, *files):
            path = Path(parent) / name
            metadata = path.lstat()
            directory = stat.S_ISDIR(metadata.st_mode)
            require(directory or (stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1),
                    f"预打包文件不能是链接或特殊文件 {path.relative_to(stage)!s}")
            entries.append((path.relative_to(stage).as_posix(), stat.S_IMODE(metadata.st_mode), directory, metadata.st_size))
    files = check_inventory(entries, STAGE_FILES, web=True)
    check_contents(files, lambda name: (stage / name).open("rb"), lock)


def tar_entries(archive, prefix="", signed=False):
    entries, members = [], {}
    # 以包内是否存在 META-INF 判定签名包：fnpack 签名产物保留构建用户属主，
    # 未签名包才要求 root 数值属主（由 normalize-fpk 归一化保证）。
    signed = signed or any(name.startswith('META-INF/') for name in archive.getnames())
    total = 0
    for member in archive:
        # 未签名包必须 root 数值属主（由 normalize-fpk 归一化保证）。
        # 签名包保留构建用户属主：签名后不能再归一化，否则签名失效。
        if not signed:
            require(member.uid == 0 and member.gid == 0 and not member.uname and not member.gname,
                    f"包内条目必须使用 root 数值属主且不含宿主用户名 {member.name!r}")
        path = member.name
        if prefix and path.startswith("./"):
            path = path[2:]
        name = prefix.rstrip("/") if prefix and path == "." else prefix + path
        require(member.type in (tarfile.REGTYPE, tarfile.AREGTYPE, tarfile.DIRTYPE),
                f"包内包含链接或特殊文件 {name!r}")
        if member.isfile() and not member.name.endswith(('.png', '.ico', '.tgz', '.ttf', '.woff', '.woff2', 'kimicode-supervisor')):
            text = archive.extractfile(member).read()
            require(b'PRIVATE KEY-----' not in text, f"包内包含私钥 {name!r}")
            if b'-----BEGIN ' in text:
                certificate = subprocess.run(['openssl', 'x509', '-noout', '-subject', '-issuer', '-enddate'],
                                            input=text, capture_output=True)
                require(certificate.returncode == 0, f"包内非密钥凭证格式无效 {name!r}")
            if name.startswith('META-INF/') and name.endswith('.json'):
                require(isinstance(json.loads(text), (dict, list)), f"签名元数据格式无效 {name!r}")
            if name == 'META-INF/developer.crt':
                expected = os.environ.get('FPK_CERT')
                if expected:
                    # 仅构建时要求包内证书与输入一致；测试环境未提供时不强求。
                    require(hashlib.sha256(text).digest() == hashlib.sha256(Path(expected).read_bytes()).digest(),
                            "签名证书与本次构建输入不一致")
        total += member.size
        require(len(entries) < 2048 and total <= MAX_SIZE, "包内条目数或解压尺寸过大")
        entries.append((name, member.mode, member.isdir(), member.size))
        members[name] = member
    return entries, members


def verify_signature(archive, members):
    # Format reference: fnnas/appstore.driver.hwmon.it87/scripts/sign_fpk.py
    # c5abb9a93a015d336cd3dcceceb47a83cbd490b3 (FNPACK-SIGNATURE-V1).
    metadata = {'META-INF/checksums.json', 'META-INF/signature.json', 'META-INF/developer.crt'}
    require(metadata <= members.keys(), '签名 FPK 缺少元数据')
    cert = archive.extractfile(members['META-INF/developer.crt']).read()
    expected = os.environ.get('FPK_CERT')
    if expected:
        # 仅构建时要求包内证书与输入一致；测试环境未提供时只验证签名本身。
        require(cert == Path(expected).read_bytes(), '签名证书与本次构建输入不一致')
    checksums_bytes = archive.extractfile(members['META-INF/checksums.json']).read()
    checksums = json.loads(checksums_bytes)
    require(isinstance(checksums, dict) and checksums.get('version') == 1
            and checksums.get('hash') == 'sha256' and isinstance(checksums.get('files'), list),
            '签名摘要格式无效')
    covered = set()
    payload = {name for name, member in members.items() if member.isfile()} - metadata
    for entry in checksums['files']:
        require(isinstance(entry, dict), '签名文件摘要格式无效')
        name, digest = entry.get('path'), entry.get('sha256')
        require(isinstance(name, str) and name in payload and name not in covered
                and isinstance(digest, str) and re.fullmatch(r'[a-f0-9]{64}', digest),
                '签名文件清单包含未知、重复或无效条目')
        with archive.extractfile(members[name]) as stream:
            actual = hashlib.file_digest(stream, 'sha256').hexdigest()
        require(actual == digest, f'签名文件摘要不符 {name!r}')
        covered.add(name)
    require(covered == payload, '签名摘要未覆盖全部 FPK 内容')
    signature = json.loads(archive.extractfile(members['META-INF/signature.json']).read())
    require(isinstance(signature, dict) and signature.get('algorithm') == 'RSA-SHA256'
            and signature.get('version') == 1, '签名算法无效')
    der = subprocess.run(['openssl', 'x509', '-outform', 'DER'], input=cert, capture_output=True, check=True).stdout
    fingerprint = hashlib.sha256(der).hexdigest()
    require(signature.get('certificate_sha256') == fingerprint, '签名证书指纹不符')
    require(isinstance(signature.get('signature'), str), '签名值无效')
    raw = base64.b64decode(signature['signature'], validate=True)
    public = subprocess.run(['openssl', 'x509', '-pubkey', '-noout'], input=cert, capture_output=True, check=True).stdout
    with tempfile.TemporaryDirectory(prefix='.fpk-verify-', dir=SCRIPTS) as directory:
        folder = Path(directory)
        (folder / 'public.pem').write_bytes(public)
        (folder / 'signature').write_bytes(raw)
        message = f'FNPACK-SIGNATURE-V1\n{fingerprint}\n'.encode('ascii') + checksums_bytes
        verified = subprocess.run(['openssl', 'dgst', '-sha256', '-verify', str(folder / 'public.pem'),
                                   '-signature', str(folder / 'signature')], input=message, capture_output=True)
    require(verified.returncode == 0, 'FPK RSA-SHA256 签名验证失败')
    # This checks the configured certificate and local integrity. Platform
    # issuance, revocation and application ownership are still verified by fnOS.


def audit_fpk(path, lock, source_manifest, supervisor_sha):
    with tarfile.open(path, "r:*") as outer:
        entries, outer_members = tar_entries(outer)
        signed = any(name.startswith('META-INF/') for name in outer_members)
        require(os.environ.get('FPK_SIGN') != '1' or signed, '签名构建不得生成未签名 FPK')
        check_inventory(entries, OUTER_FILES, signed=signed)
        if signed:
            verify_signature(outer, outer_members)
        with outer.extractfile(outer_members["manifest"]) as stream:
            manifest = stream.read()
        require(SECRETS.search(manifest) is None, "FPK manifest 包含疑似凭证或令牌")
        info = manifest_info(manifest)
        require(all(info.get(key) == value for key, value in source_manifest.items()), "FPK manifest 与源码不一致")
        with outer.extractfile(outer_members["app.tgz"]) as stream:
            checksum = hashlib.md5(usedforsecurity=False)
            while chunk := stream.read(1024 * 1024):
                checksum.update(chunk)
            require(info.get("checksum") == checksum.hexdigest(), "app.tgz 与 fnOS 清单校验不符")
            stream.seek(0)
            with tarfile.open(fileobj=stream, mode="r:gz") as app:
                app_entries, app_members = tar_entries(app, prefix="app/", signed=signed)
                if "app" not in app_members:
                    app_entries.append(("app", 0o755, True, 0))
                app_files = check_inventory(app_entries, APP_FILES, web=True)
                check_contents(app_files, lambda name: app.extractfile(app_members[name]), lock)
        check_contents({name for name, member in outer_members.items() if member.isfile()},
                       lambda name: outer.extractfile(outer_members[name]), lock,
                       packed=True, supervisor_sha=supervisor_sha)


def certificate_info(cert):
    der = subprocess.run(['openssl', 'x509', '-outform', 'DER'], input=cert,
                         capture_output=True, check=True).stdout
    identity = subprocess.run(['openssl', 'x509', '-noout', '-subject', '-issuer'], input=cert,
                              capture_output=True, check=True).stdout.decode('utf-8').splitlines()
    return {'sha256': hashlib.sha256(der).hexdigest(), 'subject': identity[0].removeprefix('subject='),
            'issuer': identity[1].removeprefix('issuer=')}


def capability_report(path):
    lock, source_manifest = check_sources()
    audit_fpk(path, lock, source_manifest, supervisor_sha=None)
    with tarfile.open(path, 'r:*') as outer:
        members = {member.name: member for member in outer}
        manifest = manifest_info(outer.extractfile(members['manifest']).read())
        shared = json.loads(outer.extractfile(members['config/resource']).read())
        with outer.extractfile(members['app.tgz']) as stream:
            with tarfile.open(fileobj=stream, mode='r:gz') as app:
                app_members = {member.name: member for member in app}
                desktop = json.loads(app.extractfile(app_members['ui/config']).read())['.url']
                wizards = {}
                for name in ('install', 'upgrade', 'uninstall', 'config'):
                    member = members.get(f'wizard/{name}')
                    if member is None:
                        continue
                    steps = json.loads(outer.extractfile(member).read())
                    wizards[name] = [item['field'] for step in steps for item in step['items'] if item.get('field')]
                app_files = set(app_members)
                packaged = set(members)
                signed = 'META-INF/signature.json' in packaged
                certificate = None
                if signed:
                    certificate = certificate_info(outer.extractfile(members['META-INF/developer.crt']).read())
                return {
                    'artifact': {'file': path.name, 'bytes': path.stat().st_size,
                                 'sha256': hashlib.sha256(path.read_bytes()).hexdigest(), 'audit_passed': True},
                    'application': {key: manifest.get(key) for key in (
                        'appname', 'display_name', 'version', 'platform', 'os_min_version', 'install_dep_apps',
                        'os_max_version', 'desktop_uidir', 'ctl_stop', 'checkport', 'disable_authorization_path')},
                    'desktop_entries': [
                        {'id': key, 'title': value.get('title'), 'url': value.get('url'),
                         'gateway_prefix': value.get('gatewayPrefix'), 'gateway_socket': value.get('gatewaySocket'),
                         'all_users': value.get('allUsers'), 'hidden': value.get('noDisplay', False),
                         'access_permission': value.get('control', {}).get('accessPerm')}
                        for key, value in desktop.items()],
                    'permissions': {'api_scope': shared.get('api-scope'), 'data_shares': [
                        item.get('name') for item in shared.get('data-share', {}).get('shares', [])]},
                    'wizards': wizards,
                    'packaged_components': {
                        'management_page': 'www/index.html' in app_files,
                        'native_kimi_web': 'kimi-web/index.html' in app_files,
                        'fnos_project_picker_plugin': 'www/plugins/fnos/client.js' in app_files,
                        'workspace_sandbox_launcher': 'cmd/kimi-code-sandbox' in packaged,
                        'external_engine_installer': 'cmd/engine-store.py' in packaged,
                        'bundled_kimi_engine': NATIVE in packaged,
                        'lifecycle_hooks': [f'cmd/{name}' for name in ('main', 'install_init', 'install_callback',
                            'upgrade_init', 'upgrade_callback', 'uninstall_init', 'uninstall_callback',
                            'config_init', 'config_callback') if f'cmd/{name}' in packaged],
                    },
                    'signature': {'signed': signed, 'verification': 'passed' if signed else 'unsigned',
                                 'certificate': certificate},
                }


def main():
    parser = argparse.ArgumentParser(description="审计 fnOS FPK 并探索实际包声明与包含的能力")
    inputs = parser.add_mutually_exclusive_group()
    inputs.add_argument("--static", action="store_true", help="仅审计包源码，默认模式")
    inputs.add_argument("--stage", type=Path, help="审计 fnpack 的打包目录")
    inputs.add_argument("--capabilities", type=Path, metavar="FPK", help="完整审计 FPK 并输出其能力 JSON 报告")
    inputs.add_argument("fpk", type=Path, nargs="?", help="审计实际 FPK")
    parser.add_argument("--supervisor-sha", help="核对本次构建的 supervisor SHA-256")
    args = parser.parse_args()
    try:
        if args.capabilities:
            print(json.dumps(capability_report(args.capabilities), ensure_ascii=False, indent=2))
            return 0
        lock, manifest = check_sources()
        if args.stage:
            require(args.stage.is_dir() and not args.stage.is_symlink(), "打包目录无效")
            audit_stage(args.stage, lock)
        elif args.fpk:
            audit_fpk(args.fpk, lock, manifest, args.supervisor_sha)
        print("审计通过（" + ("FPK" if args.fpk else "打包目录" if args.stage else "包源码") + "）。")
    except (OSError, ValueError, KeyError, TypeError, AttributeError, struct.error, tarfile.TarError, subprocess.SubprocessError) as error:
        print(f"审计失败：{error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
