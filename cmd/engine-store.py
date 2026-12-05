"""Install the official stable Kimi engine in the package account's private directory."""
import base64
import ctypes
import ctypes.util
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from urllib.parse import urlsplit

OFFICIAL = 'https://code.kimi.com/kimi-code/'
OFFICIAL_HOSTS = {'code.kimi.com', 'cdn.kimi.com'}
MAX_DOWNLOAD = 160 * 1024 * 1024
MAX_MANIFEST = 128 * 1024
MAX_BINARY = 360 * 1024 * 1024
STABLE = re.compile(r'[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}')
OFFICIAL_ID = re.compile(r'(' + STABLE.pattern + r')-o1(?:-(node|native))?')
NPM_HOSTS = {'registry.npmjs.org'}
MIRROR_HOSTS = {'registry.npmmirror.com', 'cdn.npmmirror.com'}
HEX = re.compile(r'[a-f0-9]{64}')
ARTIFACT = re.compile(r'[A-Za-z0-9][A-Za-z0-9._-]{0,128}')
WEB = re.compile(r'web/(?:index\.html|boot\.js|favicon\.ico|assets/[a-zA-Z0-9_.-]+\.(?:css|js|png|ttf|woff2?))')
WORKTREE_MARKER = 'FNOS_WORKTREE_ADAPTATION'
WORKTREE_REPLACEMENTS = [
    ('''\t\tif (value.worktree !== void 0 && value.environment_id !== void 0) ctx.addIssue({
\t\t\tcode: "custom",
\t\t\tmessage: "worktree cannot be combined with environment_id",
\t\t\tpath: ["worktree"]
\t\t});''', '\t\t// FNOS_WORKTREE_ADAPTATION: the managed fnos environment supports worktrees.'),
    ('''\t\t\t\tworkDir,
\t\t\t\tenvironmentId: planned === void 0 ? body.environment_id : LOCAL_ENVIRONMENT_ID,
\t\t\t\tenvironmentCwd: body.environment_cwd,
\t\t\t\tmainAgentBinding,''', '''\t\t\t\tworkDir,
\t\t\t\tenvironmentId: body.environment_id,
\t\t\t\tenvironmentCwd: body.environment_cwd,
\t\t\t\tmainAgentBinding: planned === void 0 ? mainAgentBinding : void 0,'''),
    ('''\t\t\t\tconst currentEnvId = (await this.readMetaFromDisk(sessionId))?.environmentId ?? summary?.environmentId;
\t\t\t\tif (currentEnvId !== void 0 && currentEnvId !== "local") throw new Error2(ErrorCodes$1.REQUEST_INVALID, `Session "${sessionId}" runs in remote environment "${currentEnvId}" and cannot be moved to a local worktree`, { details: {
\t\t\t\t\tsessionId,
\t\t\t\t\tenvironmentId: currentEnvId
\t\t\t\t} });
\t\t\t\tconst nextEnv = sessionEnvironment(LOCAL_ENVIRONMENT_ID, opts.environmentCwd);
\t\t\t\tconst nextWorkDir = this.sessionWorkDir(opts.workDir, nextEnv);
\t\t\t\tawait this.requireReadableCwd({
\t\t\t\t\tenvironmentId: LOCAL_ENVIRONMENT_ID,
\t\t\t\t\tcwd: nextWorkDir
\t\t\t\t});''', '''\t\t\t\tconst currentEnvId = (await this.readMetaFromDisk(sessionId))?.environmentId ?? summary?.environmentId;
\t\t\t\tconst nextEnvironmentCwd = currentEnvId !== void 0 && currentEnvId !== "local" ? opts.environmentCwd ?? opts.workDir : opts.environmentCwd;
\t\t\t\tconst nextEnv = sessionEnvironment(currentEnvId ?? LOCAL_ENVIRONMENT_ID, nextEnvironmentCwd);
\t\t\t\tconst nextWorkDir = this.sessionWorkDir(opts.workDir, nextEnv);
\t\t\t\tawait this.requireReadableCwd({
\t\t\t\t\tenvironmentId: currentEnvId ?? LOCAL_ENVIRONMENT_ID,
\t\t\t\t\tcwd: nextWorkDir
\t\t\t\t});'''),
    ('oldMeta.environmentCwd === opts.environmentCwd', 'oldMeta.environmentCwd === nextEnvironmentCwd'),
    ('nextEnvironmentCwd: opts.environmentCwd', 'nextEnvironmentCwd'),
    ('''\t\t\t\t\tcwd: nextWorkDir,
\t\t\t\t\tenvironmentCwd: opts.environmentCwd''', '''\t\t\t\t\tcwd: nextWorkDir,
\t\t\t\t\tenvironmentCwd: nextEnvironmentCwd'''),
    ('''\t\t\t\t\t\tenvironmentId: oldMeta.environmentId,
\t\t\t\t\t\tenvironmentCwd: opts.environmentCwd''', '''\t\t\t\t\t\tenvironmentId: oldMeta.environmentId,
\t\t\t\t\t\tenvironmentCwd: nextEnvironmentCwd'''),
    ('ensureMainAgent: body.environment_id !== void 0 && body.environment_id !== "local",',
     'ensureMainAgent: planned === void 0 && body.environment_id !== void 0 && body.environment_id !== "local",'),
    ('''\t\thasPendingRequests() {
\t\t\tif (this.disposing) return false;
\t\t\treturn this.pendingSubmissions.length > 0 || this.pendingNotifications.length > 0 || this.pendingReminders.length > 0 || (this.loop?.state.inbox.normal.length ?? 0) > 0 || (this.loop?.state.inbox.notify.length ?? 0) > 0 || (this.loop?.state.inbox.remind.length ?? 0) > 0 || (this.loop?.state.completionPending ?? false) || (this.loop?.state.resetting ?? false) || this.loop !== void 0 && this.loop.state.status !== "idle";
\t\t}''', '''\t\tpendingDiagnostics() {
\t\t\treturn { submissions: this.pendingSubmissions.length, notifications: this.pendingNotifications.length, reminders: this.pendingReminders.length, normal: this.loop?.state.inbox.normal.length ?? 0, notify: this.loop?.state.inbox.notify.length ?? 0, remind: this.loop?.state.inbox.remind.length ?? 0, completionPending: this.loop?.state.completionPending ?? false, resetting: this.loop?.state.resetting ?? false, status: this.loop?.state.status };
\t\t}
\t\tpendingRemindersSnapshot() {
\t\t\treturn [...this.pendingReminders];
\t\t}
\t\thasPendingRequests() {
\t\t\tif (this.disposing) return false;
\t\t\treturn this.pendingSubmissions.length > 0 || this.pendingNotifications.length > 0 || this.pendingReminders.length > 0 || (this.loop?.state.inbox.normal.length ?? 0) > 0 || (this.loop?.state.inbox.notify.length ?? 0) > 0 || (this.loop?.state.inbox.remind.length ?? 0) > 0 || (this.loop?.state.completionPending ?? false) || (this.loop?.state.resetting ?? false) || this.loop !== void 0 && this.loop.state.status !== "idle";
\t\t}'''),
    ('''\t\t\t\tif (snapshot.state === "running" || snapshot.activeTurnId !== void 0 || snapshot.turn !== void 0 || snapshot.queue.length > 0 || snapshot.hasPendingRequests) throw new Error2(ErrorCodes$1.TURN_AGENT_BUSY, `Session "${sessionId}" cannot be moved while a turn or queued message is pending`, { details: {
\t\t\t\t\tsessionId,
\t\t\t\t\tagentId: agent.agentId
\t\t\t\t} });''', '''\t\t\t\tconst pending = agentHandle.accessor.get(IAgentLoopService).pendingDiagnostics();
\t\t\t\tconst onlyReminders = pending.reminders > 0 && pending.submissions === 0 && pending.notifications === 0 && pending.normal === 0 && pending.notify === 0 && pending.remind === 0 && !pending.completionPending && !pending.resetting && (pending.status === void 0 || pending.status === "idle");
\t\t\t\tif (snapshot.state === "running" || snapshot.activeTurnId !== void 0 || snapshot.turn !== void 0 || snapshot.queue.length > 0 || snapshot.hasPendingRequests && !onlyReminders) throw new Error2(ErrorCodes$1.TURN_AGENT_BUSY, `Session "${sessionId}" cannot be moved while a turn or queued message is pending`, { details: {
\t\t\t\t\tsessionId,
\t\t\t\t\tagentId: agent.agentId
\t\t\t\t} });'''),
    ('''\t\t\t\tthis.assertSessionIdleForMove(sessionId, oldHandle);''', '''\t\t\t\tconst pendingReminderAgents = [];
\t\t\t\tfor (const agent of oldHandle.accessor.get(IAgentLifecycleService).list()) {
\t\t\t\t\tconst handle = oldHandle.accessor.get(IAgentLifecycleService).handleOf(agent.agentId);
\t\t\t\t\tconst loop = handle?.accessor.get(IAgentLoopService);
\t\t\t\t\tif (loop?.pendingDiagnostics().reminders > 0) pendingReminderAgents.push({ agentId: agent.agentId, messages: loop.pendingRemindersSnapshot() });
\t\t\t\t}
\t\t\t\tthis.assertSessionIdleForMove(sessionId, oldHandle);'''),
    ('''\t\t\t\tawait this.trackWorktreeRelocation(oldWorkDir, nextWorkDir, relocated).catch(() => void 0);''', '''\t\t\t\tfor (const pending of pendingReminderAgents) relocated.accessor.get(IAgentLifecycleService).handleOf(pending.agentId)?.accessor.get(IAgentLoopService).remind(...pending.messages);
\t\t\t\tawait this.trackWorktreeRelocation(oldWorkDir, nextWorkDir, relocated).catch(() => void 0);'''),
    ('failedEnvironmentCwd: opts.environmentCwd', 'failedEnvironmentCwd: nextEnvironmentCwd'),
    ('await mainHandle.accessor.get(IAgentEnvironmentBindingService).rebindLocalWorkDir({',
     'await mainHandle.accessor.get(IAgentEnvironmentBindingService).rebindWorkDir(input.oldMeta.environmentId ?? LOCAL_ENVIRONMENT_ID, {'),
    ('if (subHandle !== void 0) await subHandle.accessor.get(IAgentEnvironmentBindingService).rebindLocalWorkDir({ cwd: input.nextEnvironmentCwd });',
     'if (subHandle !== void 0) await subHandle.accessor.get(IAgentEnvironmentBindingService).rebindWorkDir(input.oldMeta.environmentId ?? LOCAL_ENVIRONMENT_ID, { cwd: input.nextEnvironmentCwd });'),
    ('await this.appendColdAgentLocalBinding(input.sessionId, agentId, { cwd: input.nextEnvironmentCwd });',
     'await this.appendColdAgentLocalBinding(input.sessionId, agentId, { cwd: input.nextEnvironmentCwd }, input.oldMeta.environmentId ?? LOCAL_ENVIRONMENT_ID);'),
    ('''\t\t\t} : { cwd: oldMeta.environmentCwd });''',
     '''\t\t\t} : { cwd: oldMeta.environmentCwd }, oldMeta.environmentId ?? LOCAL_ENVIRONMENT_ID);'''),
    ('''\t\tasync rebindLocalWorkDir(input) {
\t\t\tconst next = {
\t\t\t\tenvironmentId: LOCAL_ENVIRONMENT_ID,
\t\t\t\tcwd: input.cwd
\t\t\t};
\t\t\tawait this.dispatcher.dispatch(new EnvironmentSetBinding({
\t\t\t\tagentId: this.scopeContext.agentId,
\t\t\t\tenvironmentId: LOCAL_ENVIRONMENT_ID,
\t\t\t\tcwd: input.cwd,
\t\t\t\toriginCwd: input.originCwd,
\t\t\t\tpendingBaseline: input.pendingBaseline
\t\t\t}));
\t\t\tthis.state.set(environmentBindingKey, next);
\t\t\tthis.applySessionWorkDir(next);
\t\t\tthis.changeEmitter.fire(next);
\t\t\treturn next;
\t\t}''', '''\t\tasync rebindWorkDir(environmentId, input) {
\t\t\tconst next = {
\t\t\t\tenvironmentId,
\t\t\t\tcwd: input.cwd
\t\t\t};
\t\t\tawait this.dispatcher.dispatch(new EnvironmentSetBinding({
\t\t\t\tagentId: this.scopeContext.agentId,
\t\t\t\tenvironmentId,
\t\t\t\tcwd: input.cwd,
\t\t\t\toriginCwd: input.originCwd,
\t\t\t\tpendingBaseline: input.pendingBaseline
\t\t\t}));
\t\t\tthis.state.set(environmentBindingKey, next);
\t\t\tthis.applySessionWorkDir(next);
\t\t\tthis.changeEmitter.fire(next);
\t\t\treturn next;
\t\t}
\t\tasync rebindLocalWorkDir(input) {
\t\t\treturn this.rebindWorkDir(LOCAL_ENVIRONMENT_ID, input);
\t\t}'''),
    ('async appendColdAgentLocalBinding(sessionId, agentId, binding) {',
     'async appendColdAgentLocalBinding(sessionId, agentId, binding, environmentId = LOCAL_ENVIRONMENT_ID) {'),
    ('''\t\t\t\tagentId,
\t\t\t\tenvironmentId: LOCAL_ENVIRONMENT_ID,
\t\t\t\t...binding.cwd === void 0''', '''\t\t\t\tagentId,
\t\t\t\tenvironmentId,
\t\t\t\t...binding.cwd === void 0'''),
]


def apply_worktree_patch(source):
    if WORKTREE_MARKER in source:
        return source
    for old, new in WORKTREE_REPLACEMENTS:
        if source.count(old) != 1:
            raise ValueError('worktree adaptation anchor is missing or ambiguous')
        source = source.replace(old, new, 1)
    return source


def validate_download_url(url, hosts):
    parts = urlsplit(url)
    if (
        parts.scheme != 'https'
        or parts.username is not None
        or parts.password is not None
        or parts.hostname is None
        or parts.hostname not in hosts
    ):
        raise ValueError('download source is not allowed')


class DownloadRedirectHandler(urllib.request.HTTPRedirectHandler):
    def __init__(self, hosts):
        super().__init__()
        self.hosts = hosts

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        validate_download_url(newurl, self.hosts)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def download(url, output, limit, hosts):
    validate_download_url(url, hosts)
    opener = urllib.request.build_opener(DownloadRedirectHandler(hosts))
    with opener.open(url, timeout=30) as response, output.open('wb') as dest:
        validate_download_url(response.geturl(), hosts)
        while chunk := response.read(1024 * 1024):
            if dest.tell() + len(chunk) > limit:
                raise ValueError('size limit')
            dest.write(chunk)


def load_zstd():
    for name in ('libzstd.so.1', 'libzstd.so'):
        try:
            return ctypes.CDLL(name)
        except OSError:
            pass
    library = ctypes.util.find_library('zstd')
    if library:
        try:
            return ctypes.CDLL(library)
        except OSError:
            pass
    raise ValueError('official engine downloads need the system libzstd')


class InBuffer(ctypes.Structure):
    _fields_ = [('src', ctypes.c_void_p), ('size', ctypes.c_size_t), ('pos', ctypes.c_size_t)]


class OutBuffer(ctypes.Structure):
    _fields_ = [('dst', ctypes.c_void_p), ('size', ctypes.c_size_t), ('pos', ctypes.c_size_t)]


def expand_zstd(source, dest, limit):
    lib = load_zstd()
    lib.ZSTD_createDCtx.restype = ctypes.c_void_p
    lib.ZSTD_freeDCtx.argtypes = [ctypes.c_void_p]
    lib.ZSTD_decompressStream.argtypes = [ctypes.c_void_p, ctypes.POINTER(OutBuffer), ctypes.POINTER(InBuffer)]
    lib.ZSTD_decompressStream.restype = ctypes.c_size_t
    lib.ZSTD_isError.argtypes = [ctypes.c_size_t]
    lib.ZSTD_isError.restype = ctypes.c_uint
    context = lib.ZSTD_createDCtx()
    if not context:
        raise ValueError('libzstd context allocation failed')
    input_buffer = ctypes.create_string_buffer(1024 * 1024)
    output_buffer = ctypes.create_string_buffer(1024 * 1024)
    total = 0
    try:
        with source.open('rb') as reader, dest.open('xb') as writer:
            incoming = InBuffer(None, 0, 0)
            end = False
            frame_done = False
            while True:
                if not end:
                    data = reader.read(len(input_buffer))
                    if data:
                        # A finished frame followed by more bytes starts the
                        # next frame of a concatenated stream.
                        frame_done = False
                        input_buffer[: len(data)] = data
                        incoming = InBuffer(ctypes.cast(input_buffer, ctypes.c_void_p), len(data), 0)
                    else:
                        end = True
                        incoming = InBuffer(None, 0, 0)
                while incoming.pos < incoming.size or end:
                    out = OutBuffer(ctypes.cast(output_buffer, ctypes.c_void_p), len(output_buffer), 0)
                    result = lib.ZSTD_decompressStream(context, ctypes.byref(out), ctypes.byref(incoming))
                    if lib.ZSTD_isError(result):
                        raise ValueError('official artifact is not valid zstd')
                    if out.pos:
                        total += out.pos
                        if total > limit:
                            raise ValueError('official artifact exceeds the size limit')
                        writer.write(memoryview(output_buffer)[: out.pos])
                    if result == 0:
                        frame_done = True
                    if end:
                        if frame_done:
                            return total
                        if out.pos == 0:
                            raise ValueError('official artifact is truncated')
    finally:
        lib.ZSTD_freeDCtx(context)


def catalog(temp, runtime=None):
    if runtime not in (None, 'node', 'native'):
        raise ValueError('unknown runtime')
    entry = official_entry(temp)
    if runtime:
        entry = dict(entry, id=entry['id'] + '-' + runtime, runtime=runtime)
    return [entry]


def official_entry(temp):
    source = temp / 'latest'
    download(OFFICIAL + 'latest.json', source, 64 * 1024, OFFICIAL_HOSTS)
    meta = json.loads(source.read_text())
    if not isinstance(meta, dict) or meta.get('schemaVersion') != 1:
        raise ValueError('unsupported official feed schema')
    version = meta.get('version')
    if not isinstance(version, str) or not STABLE.fullmatch(version):
        raise ValueError('invalid official stable version')
    return {
        'id': version + '-o1',
        'version': version,
        'device_login': False,
        'source': 'official',
    }


def sha256_file(path):
    digest = hashlib.sha256()
    with path.open('rb') as file:
        while chunk := file.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def node_program():
    candidates = []
    if shutil.which('node'):
        candidates.append(Path(shutil.which('node')))
    candidates.extend(Path('/').glob('vol*/@appcenter/nodejs_v24/bin/node'))
    for candidate in candidates:
        try:
            program = candidate.resolve(strict=True)
            if not program.is_file():
                continue
            version = subprocess.check_output([program, '--version'], timeout=10).decode().strip()
            numeric = tuple(int(part) for part in version.removeprefix('v').split('.'))
            if numeric >= (24, 16, 0):
                return program
        except (OSError, ValueError, subprocess.SubprocessError):
            continue
    raise ValueError('Kimi 2.9 needs Node.js 24.16 or newer')


def run_version(binary, temp):
    with tempfile.TemporaryDirectory(dir=temp) as home:
        return subprocess.check_output([binary, '--version'], env={'PATH':'/usr/bin:/bin','HOME':home,'KIMI_CODE_HOME':home,'KIMI_CODE_NO_AUTO_UPDATE':'1'}, timeout=10).decode().strip()


def baseline_root():
    root = os.environ.get('KIMICODE_BASELINE_WEB')
    if not root or len(root) > 4096:
        raise ValueError('baseline web is not configured for official engines')
    source = Path(root)
    try:
        info = source.stat(follow_symlinks=False)
    except OSError as error:
        raise ValueError('baseline web is not available') from error
    if not stat.S_ISDIR(info.st_mode):
        raise ValueError('baseline web is not a directory')
    return source


def copy_baseline_web(stage):
    source = baseline_root()
    names = set()
    total = 0
    for parent, directories, files in os.walk(source):
        here = Path(parent)
        for name in directories:
            if (here / name).is_symlink():
                raise ValueError('baseline web contains symlinks')
        directories[:] = sorted(directories)
        for name in sorted(files):
            path = here / name
            if path.is_symlink() or not path.is_file():
                raise ValueError('baseline web contains non-regular files')
            member = 'web/' + path.relative_to(source).as_posix()
            if not WEB.fullmatch(member):
                raise ValueError('unexpected baseline web file')
            size = path.stat().st_size
            if size < 1 or total + size > MAX_BINARY:
                raise ValueError('invalid baseline web size')
            names.add(member)
            if len(names) > 1000:
                raise ValueError('baseline web has too many files')
            dest = stage / member
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, dest)
            dest.chmod(0o400)
            total += size
    if not {'web/index.html', 'web/boot.js'} <= names:
        raise ValueError('incomplete baseline web')


def publish(stage, root, meta):
    target = root / meta['id']
    if target.exists():
        installed = json.loads((target / 'engine.json').read_text())
        # Transport is provenance, not engine identity. Never rewrite an
        # existing install's origin when the same verified package is fetched
        # through another source.
        identity = {key: value for key, value in meta.items() if key != 'download_source'}
        previous = {key: value for key, value in installed.items() if key != 'download_source'}
        if previous != identity:
            raise ValueError('release already installed with another identity')
        return installed
    else:
        subprocess.run(['sync','-f',str(stage)],check=True)
        stage.rename(target)
        subprocess.run(['sync','-f',str(root)],check=True)
    return meta


def extract_package(archive, stage):
    members = archive.getmembers()
    total = 0
    if len(members) > 2000:
        raise ValueError('too many files in official npm package')
    for member in members:
        path = Path(member.name)
        if (
            path.is_absolute()
            or not member.name.startswith('package/')
            or '..' in path.parts
            or member.issym()
            or member.islnk()
            or member.isdev()
            or member.mode & 0o7000
        ):
            raise ValueError('unsafe member in official npm package')
        if member.isfile():
            total += member.size
            if total > MAX_BINARY:
                raise ValueError('official npm package is too large after extraction')
    archive.extractall(stage)


def install_native(engine_id, root, temp):
    version = OFFICIAL_ID.fullmatch(engine_id).group(1)
    baseline_root()
    manifest_path = temp / 'manifest'
    download(OFFICIAL + 'binaries/' + version + '/manifest.json', manifest_path, MAX_MANIFEST, OFFICIAL_HOSTS)
    manifest = json.loads(manifest_path.read_text())
    if not isinstance(manifest, dict) or manifest.get('version') != version:
        raise ValueError('unexpected official manifest')
    platforms = manifest.get('platforms')
    platform = platforms.get('linux-x64') if isinstance(platforms, dict) else None
    if not isinstance(platform, dict):
        raise ValueError('official manifest has no linux-x64 build')
    checksum = platform.get('checksum')
    compressed = platform.get('zstd')
    if not isinstance(compressed, dict) or not isinstance(checksum, str) or not HEX.fullmatch(checksum):
        raise ValueError('invalid official artifact digest')
    artifact = platform.get('filename')
    compressed_file = compressed.get('file')
    compressed_digest = compressed.get('sha256')
    if (
        not isinstance(artifact, str)
        or not ARTIFACT.fullmatch(artifact)
        or not isinstance(compressed_file, str)
        or not ARTIFACT.fullmatch(compressed_file)
        or not isinstance(compressed_digest, str)
        or not HEX.fullmatch(compressed_digest)
    ):
        raise ValueError('invalid official artifact identity')
    payload = temp / 'binary.zst'
    download(OFFICIAL + 'binaries/' + version + '/' + compressed_file, payload, MAX_DOWNLOAD, OFFICIAL_HOSTS)
    if sha256_file(payload) != compressed_digest:
        raise ValueError('compressed official artifact digest mismatch')
    stage = temp / 'engine'
    stage.mkdir(mode=0o700)
    binary = stage / 'kimi'
    expand_zstd(payload, binary, MAX_BINARY)
    binary.chmod(0o500)
    if sha256_file(binary) != checksum:
        raise ValueError('official binary checksum mismatch')
    if run_version(binary, temp) != version:
        raise ValueError('official binary version mismatch')
    copy_baseline_web(stage)
    meta = {
        'abi': 1,
        'binary_sha256': checksum,
        'device_login': False,
        'id': engine_id,
        'platform': 'linux-x64',
        'runtime': 'native',
        'download_source': 'official',
        'source': 'official',
        'version': version,
    }
    (stage / 'engine.json').write_text(json.dumps(meta, sort_keys=True))
    return publish(stage, root, meta)


def install_official(engine_id, root, temp, source=None):
    match = OFFICIAL_ID.fullmatch(engine_id)
    if not match:
        raise ValueError('invalid official engine identity')
    version, runtime = match.groups()
    allowed = {'node': (None, 'npmjs', 'npmmirror'), 'native': (None, 'official'), None: (None,)}
    if source not in allowed[runtime]:
        raise ValueError('download source does not match runtime')
    if runtime == 'native':
        return install_native(engine_id, root, temp)
    baseline_root()
    try:
        node = node_program()
    except ValueError:
        if runtime is not None:
            raise
        return install_native(engine_id, root, temp)
    source = source or 'npmjs'
    hosts = NPM_HOSTS
    metadata_path = temp / 'package.json'
    download(f'https://registry.npmjs.org/@moonshot-ai/kimi-code/{version}', metadata_path, 16 * 1024 * 1024, hosts)
    metadata = json.loads(metadata_path.read_text())
    dist = metadata.get('dist') if isinstance(metadata, dict) else None
    integrity = dist.get('integrity') if isinstance(dist, dict) else None
    tarball = dist.get('tarball') if isinstance(dist, dict) else None
    if metadata.get('version') != version or not isinstance(integrity, str) or not isinstance(tarball, str):
        raise ValueError('invalid official npm package metadata')
    algorithm, separator, encoded = integrity.partition('-')
    if algorithm != 'sha512' or not separator:
        raise ValueError('unsupported official npm package integrity')
    expected = base64.b64decode(encoded, validate=True)
    if len(expected) != 64:
        raise ValueError('invalid official npm package digest')
    # Even with a mirror selected, official metadata remains the trust root.
    validate_download_url(tarball, NPM_HOSTS)
    if source == 'npmmirror':
        tarball = f'https://registry.npmmirror.com/@moonshot-ai/kimi-code/-/kimi-code-{version}.tgz'
        hosts = MIRROR_HOSTS
    payload = temp / 'kimi-code.tgz'
    download(tarball, payload, MAX_DOWNLOAD, hosts)
    if hashlib.sha512(payload.read_bytes()).digest() != expected:
        raise ValueError('official npm package integrity mismatch')
    stage = temp / 'engine'
    stage.mkdir(mode=0o700)
    with tarfile.open(payload, 'r:gz') as archive:
        extract_package(archive, stage)
    main = stage / 'package' / 'dist' / 'main.mjs'
    main.write_text(apply_worktree_patch(main.read_text()))
    binary = stage / 'kimi'
    binary.write_text(f'''#!/bin/sh
exec "{node}" "$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)/package/dist/main.mjs" "$@"
''')
    binary.chmod(0o500)
    if run_version(binary, temp) != version:
        raise ValueError('official npm package version mismatch')
    copy_baseline_web(stage)
    meta = {
        'abi': 1,
        'adaptation': 'fnos-worktree-v1',
        'binary_sha256': sha256_file(main),
        'device_login': False,
        'id': engine_id,
        'package_integrity': integrity,
        'platform': 'linux-x64',
        'runtime': 'node',
        'download_source': source,
        'source': 'official',
        'version': version,
    }
    (stage / 'engine.json').write_text(json.dumps(meta, sort_keys=True))
    return publish(stage, root, meta)


def main():
    operation, root, *args = sys.argv[1:]
    root = Path(root)
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir=root) as temporary:
        temp = Path(temporary)
        if operation == 'catalog' and len(args) <= 1:
            result = catalog(temp, args[0] if args else None)
        elif operation == 'download' and 1 <= len(args) <= 2:
            result = install_official(args[0], root, temp, args[1] if len(args) == 2 else None)
        else:
            raise ValueError('unknown action')
        print(json.dumps(result))


if __name__ == '__main__':
    try:
        main()
    except Exception:
        sys.exit('engine operation failed')
