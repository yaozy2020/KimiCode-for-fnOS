"""Install the official stable Kimi engine in the package account's private directory."""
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
import tempfile
import urllib.request
from urllib.parse import urlsplit

OFFICIAL = 'https://code.kimi.com/kimi-code/'
OFFICIAL_HOSTS = {'code.kimi.com', 'cdn.kimi.com'}
MAX_DOWNLOAD = 160 * 1024 * 1024
MAX_MANIFEST = 128 * 1024
MAX_BINARY = 360 * 1024 * 1024
STABLE = re.compile(r'[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}')
OFFICIAL_ID = re.compile(r'(' + STABLE.pattern + r')-o1')
HEX = re.compile(r'[a-f0-9]{64}')
ARTIFACT = re.compile(r'[A-Za-z0-9][A-Za-z0-9._-]{0,128}')
WEB = re.compile(r'web/(?:index\.html|boot\.js|favicon\.ico|assets/[a-zA-Z0-9_.-]+\.(?:css|js|png|ttf|woff2?))')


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


def catalog(temp):
    # The version catalog is the official stable feed. Its integrity comes from
    # the official HTTPS origin, the exact per-version manifest digests and the
    # checksum plus version precheck of the downloaded binary.
    return [official_entry(temp)]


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
        if (target / 'engine.json').read_bytes() != (stage / 'engine.json').read_bytes():
            raise ValueError('release already installed with another identity')
    else:
        subprocess.run(['sync','-f',str(stage)],check=True)
        stage.rename(target)
        subprocess.run(['sync','-f',str(root)],check=True)
    return meta


def install_official(engine_id, root, temp):
    version = OFFICIAL_ID.fullmatch(engine_id).group(1)
    # Fail before any network transfer when the baseline web cannot be used.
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
        if operation == 'catalog':
            result = catalog(temp)
        elif operation == 'download' and len(args)==1 and OFFICIAL_ID.fullmatch(args[0]):
            result = install_official(args[0], root, temp)
        else:
            raise ValueError('unknown action')
        print(json.dumps(result))


if __name__ == '__main__':
    try:
        main()
    except Exception:
        sys.exit('engine operation failed')
