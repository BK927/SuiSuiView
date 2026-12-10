"""Build the Microsoft Store MSIX package from the validated Windows ZIP payload.

The Store signs uploaded MSIX packages, so the output is unsigned. Identity
values come from the app's Partner Center reservation (Product identity page):

    python scripts/build_msix.py --payload <extracted ZIP folder> --output dist \
        --identity-name <Package/Identity/Name> --publisher "CN=..." \
        --publisher-display-name <name>

`--test-identity` fills placeholder identity values and `--unvalidated` skips
the build-receipt check; both are for local packaging tests only, never for a
Store upload. `--keep-layout` keeps the unpacked layout, which a test machine in
developer mode can register with `Add-AppxPackage -Register AppxManifest.xml`.
"""
from __future__ import annotations

import argparse
import glob
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
from xml.sax.saxutils import escape

ROOT = Path(__file__).resolve().parents[1]
# Must match PACKAGED_APP_ID in src/app/platform/package.rs.
APP_ID = 'SuiSuiView'
MIN_WINDOWS = '10.0.17763.0'
MAX_TESTED_WINDOWS = '10.0.26100.0'
TEST_IDENTITY = ('BK927.SuiSuiView.Test', 'CN=SuiSuiView Test', 'BK927')
# Generic ZIP, 7Z and RAR stay unclaimed, as in the MSI: a manifest
# declaration cannot be opt-in, and many of those files are not comics.
UNCLAIMED_EXTENSIONS = {'.zip', '.7z', '.rar'}
COMIC_EXTENSIONS = {'.cbz', '.cb7', '.cbr'}
ASSETS = {
    'StoreLogo.png': (50, 50),
    'Square44x44Logo.png': (44, 44),
    'Square150x150Logo.png': (150, 150),
    'Wide310x150Logo.png': (310, 150),
}


def msix_version(version: str) -> str:
    """The Store requires four parts with a zero revision."""
    parts = version.split('.')
    if len(parts) != 3 or not all(part.isdigit() for part in parts):
        raise ValueError(f'Expected a three-part numeric version, got {version!r}')
    if any(int(part) > 65535 for part in parts):
        raise ValueError('MSIX version parts must be at most 65535')
    return f'{version}.0'


def validate_identity(name: str, publisher: str, display_name: str) -> None:
    if not re.fullmatch(r'[A-Za-z0-9.\-]{3,50}', name):
        raise ValueError('Identity Name must be 3-50 letters, digits, dots or hyphens')
    if not publisher.startswith('CN='):
        raise ValueError('Publisher must be the certificate subject, starting with CN=')
    if not display_name.strip():
        raise ValueError('Publisher display name must not be empty')


def association_groups(default_extensions: list[str]) -> dict[str, list[str]]:
    extensions = sorted({extension.lower() for extension in default_extensions})
    for extension in extensions:
        if not re.fullmatch(r'\.[a-z0-9_]+', extension):
            raise ValueError(f'Invalid file extension {extension!r}')
    comics = [extension for extension in extensions if extension in COMIC_EXTENSIONS]
    images = [
        extension
        for extension in extensions
        if extension not in COMIC_EXTENSIONS and extension not in UNCLAIMED_EXTENSIONS
    ]
    return {name: group for name, group in (('images', images), ('comics', comics)) if group}


def manifest_xml(identity: tuple[str, str, str], version: str, groups: dict[str, list[str]]) -> str:
    name, publisher, display_name = identity
    validate_identity(name, publisher, display_name)
    associations = []
    for group, extensions in groups.items():
        file_types = ''.join(f'\n                <uap:FileType>{escape(e)}</uap:FileType>' for e in extensions)
        associations.append(f'''
        <uap:Extension Category="windows.fileTypeAssociation">
          <uap:FileTypeAssociation Name="{group}">
            <uap:DisplayName>SuiSuiView</uap:DisplayName>
            <uap:SupportedFileTypes>{file_types}
            </uap:SupportedFileTypes>
          </uap:FileTypeAssociation>
        </uap:Extension>''')
    return f'''<?xml version="1.0" encoding="utf-8"?>
<Package
  xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
  xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
  xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
  IgnorableNamespaces="uap rescap">
  <Identity Name="{escape(name)}" Publisher="{escape(publisher)}" Version="{msix_version(version)}" ProcessorArchitecture="x64"/>
  <Properties>
    <DisplayName>SuiSuiView</DisplayName>
    <PublisherDisplayName>{escape(display_name)}</PublisherDisplayName>
    <Logo>Assets\\StoreLogo.png</Logo>
  </Properties>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="{MIN_WINDOWS}" MaxVersionTested="{MAX_TESTED_WINDOWS}"/>
  </Dependencies>
  <Resources>
    <Resource Language="en-us"/>
    <Resource Language="ko-kr"/>
  </Resources>
  <Applications>
    <Application Id="{APP_ID}" Executable="suisuiview.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="SuiSuiView" Description="Image and comic viewer"
        BackgroundColor="transparent" Square150x150Logo="Assets\\Square150x150Logo.png"
        Square44x44Logo="Assets\\Square44x44Logo.png">
        <uap:DefaultTile Wide310x150Logo="Assets\\Wide310x150Logo.png"/>
      </uap:VisualElements>
      <Extensions>{''.join(associations)}
      </Extensions>
    </Application>
  </Applications>
  <Capabilities>
    <rescap:Capability Name="runFullTrust"/>
  </Capabilities>
</Package>
'''


def write_assets(destination: Path, icon: Path) -> None:
    from PIL import Image

    destination.mkdir(parents=True, exist_ok=True)
    source = Image.open(icon).convert('RGBA')
    for filename, (width, height) in ASSETS.items():
        side = min(width, height)
        image = Image.new('RGBA', (width, height), (0, 0, 0, 0))
        image.alpha_composite(
            source.resize((side, side), Image.Resampling.LANCZOS),
            ((width - side) // 2, (height - side) // 2),
        )
        image.save(destination / filename)


def verified_manifest(payload: Path) -> dict:
    manifest = json.loads((payload / 'release-manifest.json').read_text())
    receipt = json.loads((payload / 'build-receipt.json').read_text(encoding='utf-8-sig'))
    if receipt['commit'] != manifest['commit'] or receipt['regression_tests'] != 'passed':
        raise ValueError('MSIX input is not the validated build')
    exe_hash = hashlib.sha256((payload / 'suisuiview.exe').read_bytes()).hexdigest()
    if exe_hash != manifest['executable_sha256']:
        raise ValueError('MSIX executable differs from the tested executable')
    # The RAR worker runs from the package folder beside suisuiview.exe.
    worker = payload / manifest['archive_worker']
    if hashlib.sha256(worker.read_bytes()).hexdigest() != manifest['archive_worker_sha256']:
        raise ValueError('MSIX archive worker differs from the tested worker')
    return manifest


def find_makeappx() -> Path:
    found = shutil.which('makeappx')
    if found:
        return Path(found)
    kits = os.environ.get('ProgramFiles(x86)', r'C:\Program Files (x86)')
    candidates = sorted(glob.glob(rf'{kits}\Windows Kits\10\bin\10.*\x64\makeappx.exe'))
    if not candidates:
        raise FileNotFoundError('makeappx.exe not found; install the Windows SDK')
    return Path(candidates[-1])


def build(payload: Path, output_dir: Path, identity: tuple[str, str, str], version: str,
          keep_layout: bool) -> Path:
    associations = json.loads((payload / 'file-associations.json').read_text())
    groups = association_groups(associations['default_extensions'])
    output_dir.mkdir(parents=True, exist_ok=True)
    package = output_dir / f'SuiSuiView-{version}-windows-x64.msix'
    with tempfile.TemporaryDirectory(prefix='msix-') as temporary:
        layout = Path(temporary) / 'layout'
        shutil.copytree(payload, layout)
        write_assets(layout / 'Assets', ROOT / 'assets' / 'app-icon.png')
        (layout / 'AppxManifest.xml').write_text(manifest_xml(identity, version, groups), encoding='utf-8')
        subprocess.run([str(find_makeappx()), 'pack', '/d', str(layout), '/p', str(package), '/o'], check=True)
        if keep_layout:
            kept = output_dir / 'msix-layout'
            shutil.rmtree(kept, ignore_errors=True)
            shutil.copytree(layout, kept)
    return package


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--payload', type=Path, required=True, help='Extracted Windows ZIP folder')
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--identity-name')
    parser.add_argument('--publisher')
    parser.add_argument('--publisher-display-name')
    parser.add_argument('--test-identity', action='store_true', help='Placeholder identity, local tests only')
    parser.add_argument('--unvalidated', action='store_true', help='Skip the build-receipt check, local tests only')
    parser.add_argument('--version', help='Required with --unvalidated')
    parser.add_argument('--keep-layout', action='store_true')
    args = parser.parse_args()

    if args.test_identity:
        identity = TEST_IDENTITY
    elif args.identity_name and args.publisher and args.publisher_display_name:
        identity = (args.identity_name, args.publisher, args.publisher_display_name)
    else:
        parser.error('Pass the Partner Center identity values, or --test-identity for a local test')
    if args.unvalidated:
        if not args.version:
            parser.error('--unvalidated needs --version')
        version = args.version
    else:
        version = verified_manifest(args.payload)['version']
    package = build(args.payload.resolve(), args.output.resolve(), identity, version, args.keep_layout)
    evidence = {
        'package': package.name,
        'version': msix_version(version),
        'identity_name': identity[0],
        'test_identity': args.test_identity,
        'validated_payload': not args.unvalidated,
        'signed': False,
        'sha256': hashlib.sha256(package.read_bytes()).hexdigest(),
    }
    (args.output / 'msix-manifest.json').write_text(json.dumps(evidence, indent=2))
    print(json.dumps(evidence, indent=2))


if __name__ == '__main__':
    main()
