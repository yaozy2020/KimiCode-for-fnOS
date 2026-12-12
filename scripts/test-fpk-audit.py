"""Regression checks for FPK signing, archive ownership and preservation."""
import base64
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


audit = load('fpk_audit', ROOT / 'scripts/audit.py')
normalize = load('normalize_fpk', ROOT / 'scripts/normalize-fpk.py')


class SignatureTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory(dir=ROOT)
        cls.root = Path(cls.temporary.name)
        cls.key, cls.cert = cls.root / 'fixture.key', cls.root / 'fixture.crt'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes',
                        '-keyout', str(cls.key), '-out', str(cls.cert), '-days', '1',
                        '-subj', '/CN=Local audit fixture', '-addext', 'extendedKeyUsage=codeSigning'],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        cls.key.chmod(0o600)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def signed_files(self):
        # FNPACK-SIGNATURE-V1, as published in fnnas/appstore.driver.hwmon.it87
        # scripts/sign_fpk.py at c5abb9a93a015d336cd3dcceceb47a83cbd490b3.
        payload = {'manifest': b'appname=test\n', 'app.tgz': b'app archive', 'cmd/main': b'#!/bin/sh\nexit 0\n'}
        checksums = json.dumps({'version': 1, 'hash': 'sha256', 'files': [
            {'path': name, 'sha256': hashlib.sha256(data).hexdigest()} for name, data in sorted(payload.items())
        ]}, separators=(',', ':')).encode()
        der = subprocess.check_output(['openssl', 'x509', '-in', str(self.cert), '-outform', 'DER'])
        fingerprint = hashlib.sha256(der).hexdigest()
        message = f'FNPACK-SIGNATURE-V1\n{fingerprint}\n'.encode() + checksums
        signature = subprocess.check_output(['openssl', 'dgst', '-sha256', '-sign', str(self.key)], input=message)
        return {**payload, 'META-INF/checksums.json': checksums,
                'META-INF/developer.crt': self.cert.read_bytes(),
                'META-INF/signature.json': json.dumps({'version': 1, 'algorithm': 'RSA-SHA256',
                    'certificate_sha256': fingerprint, 'signature': base64.b64encode(signature).decode()}).encode()}

    def archive(self, files, owner=0):
        stream = io.BytesIO()
        with tarfile.open(fileobj=stream, mode='w:gz') as archive:
            for name, data in files.items():
                member = tarfile.TarInfo(name)
                member.size, member.mode = len(data), 0o644
                member.uid = owner
                archive.addfile(member, io.BytesIO(data))
        stream.seek(0)
        return tarfile.open(fileobj=stream, mode='r:gz')

    def verify(self, files):
        with self.archive(files) as archive, patch.dict(os.environ, {'FPK_CERT': str(self.cert)}):
            audit.verify_signature(archive, {member.name: member for member in archive.getmembers()})

    def test_valid_signature_and_exact_coverage(self):
        self.verify(self.signed_files())

    def test_valid_signature_without_build_certificate_environment(self):
        with self.archive(self.signed_files()) as archive, patch.dict(os.environ, clear=True):
            audit.verify_signature(archive, {member.name: member for member in archive.getmembers()})

    def test_rejects_payload_change_missing_coverage_and_extra_file(self):
        for change in ['payload', 'missing', 'extra']:
            files = self.signed_files()
            if change == 'payload':
                files['app.tgz'] = b'tampered'
            elif change == 'missing':
                del files['cmd/main']
            else:
                files['unexpected'] = b'not signed'
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.verify(files)

    def test_rejects_changed_checksums_even_if_payload_digest_matches(self):
        files = self.signed_files()
        files['app.tgz'] = b'tampered'
        metadata = json.loads(files['META-INF/checksums.json'])
        for item in metadata['files']:
            if item['path'] == 'app.tgz':
                item['sha256'] = hashlib.sha256(files['app.tgz']).hexdigest()
        files['META-INF/checksums.json'] = json.dumps(metadata).encode()
        with self.assertRaises(ValueError):
            self.verify(files)

    def test_rejects_signature_and_certificate_fingerprint_changes(self):
        for field, value in [('signature', base64.b64encode(b'bad').decode()),
                             ('certificate_sha256', '0' * 64), ('algorithm', 'SHA1')]:
            files = self.signed_files()
            metadata = json.loads(files['META-INF/signature.json'])
            metadata[field] = value
            files['META-INF/signature.json'] = json.dumps(metadata).encode()
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.verify(files)

    def test_only_unsigned_archives_require_normalized_root_ownership(self):
        with self.archive({'data': b'x'}, owner=1000) as archive:
            entries, _ = audit.tar_entries(archive, signed=True)
            self.assertEqual(entries[0][0], 'data')
        with self.archive({'data': b'x'}, owner=1000) as archive:
            with self.assertRaisesRegex(ValueError, '属主'):
                audit.tar_entries(archive)

    def test_normalizer_refuses_to_invalidate_signed_package(self):
        source, destination = self.root / 'signed.fpk', self.root / 'normalized.fpk'
        with tarfile.open(source, mode='w:gz') as archive:
            for name, data in self.signed_files().items():
                member = tarfile.TarInfo(name)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
        with self.assertRaisesRegex(ValueError, '签名'):
            normalize.normalize_fpk(source, destination)
        self.assertFalse(destination.exists())


class DesktopEntryTests(unittest.TestCase):
    def test_source_manifest_uses_kimicode_with_unchanged_display_name(self):
        manifest = audit.manifest_info((ROOT / 'app/manifest').read_bytes())
        self.assertEqual(manifest['appname'], 'kimicode')
        self.assertEqual(manifest['display_name'], 'Kimi Code')

    def test_store_listing_metadata_is_required(self):
        contents = (ROOT / 'app/manifest').read_text()
        manifest = audit.manifest_info(contents.encode())
        for field in ('desc', 'maintainer', 'maintainer_url', 'changelog'):
            self.assertTrue(manifest[field].strip())
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, field):
                incomplete = '\n'.join(line for line in contents.splitlines()
                                       if not line.startswith(field + ' '))
                audit.manifest_info(incomplete.encode())

    def test_audit_rejects_editable_admin_visibility(self):
        config = json.loads((ROOT / 'app/ui/config').read_bytes())
        for entry in config['.url'].values():
            entry['allUsers'] = False
            entry['control'] = {'accessPerm': 'editable'}
        with self.assertRaisesRegex(ValueError, '目录权限'):
            audit.check_desktop(json.dumps(config).encode())


class InstallPhaseTests(unittest.TestCase):
    def test_install_init_does_not_require_or_create_platform_paths(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            env = {'PATH': '/usr/bin:/bin', 'TRIM_APPNAME': 'kimicode',
                   'TRIM_UID': str(os.geteuid()), 'TRIM_PKGVAR': str(root / 'not-created-var'),
                   'TRIM_APPDEST': str(root / 'not-created-target'),
                   'TRIM_DATA_SHARE_PATHS': str(root / 'not-created-share')}
            result = subprocess.run([str(ROOT / 'cmd/install_init')], env=env,
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(list(root.iterdir()), [], 'install_init must leave platform paths untouched')

    def test_moved_private_data_is_not_silently_recreated(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            marker = root / '.kimicode-fnos-migrated'
            marker.write_text('')
            script = 'set -euo pipefail; source "$1"; data_root="$2"; private="$2/private"; cache="$2/cache"; prepare_data'
            result = subprocess.run(['bash', '-c', script, 'test', str(ROOT / 'cmd/lifecycle'), str(root)],
                                    env={'PATH': '/usr/bin:/bin'}, capture_output=True, text=True)
            self.assertEqual(result.returncode, 1)
            self.assertIn('私有数据曾迁出', result.stderr)
            self.assertEqual(list(root.iterdir()), [marker])

    def test_install_callback_still_rejects_absent_platform_data(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            result = subprocess.run([str(ROOT / 'cmd/install_callback')],
                                    env={'PATH': '/usr/bin:/bin', 'KIMICODE_TEST_ROOT': str(root)},
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 1)
            self.assertIn('找不到飞牛分配的数据目录', result.stderr)
            self.assertFalse((root / 'new').exists())


class SnapshotRetentionTests(unittest.TestCase):
    def test_upgrade_keeps_only_three_recent_generated_snapshots(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            private = root / 'private'
            snapshots = root / 'snapshots'
            private.mkdir(mode=0o700)
            snapshots.mkdir(mode=0o700)
            private.chmod(0o700)
            snapshots.chmod(0o700)
            (private / 'sentinel').write_text('preserve')
            for stamp in ['20200101T000000Z', '20200201T000000Z', '20200301T000000Z']:
                (snapshots / f'upgrade-{stamp}.fixtureA.tar.gz').write_bytes(b'old')
            (snapshots / 'README').write_text('not a generated snapshot')
            script = 'set -euo pipefail; source "$1"; data_root="$2"; private="$2/private"; snapshots="$2/snapshots"; snapshot_data'
            result = subprocess.run(['bash', '--noprofile', '--norc', '-c', script, 'test', str(ROOT / 'cmd/lifecycle'), str(root)],
                                    env={'PATH': '/usr/bin:/bin', 'HOME': str(root)}, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            archives = list(snapshots.glob('upgrade-*.tar.gz'))
            self.assertEqual(len(archives), 3)
            self.assertFalse((snapshots / 'upgrade-20200101T000000Z.fixtureA.tar.gz').exists())
            self.assertTrue((snapshots / 'upgrade-20200201T000000Z.fixtureA.tar.gz').exists())
            self.assertTrue((snapshots / 'upgrade-20200301T000000Z.fixtureA.tar.gz').exists())
            self.assertEqual((snapshots / 'README').read_text(), 'not a generated snapshot')

    def test_snapshot_cleanup_rejects_symlinks_without_touching_targets(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            private = root / 'private'
            snapshots = root / 'snapshots'
            private.mkdir()
            snapshots.mkdir()
            private.chmod(0o700)
            snapshots.chmod(0o700)
            (private / 'sentinel').write_text('preserve')
            outside = root / 'outside'
            outside.write_text('keep')
            (snapshots / 'upgrade-20200101T000000Z.fixtureA.tar.gz').symlink_to(outside)
            script = 'set -euo pipefail; source "$1"; data_root="$2"; private="$2/private"; snapshots="$2/snapshots"; snapshot_data'
            result = subprocess.run(['bash', '--noprofile', '--norc', '-c', script, 'test',
                                     str(ROOT / 'cmd/lifecycle'), str(root)],
                                    env={'PATH': '/usr/bin:/bin', 'HOME': str(root)},
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 1)
            self.assertIn('快照目录包含不安全的文件', result.stderr)
            self.assertEqual(outside.read_text(), 'keep')


class SharedDirectoryTests(unittest.TestCase):
    def test_uninstall_callback_succeeds_after_platform_removes_private_paths(self):
        result = subprocess.run([str(ROOT / 'cmd/uninstall_callback')],
                                env={'PATH': '/usr/bin:/bin', 'TRIM_PKGVAR': '/nonexistent/removed-fnos-var'},
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_shared_files_survive_uninstall_cleanup_and_platform_acl_mode(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory).resolve()
            share = root / 'share'
            share.mkdir(mode=0o770)
            share.chmod(0o770)
            (share / 'project.git').mkdir()
            (share / 'project.git/HEAD').write_text('keep project')
            (share / '.private').mkdir(mode=0o700)
            (share / '.private/history').write_text('keep legacy data')
            # Exercise the same function used by install/start, with platform
            # shared-directory permissions rather than private-home mode 0700.
            code = 'source "$1"; prepare_shared_root; "$2/uninstall_callback"'
            (root / 'new').mkdir()
            (root / 'target').mkdir()
            env = {**os.environ, 'KIMICODE_TEST_ROOT': str(root), 'TRIM_DATA_SHARE_PATHS': str(share),
                   'wizard_keep_data': 'remove'}
            env.pop('TRIM_UID', None)
            result = subprocess.run(['bash', '-c', 'set -euo pipefail; cmd_dir="$2"; ' + code,
                                     'test', str(ROOT / 'cmd/lifecycle'), str(ROOT / 'cmd')],
                                    env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((share / 'project.git/HEAD').read_text(), 'keep project')
            self.assertEqual((share / '.private/history').read_text(), 'keep legacy data')
            self.assertEqual(share.stat().st_mode & 0o777, 0o770)


if __name__ == '__main__':
    unittest.main()
