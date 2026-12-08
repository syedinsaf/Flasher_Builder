#!/usr/bin/env python3
"""Check syedinsaf/otaripper releases and swap bundled binaries + pins cleanly."""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import tarfile
from urllib.request import Request, urlopen
import zipfile

ROOT = Path(__file__).resolve().parent.parent
UPSTREAM_REPO = 'syedinsaf/otaripper'
DEPS_PATH = ROOT / 'tools/dependencies.json'
NOTICES_PATH = ROOT / 'THIRD-PARTY-NOTICES.md'
README_PATH = ROOT / 'README.md'

LINUX_ASSET_TEMPLATE = 'otaripper-{version}-linux-static-x86_64.tar.gz'
WINDOWS_ASSET_TEMPLATE = 'otaripper-{version}-windows-msvc-x86_64.zip'


def _headers(api: bool = False) -> dict[str, str]:
    headers = {'User-Agent': 'FlasherBuilder-otaripper-updater'}
    if api:
        headers['Accept'] = 'application/vnd.github+json'
    token = os.environ.get('GITHUB_TOKEN') or os.environ.get('GH_TOKEN')
    if token and api:
        headers['Authorization'] = f'Bearer {token}'
    return headers


def _fetch_bytes(url: str, *, api: bool = False, max_bytes: int = 64 * 1024 * 1024) -> bytes:
    req = Request(url, headers=_headers(api=api))
    with urlopen(req, timeout=120) as response:
        data = response.read(max_bytes + 1)
    if len(data) > max_bytes:
        raise RuntimeError(f'Response exceeded {max_bytes} bytes: {url}')
    return data


def _fetch_release(tag: str | None) -> dict:
    endpoint = f'releases/tags/{tag}' if tag else 'releases/latest'
    url = f'https://api.github.com/repos/{UPSTREAM_REPO}/{endpoint}'
    return json.loads(_fetch_bytes(url, api=True).decode('utf-8'))


def _parse_checksums(text: str) -> dict[str, str]:
    checksums: dict[str, str] = {}
    for line in text.splitlines():
        parts = line.strip().split()
        if len(parts) >= 2 and re.fullmatch(r'[0-9a-fA-F]{64}', parts[0]):
            name = Path(parts[1].lstrip('*')).name
            checksums[name] = parts[0].lower()
    return checksums


def _extract_tar_binary(data: bytes) -> tuple[str, bytes]:
    with tarfile.open(fileobj=io.BytesIO(data), mode='r:gz') as archive:
        for preferred in ('./otaripper', 'otaripper'):
            for member in archive.getmembers():
                if member.isfile() and member.name == preferred:
                    extracted = archive.extractfile(member)
                    if extracted is not None:
                        return member.name, extracted.read()
        for member in archive.getmembers():
            if member.isfile() and Path(member.name).name == 'otaripper':
                extracted = archive.extractfile(member)
                if extracted is not None:
                    return member.name, extracted.read()
    raise RuntimeError('Linux otaripper binary not found inside tar.gz archive')


def _extract_zip_binary(data: bytes) -> tuple[str, bytes]:
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        for name in archive.namelist():
            if Path(name).name == 'otaripper.exe' and not name.endswith('/'):
                return name, archive.read(name)
    raise RuntimeError('Windows otaripper.exe binary not found inside zip archive')


def _current_pinned_tag(deps: list[dict]) -> str:
    for entry in deps:
        if entry.get('path', '').startswith('otaripper/'):
            m = re.search(r'/releases/download/(v[^/]+)/', entry.get('url', ''))
            if m:
                return m.group(1)
    return ''


def _write_atomic(path: Path, data: bytes, mode: int | None = None) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + '.part')
    tmp.write_bytes(data)
    if mode is not None:
        tmp.chmod(mode)
    tmp.replace(path)


def _update_markdown_version(version: str, tag: str) -> None:
    notices = NOTICES_PATH.read_text(encoding='utf-8')
    notices_next = re.sub(
        r'(\*\*otaripper )\d+\.\d+\.\d+(\*\*)',
        rf'\g<1>{version}\g<2>',
        notices,
    )
    notices_next = re.sub(
        rf'https://github\.com/{re.escape(UPSTREAM_REPO)}/releases/tag/v[^\s]+',
        f'https://github.com/{UPSTREAM_REPO}/releases/tag/{tag}',
        notices_next,
    )
    if notices_next != notices:
        NOTICES_PATH.write_text(notices_next, encoding='utf-8')

    readme = README_PATH.read_text(encoding='utf-8')
    readme_next = re.sub(
        r'(native otaripper \*\*)\d+\.\d+\.\d+(\*\*)',
        rf'\g<1>{version}\g<2>',
        readme,
    )
    if readme_next != readme:
        README_PATH.write_text(readme_next, encoding='utf-8')


def _emit_github_output(updated: bool, tag: str, version: str) -> None:
    out_file = os.environ.get('GITHUB_OUTPUT')
    if not out_file:
        return
    with Path(out_file).open('a', encoding='utf-8') as f:
        f.write(f"updated={'true' if updated else 'false'}\n")
        f.write(f'tag={tag}\n')
        f.write(f'version={version}\n')


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--tag', default='', help='Specific release tag (defaults to latest release)')
    parser.add_argument('--check-only', action='store_true', help='Only check whether an update is available')
    args = parser.parse_args()

    deps = json.loads(DEPS_PATH.read_text(encoding='utf-8'))
    current_tag = _current_pinned_tag(deps)

    release = _fetch_release(args.tag or None)
    tag = release['tag_name']
    version = tag.removeprefix('v')

    assets = {a['name']: a for a in release.get('assets', [])}
    linux_name = LINUX_ASSET_TEMPLATE.format(version=version)
    windows_name = WINDOWS_ASSET_TEMPLATE.format(version=version)
    if linux_name not in assets or windows_name not in assets:
        raise RuntimeError(
            f'Release {tag} missing expected assets: {linux_name} / {windows_name}'
        )

    up_to_date = (
        current_tag == tag
        and all((ROOT / e['path']).is_file() for e in deps if e['path'].startswith('otaripper/'))
        and all(
            hashlib.sha256((ROOT / e['path']).read_bytes()).hexdigest() == e['sha256']
            for e in deps
            if e['path'].startswith('otaripper/')
        )
    )
    if up_to_date:
        print(f'otaripper is already up to date at {tag}.', flush=True)
        _emit_github_output(False, tag, version)
        return 0

    print(f'Update available: {current_tag or "none"} -> {tag}', flush=True)
    if args.check_only:
        _emit_github_output(True, tag, version)
        return 0

    expected_checksums: dict[str, str] = {}
    if 'checksums.txt' in assets:
        txt = _fetch_bytes(assets['checksums.txt']['browser_download_url'], max_bytes=1024 * 1024).decode('utf-8')
        expected_checksums = _parse_checksums(txt)

    updates = {}
    for platform_name, asset_name, extractor, target_rel in (
        ('linux', linux_name, _extract_tar_binary, 'otaripper/otaripper'),
        ('windows', windows_name, _extract_zip_binary, 'otaripper/otaripper.exe'),
    ):
        asset = assets[asset_name]
        url = asset['browser_download_url']
        archive_bytes = _fetch_bytes(url)
        archive_sha = hashlib.sha256(archive_bytes).hexdigest()
        if asset_name in expected_checksums and expected_checksums[asset_name] != archive_sha:
            raise RuntimeError(f'checksums.txt mismatch for {asset_name}')
        member, binary = extractor(archive_bytes)
        binary_sha = hashlib.sha256(binary).hexdigest()
        _write_atomic(ROOT / target_rel, binary, mode=0o755)
        updates[target_rel] = {
            'platform': platform_name,
            'path': target_rel,
            'url': url,
            'member': member,
            'archive_sha256': archive_sha,
            'sha256': binary_sha,
        }
        print(f'Updated {target_rel} ({tag}, sha256={binary_sha[:12]}...)', flush=True)

    new_deps = [updates.get(entry['path'], entry) for entry in deps]
    DEPS_PATH.write_text(json.dumps(new_deps, indent=2) + '\n', encoding='utf-8')
    _update_markdown_version(version, tag)
    _emit_github_output(True, tag, version)
    print(f'Successfully updated otaripper to {tag}.', flush=True)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
