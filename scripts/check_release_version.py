"""Refuse to build or publish a second, different package under a published version.

The MSI derives its ProductCode from the version, so two different MSIs with
one version cannot replace each other: Windows Installer stops the second one
with error 1638 (issue #2). Release rule: a candidate that needs any change
gets the next patch version; a final that is the candidate unchanged reuses
the candidate's files byte for byte.

  check_release_version.py                 before building a release candidate:
                                           fails if this version is published
  check_release_version.py FILE [FILE...]  before publishing files: fails if a
                                           published asset with the same name
                                           has different bytes

Reads the releases with `gh api` (set GH_TOKEN in CI).
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def cargo_version(cargo_toml: str) -> str:
    return tomllib.loads(cargo_toml)['package']['version']


def package_names(version: str) -> set[str]:
    """The release assets that carry the version in their identity."""
    return {f'SuiSuiView-{version}-windows-x64.msi', f'SuiSuiView-{version}-windows-x64.zip'}


def releases_with_version(releases: list[dict], version: str) -> list[str]:
    """Tags of published releases that already hold this version's packages."""
    names = package_names(version)
    return [release['tag'] for release in releases
            if any(asset['name'] in names for asset in release['assets'])]


def conflicting_assets(releases: list[dict], files: dict[str, str]) -> list[str]:
    """Published assets that share a file's name but not its SHA-256."""
    conflicts = []
    for release in releases:
        for asset in release['assets']:
            digest = files.get(asset['name'])
            if digest is not None and asset.get('digest') != f'sha256:{digest}':
                conflicts.append(f"{release['tag']}/{asset['name']}")
    return conflicts


def published_releases(repository: str) -> list[dict]:
    output = subprocess.check_output(
        ['gh', 'api', '--paginate', f'repos/{repository}/releases?per_page=100',
         '--jq', '.[] | {tag: .tag_name, assets: [.assets[] | {name, digest}]}'],
        text=True)
    return [json.loads(line) for line in output.splitlines() if line.strip()]


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open('rb') as file:
        for chunk in iter(lambda: file.read(1 << 20), b''):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('files', nargs='*', type=Path, help='release files about to be published')
    parser.add_argument('--repository', default=os.environ.get('GITHUB_REPOSITORY', 'BK927/SuiSuiView'))
    args = parser.parse_args()
    releases = published_releases(args.repository)
    if args.files:
        conflicts = conflicting_assets(releases, {path.name: sha256(path) for path in args.files})
        if conflicts:
            print('Published assets with the same name but other bytes: ' + ', '.join(conflicts)
                  + '. Publish the earlier files unchanged, or bump the version.', file=sys.stderr)
            return 1
        return 0
    version = cargo_version((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))
    tags = releases_with_version(releases, version)
    if tags:
        print(f'Version {version} is already published ({", ".join(tags)}). A rebuilt MSI with the same '
              'version cannot replace it (Windows Installer error 1638): bump the patch version, or '
              'publish the existing candidate files unchanged.', file=sys.stderr)
        return 1
    print(f'Version {version} is not published yet.')
    return 0


if __name__ == '__main__':
    sys.exit(main())
