import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().with_name("check-upstream.py")
SPEC = importlib.util.spec_from_file_location("check_upstream", SCRIPT)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class UpstreamCheckTests(unittest.TestCase):
    def test_semver_update(self):
        report = MODULE.evaluate("Kimi Code", "2.7.3", "2.8.1", "https://example.com/feed")
        self.assertTrue(report["update_available"])
        self.assertEqual(report["status"], "update_available")

    def test_post_release_update(self):
        report = MODULE.evaluate("QwenPaw", "2.3.0", "2.3.0.post1", "https://example.com/feed")
        self.assertTrue(report["update_available"])

    def test_current_and_newer_local_versions_are_not_updates(self):
        for current, latest in (("2.3.0.post1", "2.3.0.post1"), ("2.4.0", "2.3.0.post1")):
            with self.subTest(current=current, latest=latest):
                self.assertFalse(MODULE.evaluate("QwenPaw", current, latest, "https://example.com/feed")["update_available"])

    def test_kimi_installer_format_and_schema(self):
        self.assertEqual(MODULE.kimi_version({'schemaVersion': 1, 'version': '2.10.1'}), '2.10.1')
        for value in ['2.10.0.post1', '2.10.0-rc.1', '2.9.999999', '2.9.0\n', 10]:
            with self.subTest(value=value), self.assertRaises(ValueError):
                MODULE.kimi_version({'schemaVersion': 1, 'version': value})
        for schema in (None, 2, True, '1'):
            with self.subTest(schema=schema), self.assertRaises(ValueError):
                MODULE.kimi_version({'schemaVersion': schema, 'version': '2.10.1'})

    def test_nested_feed_field(self):
        data = {"info": {"version": "2.3.0.post1"}}
        self.assertEqual(MODULE.feed_version(data, "info.version"), "2.3.0.post1")

    def test_prerelease_is_not_a_stable_input(self):
        with self.assertRaisesRegex(ValueError, "stable"):
            MODULE.version_key("2.4.0-rc.1")

    def test_current_lock_field(self):
        path = Path(self.enterContext(tempfile.TemporaryDirectory())) / "lock"
        path.write_text("# comment\nKIMI_VERSION=2.7.3\n", encoding="utf-8")
        self.assertEqual(MODULE.current_version(path, "KIMI_VERSION"), "2.7.3")


COMPAT_SPEC = importlib.util.spec_from_file_location('compatibility', SCRIPT.with_name('test-engine-compatibility.py'))
COMPAT = importlib.util.module_from_spec(COMPAT_SPEC)
COMPAT_SPEC.loader.exec_module(COMPAT)


class CompatibilityReportTests(unittest.TestCase):
    def test_installer_and_precheck_failures(self):
        for label in ('metadata_network', 'network_error', 'integrity_mismatch', 'disk_full', 'node_missing'):
            with self.subTest(label=label), self.assertRaises(RuntimeError):
                COMPAT.classify_error(COMPAT.DOWNLOAD, 503, f'[{label}]'.encode())
        with self.assertRaisesRegex(COMPAT.Incompatible, 'npm-binding'):
            COMPAT.classify_error(COMPAT.DOWNLOAD, 503, b'[adaptation_unsupported]')
        with self.assertRaisesRegex(COMPAT.Incompatible, 'session-precheck'):
            COMPAT.classify_error(COMPAT.SELECT, 503, '目标版本未通过 fnos 会话'.encode())
        with self.assertRaises(RuntimeError):
            COMPAT.classify_error(COMPAT.SELECT, 503, '工作区需要重新授权'.encode())

    def test_repetition_compares_endpoint_and_status_without_session_ids(self):
        for suffix, status, reason in [('sessions/one', 404, 'api-session-detail-404'),
                                       ('sessions/two/profile', 405, 'api-profile-405')]:
            with self.assertRaisesRegex(COMPAT.Incompatible, '^' + reason + '$'):
                COMPAT.classify_error('/web/instance/test/api/v1/' + suffix, status, b'')

    def test_compatible_and_basic_do_not_retry(self):
        for result in ('compatible', 'basic'):
            with patch.object(COMPAT, 'probe', return_value={'result': result}) as probe:
                self.assertEqual(COMPAT.verify(None), {'result': result})
                probe.assert_called_once_with(None)

    def test_only_a_repeated_contract_failure_is_actionable(self):
        failure = COMPAT.Incompatible('approval')
        with patch.object(COMPAT, 'probe', side_effect=[failure, COMPAT.Incompatible('approval')]):
            self.assertEqual(COMPAT.verify(None), {'result': 'incompatible', 'reason': 'approval'})
        for second in (COMPAT.Incompatible('file'), RuntimeError('network'), {'result': 'compatible'}):
            with patch.object(COMPAT, 'probe', side_effect=[failure, second]), self.assertRaises(RuntimeError):
                COMPAT.verify(None)
        with patch.object(COMPAT, 'probe', side_effect=OSError) as probe, self.assertRaises(OSError):
            COMPAT.verify(None)
        probe.assert_called_once_with(None)


if __name__ == "__main__":
    unittest.main()
