import hashlib
import io
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, urlsplit

from publish_windows_build import check_bundle, publish


SHA = 'a' * 40
OTHER = 'b' * 40
TAG = 'build-' + SHA


def make_bundle(root, content=b'MZinstaller'):
    installer = root / 'RustCordSetup-0.4.43.exe'
    installer.write_bytes(content)
    checksum = installer.with_suffix('.exe.sha256')
    digest = hashlib.sha256(content).hexdigest()
    checksum.write_bytes(f'{digest}  {installer.name}\r\n'.encode('ascii'))
    return installer, checksum


class BundleTest(unittest.TestCase):
    def test_build_installer_output_and_checksum(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            installer, checksum = make_bundle(root)
            self.assertEqual(list(check_bundle(root, '0.4.43')), [installer, checksum])
            installer.write_bytes(b'MZchanged')
            with self.assertRaisesRegex(ValueError, 'checksum'):
                check_bundle(root, '0.4.43')


class ReleaseAPI:
    """In-memory HTTP boundary; exercises the publisher without any remote writes."""

    def __init__(self):
        self.main = SHA
        self.tag = None
        self.release: dict[str, Any] | None = None
        self.assets = {}
        self.writes = []
        self.fail_sidecar = False
        self.advance_main = False
        self.immutable = True

    def list_all(self, path):
        if path == 'releases':
            return [] if self.release is None else [self.release.copy()]
        assert path == 'releases/1/assets', path
        return [asset.copy() for asset in self.assets.values()]

    def request(self, method, path, *, payload=None, upload=None, missing_ok=False):
        if method != 'GET':
            self.writes.append((method, path))
        if (method, path) == ('GET', 'git/ref/heads/main'):
            return {'object': {'sha': self.main}}
        if (method, path) == ('GET', 'git/ref/tags/' + TAG):
            if self.tag is None:
                assert missing_ok
                return None
            return {'ref': 'refs/tags/' + TAG, 'object': {'type': 'commit', 'sha': self.tag}}
        if (method, path) == ('POST', 'git/refs'):
            assert payload == {'ref': 'refs/tags/' + TAG, 'sha': SHA}
            assert self.tag is None
            self.tag = payload['sha']
            return None
        if (method, path) == ('POST', 'releases'):
            assert payload is not None
            assert payload['draft'] and payload['prerelease'] and payload['make_latest'] == 'false'
            self.release = dict(payload, id=1, immutable=False)
            return self.release.copy()
        if (method, path) == ('GET', 'releases/1'):
            assert self.release is not None
            return self.release.copy()
        if method == 'POST' and urlsplit(path).path == 'releases/1/assets':
            assert self.release is not None and self.release['draft'] and upload is not None
            name, = parse_qs(urlsplit(path).query)['name']
            assert name == upload.name and name not in self.assets
            asset = {'name': name, 'id': len(self.assets) + 1}
            if name.endswith('.sha256') and self.fail_sidecar:
                self.assets[name] = dict(asset, state='starter', size=0)
                raise ValueError('upload interrupted')
            data = upload.read_bytes()
            asset.update(state='uploaded', size=len(data), digest='sha256:' + hashlib.sha256(data).hexdigest())
            self.assets[name] = asset
            if self.advance_main and name.endswith('.sha256'):
                self.main = OTHER
            return asset.copy()
        if method == 'DELETE' and path.startswith('releases/assets/'):
            assert self.release is not None and self.release['draft']
            name, = (a['name'] for a in self.assets.values() if a['id'] == int(path.rsplit('/', 1)[1]))
            assert self.assets[name]['state'] == 'starter'
            del self.assets[name]
            return None
        if (method, path) == ('PATCH', 'releases/1'):
            assert self.release is not None and self.release['draft'] and len(self.assets) == 2
            assert self.tag == self.main == SHA
            assert payload is not None
            assert payload == {'draft': False, 'prerelease': True, 'make_latest': 'false'}
            self.release.update(payload, immutable=self.immutable)
            return self.release.copy()
        raise AssertionError((method, path))


class PublicationTest(unittest.TestCase):
    def setUp(self):
        self.enterContext(redirect_stdout(io.StringIO()))
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.bundle = make_bundle(self.root)
        self.api = ReleaseAPI()

    def test_published_retry_does_not_replace_assets_even_if_rebuild_differs(self):
        publish(self.api, SHA, '100', self.bundle)
        writes = self.api.writes.copy()
        publish(self.api, SHA, '101', make_bundle(self.root, b'MZnew build'))
        self.assertEqual(self.api.writes, writes)

    def test_retry_resumes_an_interrupted_upload_without_replacing_installer(self):
        self.api.fail_sidecar = True
        with self.assertRaisesRegex(ValueError, 'upload interrupted'):
            publish(self.api, SHA, '100', self.bundle)
        assert self.api.release is not None
        self.assertTrue(self.api.release['draft'])
        self.assertIsNone(self.api.tag)
        initial = self.api.assets[self.bundle[0].name].copy()
        self.api.fail_sidecar = False
        publish(self.api, SHA, '100', self.bundle)
        self.assertFalse(self.api.release['draft'])
        self.assertEqual(self.api.assets[self.bundle[0].name], initial)

    def test_wrong_tag_never_writes(self):
        self.api.tag = OTHER
        with self.assertRaisesRegex(ValueError, 'does not point'):
            publish(self.api, SHA, '100', self.bundle)
        self.assertEqual(self.api.writes, [])

    def test_main_advancing_during_upload_leaves_draft_untagged(self):
        self.api.advance_main = True
        publish(self.api, SHA, '100', self.bundle)
        assert self.api.release is not None
        self.assertTrue(self.api.release['draft'])
        self.assertIsNone(self.api.tag)

    def test_initially_stale_run_never_writes(self):
        self.api.main = OTHER
        publish(self.api, SHA, '100', self.bundle)
        self.assertEqual(self.api.writes, [])

    def test_draft_from_different_run_is_not_modified(self):
        self.api.fail_sidecar = True
        with self.assertRaisesRegex(ValueError, 'upload interrupted'):
            publish(self.api, SHA, '100', self.bundle)
        writes = self.api.writes.copy()
        with self.assertRaisesRegex(ValueError, 'outside this workflow run'):
            publish(self.api, SHA, '101', self.bundle)
        self.assertEqual(self.api.writes, writes)

    def test_unlocked_release_is_not_accepted(self):
        self.api.immutable = False
        with self.assertRaisesRegex(ValueError, 'not immutable'):
            publish(self.api, SHA, '100', self.bundle)

    def test_published_invalid_sidecar_is_not_accepted_or_replaced(self):
        publish(self.api, SHA, '100', self.bundle)
        self.api.assets[self.bundle[1].name]['digest'] = 'sha256:' + SHA
        writes = self.api.writes.copy()
        with self.assertRaisesRegex(ValueError, 'checksum disagree'):
            publish(self.api, SHA, '100', self.bundle)
        self.assertEqual(self.api.writes, writes)


if __name__ == '__main__':
    unittest.main()
