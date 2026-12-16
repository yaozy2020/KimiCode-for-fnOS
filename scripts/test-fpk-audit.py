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
layout = load('fpk_layout', ROOT / 'scripts/fpk_layout.py')
normalize = load('normalize_fpk', ROOT / 'scripts/normalize-fpk.py')


class FpkLayoutTests(unittest.TestCase):
    def test_packaged_paths_and_modes_are_derived_from_one_layout(self):
        self.assertTrue(layout.STAGE_FILES <= layout.SOURCE_FILES.keys() | layout.PARSER_FILES.keys() | {layout.SUPERVISOR,
            'app/www/index.html', 'app/kimi-web/index.html', 'app/kimi-web/boot.js', 'app/kimi-web/favicon.ico'})
        self.assertEqual(layout.OUTER_FILES | layout.APP_FILES, layout.STAGE_FILES | layout.APP_CONFIG_COPIES.keys() | {'app.tgz'})
        self.assertTrue(layout.EXECUTABLES <= layout.STAGE_FILES)
        self.assertTrue(all(layout.file_mode(name) == 0o755 for name in layout.EXECUTABLES))
        self.assertTrue(all(layout.file_mode(name) == 0o644 for name in layout.STAGE_FILES - layout.EXECUTABLES))

    def test_unregistered_fnos_inputs_fail_before_build(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            for folder in ('wizard', 'cmd', 'app/config'):
                (root / folder).mkdir(parents=True)
            (root / 'wizard/config').write_text('[]')
            with self.assertRaisesRegex(ValueError, 'wizard/config'):
                layout.check_source_layout(root)

    def test_registered_wizard_and_hook_paths_are_complete(self):
        for name in ('install', 'upgrade', 'uninstall'):
            self.assertIn(f'wizard/{name}', layout.INSTALL_FILES)
        for name in layout.HOOKS:
            self.assertIn(f'cmd/{name}', layout.INSTALL_FILES)
        self.assertEqual(set(layout.WIZARDS), {'install', 'upgrade', 'uninstall'})


class ParserTests(unittest.TestCase):
    def test_rejects_modified_parser_or_license(self):
        for name in ('cmd/acorn.cjs', 'cmd/acorn-LICENSE'):
            with self.subTest(name=name), self.assertRaises(ValueError):
                audit.check_contents({name}, lambda _: io.BytesIO(b'altered'), {})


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

    def test_capability_certificate_from_archive_bytes(self):
        files = self.signed_files()
        info = audit.certificate_info(files['META-INF/developer.crt'])
        self.assertEqual(info['sha256'], json.loads(files['META-INF/signature.json'])['certificate_sha256'])
        self.assertIn('Local audit fixture', info['subject'])
        self.assertEqual(info['subject'], info['issuer'])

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


class InstallWizardTests(unittest.TestCase):
    def test_install_and_upgrade_explain_required_runtimes(self):
        for name in ('wizard/install', 'wizard/upgrade'):
            steps = json.loads((ROOT / name).read_bytes())
            tips = '\n'.join(item['helpText'] for step in steps for item in step['items'])
            with self.subTest(name=name):
                self.assertIn('Node.js v24', tips)
                self.assertIn('24.16.0', tips)
                self.assertIn('Python 3.12', tips)

    def test_upgrade_needs_no_input_from_either_wizard(self):
        for name in ('wizard/install', 'wizard/upgrade'):
            with self.subTest(name=name):
                contents = (ROOT / name).read_bytes()
                audit.check_wizard(name, contents)
                items = [item for step in json.loads(contents) for item in step['items']]
                self.assertTrue(items)
                self.assertEqual([item['field'] for item in items if 'field' in item], [])
                self.assertTrue(all(item['type'] == 'tips' for item in items))

    def test_rejects_file_fields_even_on_install_and_without_required_rule(self):
        # fnOS 1.2.1300 rejected an APP upgrade with 10000 for an install-only file field.
        for name in ('wizard/install', 'wizard/upgrade'):
            for required in (True, False):
                steps = json.loads((ROOT / name).read_text())
                field = {'type': 'file', 'field': 'wizard_project_path', 'directory': True,
                         'rules': [{'required': required}]}
                steps.append({'items': [field]})
                with self.subTest(name=name, required=required), self.assertRaisesRegex(ValueError, '仅允许提示'):
                    audit.check_wizard(name, json.dumps(steps).encode())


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
    def upgrade(self, root, overrides='', expected=0):
        env = {'PATH': '/usr/bin:/bin', 'HOME': str(root), 'KIMICODE_TEST_ROOT': str(root)}
        result = subprocess.run(['bash', '--noprofile', '--norc', '-c', overrides + '\nsource "$1"',
                                 'upgrade-test', ROOT / 'cmd/upgrade_init'], env=env,
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, expected, result.stderr)
        return result.stderr

    def test_interruptions_only_remove_own_private_temporary_archives(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            private, snapshots = root / 'new/private', root / 'new/snapshots'
            private.mkdir(parents=True)
            private.chmod(0o700)
            marker = private / 'keep'
            marker.write_text('preserve')
            marker.chmod(0o600)
            snapshots.mkdir()
            snapshots.chmod(0o700)
            prefix = '.upgrade-20200101T000000Z.'
            (snapshots / (prefix + 'symlinkA')).symlink_to(marker)
            (snapshots / (prefix + 'hardlink')).hardlink_to(marker)
            (snapshots / (prefix + 'folder00')).mkdir()
            (snapshots / (prefix + 'filemode')).touch()
            (snapshots / (prefix + 'filemode')).chmod(0o644)
            (snapshots / (prefix + 'wrong-length')).touch(mode=0o600)
            (snapshots / 'README').touch(mode=0o600)
            keep = set(snapshots.iterdir())
            for _ in range(2):
                self.upgrade(root, 'tar() { kill -KILL "$$"; }', expected=-9)
                self.assertEqual(len(set(snapshots.iterdir()) - keep), 1)
            self.upgrade(root)
            archive, = snapshots.glob('upgrade-*.tar.gz')
            self.assertEqual(set(snapshots.iterdir()), keep | {archive})
            self.assertEqual(marker.read_text(), 'preserve')

    def test_snapshot_excludes_only_top_level_dated_migration_backup_directories(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            private = root / 'new/private'
            private.mkdir(parents=True)
            private.chmod(0o700)
            name = 'binding-migration-backup-20261216-162500'
            old = private / name
            old.mkdir()
            (old / 'original').write_bytes(b'keep in place')
            # A selected per-version home triggers a full migration archive.
            state = b'{"engine":"2.7.3-r1"}'
            (private / 'state.json').write_bytes(state)
            historical = ['kimi.pre-system-migration-20261216-162500', 'kimi.failed-system-migration-20261216-162500']
            for folder in historical:
                (private / folder).mkdir()
                (private / folder / 'keep').write_text('historical')
            active = [private / 'engine-homes/2.7.3-r1/sessions/old', private / 'kimi/sessions/current',
                      private / 'kimi' / historical[0] / 'same-name', private / (historical[1] + '-live') / 'keep',
                      private / 'binding-migration-backup-20261216-162501',
                      private / (name + '-current') / 'data', private / 'kimi' / name / 'data',
                      private / 'kimi/nested/private' / name / 'data']
            for path in active:
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_bytes(b'active')
            (private / 'binding-migration-backup-20261216-162502').symlink_to(old)
            # fnOS inherited ACLs may still allow reads after chmod(0). Model
            # EACCES if du tries to descend into the old backup, then use real tar.
            deny_backup = '''du() {
                local arg
                for arg in "$@"; do
                    if [[ $arg == --exclude=./private/binding-migration-backup-20261216-162500 ]]; then
                        command du "$@"; return
                    fi
                done
                printf 'du: cannot read directory: Permission denied\\n' >&2
                return 1
            }'''
            limit = 'df() { printf "Avail\\n  83886080\\n"; }'
            with (active[-1].parent / 'large').open('wb') as stream:
                stream.truncate(32 * 1024 * 1024)
            self.assertIn('空间不足', self.upgrade(root, limit, expected=1))
            (active[-1].parent / 'large').rename(old / 'large')
            self.upgrade(root, deny_backup + '\n' + limit)
            archive, = (root / 'new/snapshots').glob('upgrade-*.tar.gz')
            with tarfile.open(archive) as backup:
                self.assertNotIn('private/' + name, backup.getnames())
                self.assertEqual(backup.extractfile('private/state.json').read(), state)
                for folder in historical:
                    self.assertNotIn('private/' + folder, backup.getnames())
                    self.assertEqual((private / folder / 'keep').read_text(), 'historical')
                self.assertTrue(backup.getmember('private/binding-migration-backup-20261216-162502').issym())
                for path in active:
                    self.assertEqual(backup.extractfile(str(path.relative_to(root / 'new'))).read(), b'active')
            self.assertEqual((old / 'original').read_bytes(), b'keep in place')

    def test_low_space_or_failed_measurement_stops_before_tar_and_preserves_backups(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            private, snapshots = root / 'new/private', root / 'new/snapshots'
            private.mkdir(parents=True)
            private.chmod(0o700)
            snapshots.mkdir()
            snapshots.chmod(0o700)
            for i in range(3):
                (snapshots / f'upgrade-2020010{i+1}T000000Z.fixtureA.tar.gz').write_bytes(b'old')
            originals = set(snapshots.iterdir())
            tmp = snapshots / '.upgrade-20200101T000000Z.fixtureA'
            tmp.touch()
            tmp.chmod(0o600)
            marker = private / 'large'
            with marker.open('wb') as stream:
                stream.truncate(32 * 1024 * 1024)
            # A sparse file counts at its logical size even if it would compress well.
            limit = 'df() { printf "Avail\\n  83886080\\n"; }'
            for check in [limit, 'du() { return 1; }', 'df() { return 1; }', 'df() { printf invalid; }']:
                message = self.upgrade(root, 'tar() { touch "$HOME/started"; return 1; }\n' + check, expected=1)
                self.assertFalse((root / 'started').exists())
                self.assertEqual(set(snapshots.iterdir()), originals)
                self.assertTrue(all(p.read_bytes() == b'old' for p in originals))
                if check == limit:
                    self.assertIn('空间不足', message)
            for name in ['cache', 'tmp']:
                folder = private / 'kimi' / name
                folder.mkdir(parents=True)
                (folder / 'large').hardlink_to(marker)
            marker.unlink()
            self.upgrade(root, limit)
            self.assertEqual(len(list(snapshots.glob('upgrade-*.tar.gz'))), 3)

    def test_config_only_upgrade_skips_large_histories_and_retains_full_backup(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            data = root / 'new'
            private, snapshots = data / 'private', data / 'snapshots'
            private.mkdir(parents=True)
            private.chmod(0o700)
            snapshots.mkdir()
            snapshots.chmod(0o700)
            prior = snapshots / 'upgrade-20200101T000000Z.fixtureA.tar.gz'
            prior.write_bytes(b'last complete archive')
            manual = snapshots / 'manual-20200101T000000Z.fixtureA.tar.gz'
            manual.write_bytes(b'admin backup')
            selected = '2.10.1-o1-node'
            files = {'state.json': b'{"engine":"2.10.1-o1-node","startup":"manual"}',
                     'kimi/config.toml': b'[example]', 'kimi/credentials/test.json': b'{}'}
            for name, value in files.items():
                path = private / name
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_bytes(value)
            untouched = {}
            for name in ('kimi/sessions', 'kimi/server', 'kimi/files', 'engines/' + selected,
                         'engine-homes/2.7.3-r1', 'kimi.failed-system-migration-20261216-162500', 'other'):
                path = private / name / 'large'
                path.parent.mkdir(exist_ok=True, parents=True)
                with path.open('wb') as stream:
                    stream.truncate(2 * 1024**3)
                untouched[path] = path.stat()
            # Limit the test to 80 MiB of free space and forbid a whole-tree du.
            limit = '''df() { printf 'Avail\\n  83886080\\n'; }
            du() {
                local arg
                for arg in "$@"; do
                    case "$arg" in ./private|private|./private/kimi|private/kimi) return 1;; esac
                done
                command du "$@"
            }'''
            for _ in range(4):
                self.upgrade(root, limit)
            archives = list(snapshots.glob('upgrade-*.config.tar.gz'))
            self.assertEqual(len(archives), 2)
            self.assertEqual(prior.read_bytes(), b'last complete archive')
            self.assertEqual(manual.read_bytes(), b'admin backup')
            for archive in archives:
                self.assertEqual(archive.stat().st_mode & 0o777, 0o600)
                self.assertLess(archive.stat().st_size, 4096)
                with tarfile.open(archive) as backup:
                    self.assertEqual({member.name for member in backup if member.isfile()}, {'private/' + n for n in files})
                    for name, value in files.items():
                        self.assertEqual(backup.extractfile('private/' + name).read(), value)
            for path, before in untouched.items():
                self.assertEqual(path.stat().st_ino, before.st_ino)
                self.assertEqual(path.stat().st_size, before.st_size)
                self.assertEqual(path.stat().st_mtime_ns, before.st_mtime_ns)
            (private / 'engine-homes/2.7.3-r1').rename(private / 'engine-homes' / selected)
            self.assertIn('空间不足', self.upgrade(root, 'df() { printf "Avail\\n  83886080\\n"; }', expected=1))

    def test_config_snapshot_rejects_linked_sources_and_ignores_empty_install(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            private = root / 'new/private'
            private.mkdir(parents=True)
            private.chmod(0o700)
            (private / 'kimi').mkdir()
            self.upgrade(root)
            snapshots = root / 'new/snapshots'
            self.assertFalse(list(snapshots.iterdir()))
            outside = root / 'outside'
            outside.write_text('keep')
            for source in ('state.json', 'kimi/config.toml', 'kimi/credentials', 'engine-homes'):
                path = private / source
                path.symlink_to(outside)
                self.upgrade(root, expected=1)
                path.unlink()
            self.assertEqual(outside.read_text(), 'keep')
            self.assertFalse(list(snapshots.iterdir()))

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
