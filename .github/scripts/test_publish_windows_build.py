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
LINUX_NAME = 'BetterRustCord-linux-x86_64'
# Minimal ELF64 little-endian x86-64 ET_DYN header (a PIE uses ET_DYN).
ELF = bytes.fromhex('7f454c4602010100000000000000000003003e0001000000') + bytes(40)


def make_bundle(root, content=b'MZinstaller'):
    installer = root / 'RustCordSetup-0.4.43.exe'
    installer.write_bytes(content)
    checksum = installer.with_suffix('.exe.sha256')
    digest = hashlib.sha256(content).hexdigest()
    checksum.write_bytes(f'{digest}  {installer.name}\r\n'.encode('ascii'))
    return installer, checksum


def make_linux_bundle(root, content=ELF):
    executable = root / LINUX_NAME
    executable.write_bytes(content)
    checksum = root / (LINUX_NAME + '.sha256')
    digest = hashlib.sha256(content).hexdigest()
    checksum.write_bytes(f'{digest}  {LINUX_NAME}\n'.encode('ascii'))
    return executable, checksum


class BundleTest(unittest.TestCase):
    def test_build_output_requires_exact_windows_and_linux_pairs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            windows = make_bundle(root)
            with self.assertRaisesRegex(ValueError, 'exactly'):
                check_bundle(root, '0.4.43')
            linux = make_linux_bundle(root)
            self.assertEqual(check_bundle(root, '0.4.43'), windows + linux)
            (root / 'extra').touch()
            with self.assertRaisesRegex(ValueError, 'exactly'):
                check_bundle(root, '0.4.43')

    def test_build_installer_output_and_checksum(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            installer, checksum = make_bundle(root)
            linux = make_linux_bundle(root)
            self.assertEqual(check_bundle(root, '0.4.43'), (installer, checksum, *linux))
            installer.write_bytes(b'MZchanged')
            with self.assertRaisesRegex(ValueError, 'checksum'):
                check_bundle(root, '0.4.43')

    def test_linux_executable_rejects_wrong_architecture_even_with_valid_checksum(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_bundle(root)
            make_linux_bundle(root, ELF[:18] + b'\xb7\x00' + ELF[20:])  # AArch64
            with self.assertRaisesRegex(ValueError, 'x86-64 ELF'):
                check_bundle(root, '0.4.43')

    def test_linux_sidecar_rejects_a_different_filename(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            make_bundle(root)
            _, checksum = make_linux_bundle(root)
            checksum.write_bytes(checksum.read_bytes().replace(LINUX_NAME.encode(), b'rustcord'))
            with self.assertRaisesRegex(ValueError, LINUX_NAME + ' checksum'):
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
            if name == LINUX_NAME + '.sha256' and self.fail_sidecar:
                self.assets[name] = dict(asset, state='starter', size=0)
                raise ValueError('upload interrupted')
            data = upload.read_bytes()
            asset.update(state='uploaded', size=len(data), digest='sha256:' + hashlib.sha256(data).hexdigest())
            self.assets[name] = asset
            if self.advance_main and name == LINUX_NAME + '.sha256':
                self.main = OTHER
            return asset.copy()
        if method == 'DELETE' and path.startswith('releases/assets/'):
            assert self.release is not None and self.release['draft']
            name, = (a['name'] for a in self.assets.values() if a['id'] == int(path.rsplit('/', 1)[1]))
            assert self.assets[name]['state'] == 'starter'
            del self.assets[name]
            return None
        if (method, path) == ('PATCH', 'releases/1'):
            assert self.release is not None and self.release['draft']
            assert set(self.assets) == {'RustCordSetup-0.4.43.exe', 'RustCordSetup-0.4.43.exe.sha256',
                                       LINUX_NAME, LINUX_NAME + '.sha256'}
            assert self.tag == self.main == SHA
            assert payload is not None
            assert payload == {'draft': False, 'prerelease': True, 'make_latest': 'false'}
            self.release.update(payload, immutable=self.immutable)
            return self.release.copy()
        raise AssertionError((method, path))


class PublicationTest(unittest.TestCase):
    def setUp(self):
        capture = redirect_stdout(io.StringIO())
        capture.__enter__()
        self.addCleanup(capture.__exit__, None, None, None)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        make_bundle(self.root)
        make_linux_bundle(self.root)
        self.bundle = check_bundle(self.root, '0.4.43')
        self.api = ReleaseAPI()

    def test_published_retry_does_not_replace_assets_even_if_rebuild_differs(self):
        publish(self.api, SHA, '100', self.bundle)
        writes = self.api.writes.copy()
        make_bundle(self.root, b'MZnew build')
        make_linux_bundle(self.root, ELF + b'new build')
        publish(self.api, SHA, '101', check_bundle(self.root, '0.4.43'))
        self.assertEqual(self.api.writes, writes)

    def test_retry_resumes_an_interrupted_upload_without_replacing_installer(self):
        self.api.fail_sidecar = True
        with self.assertRaisesRegex(ValueError, 'upload interrupted'):
            publish(self.api, SHA, '100', self.bundle)
        assert self.api.release is not None
        self.assertTrue(self.api.release['draft'])
        self.assertIsNone(self.api.tag)
        initial = {name: asset.copy() for name, asset in self.api.assets.items() if asset['state'] == 'uploaded'}
        self.assertIn(LINUX_NAME, initial)
        self.api.fail_sidecar = False
        publish(self.api, SHA, '100', self.bundle)
        self.assertFalse(self.api.release['draft'])
        self.assertEqual({name: self.api.assets[name] for name in initial}, initial)
        self.assertEqual(sum(method == 'POST' and '/assets?' in path for method, path in self.api.writes), 5)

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


    def test_published_invalid_linux_sidecar_is_not_accepted_or_replaced(self):
        publish(self.api, SHA, '100', self.bundle)
        self.api.assets[LINUX_NAME + '.sha256']['digest'] = 'sha256:' + 'b' * 64
        writes = self.api.writes.copy()
        with self.assertRaisesRegex(ValueError, LINUX_NAME + '.*checksum disagree'):
            publish(self.api, SHA, '100', self.bundle)
        self.assertEqual(self.api.writes, writes)

    def test_published_windows_only_release_is_not_accepted_or_replaced(self):
        publish(self.api, SHA, '100', self.bundle)
        del self.api.assets[LINUX_NAME]
        del self.api.assets[LINUX_NAME + '.sha256']
        writes = self.api.writes.copy()
        with self.assertRaisesRegex(ValueError, 'unexpected release assets'):
            publish(self.api, SHA, '100', self.bundle)
        self.assertEqual(self.api.writes, writes)


if __name__ == '__main__':
    unittest.main()
