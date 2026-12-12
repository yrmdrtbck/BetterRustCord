"""Validate Windows/Linux build bundles and publish an immutable, SHA-bound release."""

import hashlib
import json
import os
import re
import sys
from pathlib import Path
from typing import Any
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import HTTPRedirectHandler, Request, build_opener


LINUX_NAME = 'BetterRustCord-linux-x86_64'


def require(condition, message):
    if not condition:
        raise ValueError(message)


def installer_name(version):
    require(re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?', version),
            'invalid Cargo version')
    return f'RustCordSetup-{version}.exe'


def checksum_lines(name, digest):
    line = f'{digest}  {name}'.encode('ascii')
    return (line + b'\r\n', line + b'\n')


def sha256(path):
    digest = hashlib.sha256()
    with path.open('rb') as file:
        for chunk in iter(lambda: file.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def check_entries(root, names):
    entries = tuple(root / name for binary in names for name in (binary, binary + '.sha256'))
    require(set(root.iterdir()) == set(entries), 'expected exactly: ' + ', '.join(p.name for p in entries))
    require(all(p.is_file() and not p.is_symlink() for p in entries),
            'bundle entries must be regular files')
    for binary, checksum in zip(entries[::2], entries[1::2]):
        with binary.open('rb') as file:
            header = file.read(64)
        if binary.name == LINUX_NAME:
            # ELF64, little-endian, current ELF version, ET_EXEC or ET_DYN (PIE), EM_X86_64.
            require(len(header) == 64 and header.startswith(b'\x7fELF\x02\x01\x01')
                    and header[16:18] in (b'\x02\x00', b'\x03\x00') and header[18:20] == b'\x3e\x00',
                    'Linux binary is not an x86-64 ELF executable')
        else:
            require(header.startswith(b'MZ'), 'installer is not a Windows executable')
        require(checksum.stat().st_size < 256
                and checksum.read_bytes() in checksum_lines(binary.name, sha256(binary)),
                f'{binary.name} checksum does not match')
    return entries


def check_bundle(root, version):
    return check_entries(root, (installer_name(version), LINUX_NAME))


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        # Never forward the workflow token to an unexpected host.
        return None


class GitHub:
    def __init__(self, token, repository):
        self.token = token
        self.repository = repository
        self.opener = build_opener(NoRedirect())

    def request(self, method, path, *, payload=None, upload=None, missing_ok=False) -> Any:
        host = 'api.github.com' if upload is None else 'uploads.github.com'
        headers = {
            'Accept': 'application/vnd.github+json',
            'Authorization': f'Bearer {self.token}',
            'X-GitHub-Api-Version': '2022-11-28',
        }
        if upload is not None:
            headers.update({'Content-Type': 'application/octet-stream',
                            'Content-Length': str(upload.stat().st_size)})
        elif payload is not None:
            headers['Content-Type'] = 'application/json'

        def send(data):
            url = f'https://{host}/repos/{self.repository}/{path}'
            try:
                with self.opener.open(Request(url, data=data, headers=headers, method=method), timeout=120) as res:
                    body = res.read()
            except HTTPError as error:
                if missing_ok and error.code == 404:
                    return None
                raise ValueError(f'GitHub {method} {path}: HTTP {error.code}') from None
            return json.loads(body) if body else None

        if upload is not None:
            with upload.open('rb') as file:
                return send(file)
        return send(json.dumps(payload).encode('utf-8') if payload is not None else None)

    def list_all(self, path):
        page = 1
        while True:
            entries = self.request('GET', f'{path}?per_page=100&page={page}')
            yield from entries
            if len(entries) < 100:
                break
            page += 1


def asset_matches(asset, path):
    return (asset['state'] == 'uploaded' and asset['size'] == path.stat().st_size
            and asset.get('digest') == 'sha256:' + sha256(path))


def check_published_assets(assets, name):
    binaries = (name, LINUX_NAME)
    by_name = {asset['name']: asset for asset in assets}
    expected = {entry for binary in binaries for entry in (binary, binary + '.sha256')}
    require(len(assets) == len(expected) and by_name.keys() == expected, 'unexpected release assets')
    require(all(a['state'] == 'uploaded' and a['size'] > 0 for a in assets), 'incomplete release assets')
    for binary in binaries:
        digest = by_name[binary].get('digest') or ''
        require(re.fullmatch(r'sha256:[0-9a-f]{64}', digest), f'published {binary} has no SHA-256 digest')
        sidecar = by_name[binary + '.sha256']
        require(any(sidecar['size'] == len(line)
                    and sidecar.get('digest') == 'sha256:' + hashlib.sha256(line).hexdigest()
                    for line in checksum_lines(binary, digest.removeprefix('sha256:'))),
                f'published {binary} and checksum disagree')


def publish(api, sha, run_id, bundle):
    require(re.fullmatch(r'[0-9a-f]{40}', sha), 'expected a full source SHA')
    require(re.fullmatch(r'[0-9]+', run_id), 'invalid Actions run ID')
    installer = bundle[0]
    tag = f'build-{sha}'
    tag_ref = f'refs/tags/{tag}'
    body = (f'Windows x64 installer and Linux x86-64 executable for commit `{sha}`.\n\n'
            f'<!-- windows-linux-commit-build run:{run_id} -->')

    def current_main():
        return api.request('GET', 'git/ref/heads/main')['object']['sha'] == sha

    def check_ref(allow_missing=False):
        ref = api.request('GET', f'git/ref/tags/{tag}', missing_ok=allow_missing)
        if ref is None:
            require(allow_missing, 'build tag is missing')
            return False
        require(ref['ref'] == tag_ref and ref['object']['type'] == 'commit'
                and ref['object']['sha'] == sha, 'build tag does not point directly to the built commit')
        return True

    def check_release(release, *, draft):
        require(release['tag_name'] == tag and release['draft'] is draft and release['prerelease'] is True,
                'unexpected release identity or state')
        if draft:
            require(release['body'] == body,
                    'will not resume a draft created outside this workflow run')
            # GitHub ignores target_commitish once a tag exists. Verify that
            # ref directly instead (including after a retry that created it).
            require(release['target_commitish'] == sha or check_ref(allow_missing=True),
                    'draft does not point to the built commit')

    def assets_for(release):
        return list(api.list_all(f"releases/{release['id']}/assets"))

    def verify_published(release, exact_bundle=False):
        check_release(release, draft=False)
        require(release.get('immutable') is True, 'release is not immutable; check repository settings')
        check_ref()
        published_assets = assets_for(release)
        check_published_assets(published_assets, installer.name)
        if exact_bundle:
            require(all(any(a['name'] == p.name and asset_matches(a, p) for a in published_assets)
                        for p in bundle), 'published assets differ from the verified bundle')

    if not current_main():
        print('A newer commit is on main; skipping publication.')
        return
    existing = [r for r in api.list_all('releases') if r['tag_name'] == tag]
    require(len(existing) <= 1, 'multiple releases use this build tag')
    if existing and not existing[0]['draft']:
        verify_published(existing[0])
        print('Exact commit already has a verified immutable release; no writes.')
        return
    check_ref(allow_missing=True)
    if existing:
        release = existing[0]
    else:
        release = api.request('POST', 'releases', payload={
            'tag_name': tag, 'target_commitish': sha, 'name': f'Windows and Linux build {sha}',
            'body': body, 'draft': True, 'prerelease': True, 'make_latest': 'false',
        })
    check_release(release, draft=True)
    endpoint = f"releases/{release['id']}"
    remote_assets = assets_for(release)
    found = {asset['name']: asset for asset in remote_assets}
    require(len(found) == len(remote_assets) and found.keys() <= {p.name for p in bundle},
            'unexpected assets on the draft')
    for path in bundle:
        asset = found.get(path.name)
        if asset is not None and asset['state'] == 'starter':
            # GitHub can leave an empty starter after upload failure. Delete only
            # that entry, and only while this workflow still owns the draft.
            check_release(api.request('GET', endpoint), draft=True)
            api.request('DELETE', f"releases/assets/{asset['id']}")
            asset = None
        if asset is None:
            check_release(api.request('GET', endpoint), draft=True)
            asset = api.request('POST', f'{endpoint}/assets?{urlencode({"name": path.name})}', upload=path)
        require(asset_matches(asset, path), f'draft asset conflict: {path.name}; retry the original artifact')

    release = api.request('GET', endpoint)
    check_release(release, draft=True)
    remote_assets = assets_for(release)
    require(len(remote_assets) == len(bundle) and all(
        any(a['name'] == p.name and asset_matches(a, p) for a in remote_assets) for p in bundle),
        'draft assets failed final verification')
    if not current_main():
        print('Main advanced while packaging; leaving the completed release in draft.')
        return
    if not check_ref(allow_missing=True):
        api.request('POST', 'git/refs', payload={'ref': tag_ref, 'sha': sha})
    check_ref()
    if not current_main():
        print('Main advanced before publication; leaving the release in draft.')
        return
    api.request('PATCH', endpoint, payload={'draft': False, 'prerelease': True, 'make_latest': 'false'})
    verify_published(api.request('GET', endpoint), exact_bundle=True)
    print(f'Published and verified immutable prerelease {tag}.')


def main():
    args = sys.argv[1:]
    usage = ('usage: publish_windows_build.py verify-linux DIR | '
             '{verify-windows,verify,publish} DIR VERSION')
    if len(args) == 2 and args[0] == 'verify-linux':
        bundle = check_entries(Path(args[1]), (LINUX_NAME,))
    elif len(args) == 3 and args[0] in ('verify-windows', 'verify', 'publish'):
        mode, location, version = args
        root = Path(location)
        bundle = (check_entries(root, (installer_name(version),)) if mode == 'verify-windows'
                  else check_bundle(root, version))
    else:
        sys.exit(usage)
    if args[0] == 'publish':
        repository = os.environ['GITHUB_REPOSITORY']
        require(repository.lower() == 'yrmdrtbck/betterrustcord' and os.environ['GITHUB_REF'] == 'refs/heads/main'
                and os.environ['GITHUB_EVENT_NAME'] == 'push', 'not an authorized fork main push')
        publish(GitHub(os.environ['GH_TOKEN'], repository), os.environ['GITHUB_SHA'], os.environ['GITHUB_RUN_ID'], bundle)
    else:
        print('Verified bundle: ' + ', '.join(path.name for path in bundle))


if __name__ == '__main__':
    main()
