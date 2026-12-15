"""Build a per-user MSI from the already validated ZIP. Requires wixl 0.106."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import uuid
import xml.etree.ElementTree as ET
import zipfile

UPGRADE_CODE = '05d21634-622c-4cf2-9346-af977ce75b87'
NAMESPACE = uuid.UUID(UPGRADE_CODE)
APP_ID = 'SuiSuiView.Installed'
INSTALLER_KEY = r'Software\BK927\SuiSuiView\Installer'
CAPABILITIES = rf'Software\BK927\SuiSuiView\Associations\{APP_ID}\Capabilities'
# The finish dialog's "Open Windows Default Apps" box. Type 51 puts explorer's
# path in a property, then type 50 runs it with SuiSuiView's own page in
# Settings > Apps > Default apps (registered under RegisteredApplications).
OPEN_DEFAULT_APPS_PROPERTY = 'SUI_OPEN_DEFAULT_APPS'
EXPLORER_PROPERTY = 'SUI_EXPLORER'
SET_EXPLORER_ACTION = 'SetExplorerPath'
OPEN_DEFAULT_APPS_ACTION = 'OpenDefaultApps'
DEFAULT_APPS_URI = f'ms-settings:defaultapps?registeredAppUser={APP_ID}'


def identity(prefix: str, value: str) -> str:
    return prefix + hashlib.sha256(value.encode()).hexdigest()[:28]


def guid(value: str) -> str:
    return str(uuid.uuid5(NAMESPACE, value)).upper()


def node(parent, tag, **attrs):
    return ET.SubElement(parent, tag, {k: str(v) for k, v in attrs.items()})


def sql_string(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"


def sql(msi: Path, query: str) -> None:
    subprocess.run(['msibuild', str(msi), '-q', query], check=True)


NON_TABBABLE_CONTROL_TYPES = frozenset({'Text', 'Line', 'Bitmap', 'Icon', 'GroupBox', 'ProgressBar'})


def add_ui(product):
    # First-party UI: no WiX UI extension, DLL or third-party artwork is bundled.
    ui = node(product, 'UI', Id='SuiSuiViewUI')
    node(ui, 'TextStyle', Id='Normal', FaceName='Segoe UI', Size='9')
    node(ui, 'Property', Id='DefaultUIFont', Value='Normal')
    def dialog(name, message, button, event, value, before=(), cancel=True, extra_controls=()):
        # wixl 0.106 sets Dialog.Control_First to the first child <Control>,
        # while chaining Control.Control_Next only across interactive controls.
        # Placing interactive controls ahead of the static Text control keeps
        # Control_First inside the Control_Next loop and avoids MSI error 2834.
        d = node(ui, 'Dialog', Id=name, Width=370, Height=180, Title='SuiSuiView Setup')
        attrs = {'Text': button, 'Default': 'yes'}
        if cancel:
            attrs['Cancel'] = 'yes'
        c = node(d, 'Control', Id='Continue', Type='PushButton', X=260, Y=145, Width=90, Height=20, **attrs)
        # Events run in Order, so actions listed in `before` run ahead of the
        # one that closes the dialog. wixl reads the Condition attribute; the
        # text keeps the WiX v3 form.
        for order, (action, condition) in enumerate(before, 1):
            node(c, 'Publish', Event='DoAction', Value=action, Order=order,
                 Condition=condition).text = condition
        last = {'Order': len(before) + 1} if before else {}
        node(c, 'Publish', Event=event, Value=value, **last).text = '1'
        for add_extra in extra_controls:
            add_extra(d)
        node(d, 'Control', Id='Message', Type='Text', X=20, Y=25, Width=330, Height=80, Text=message)
        return d
    def add_cancel_button(d):
        c = node(d, 'Control', Id='Cancel', Type='PushButton', X=160, Y=145, Width=90, Height=20,
                 Text='Cancel', Cancel='yes')
        node(c, 'Publish', Event='EndDialog', Value='Exit').text = '1'
    dialog('WelcomeDlg', 'Install or repair SuiSuiView for your Windows account.\n\n'
           'No administrator access is required. Existing default apps are preserved.\n'
           'This free build has no automatic updater.', 'Install / Repair', 'EndDialog', 'Return',
           cancel=False, extra_controls=(add_cancel_button,))
    # Setup never changes default apps; Windows lets only the user choose
    # them. The unchecked box offers the Settings page where that happens.
    checked = f'{OPEN_DEFAULT_APPS_PROPERTY} = "1"'
    def add_default_apps_box(d):
        node(d, 'Control', Id='OpenDefaultApps', Type='CheckBox', X=20, Y=112, Width=330, Height=17,
             Property=OPEN_DEFAULT_APPS_PROPERTY, CheckBoxValue='1',
             Text='Open Windows Default Apps after setup')
    dialog('ExitDlg', 'SuiSuiView setup completed. Open SuiSuiView from the Start menu.\n\n'
           'SuiSuiView is now in Open with. Windows lets only you choose default apps:\n'
           'select SuiSuiView in Windows Default Apps to open your images with it.',
           'Finish', 'EndDialog', 'Return',
           before=[(SET_EXPLORER_ACTION, checked), (OPEN_DEFAULT_APPS_ACTION, checked)],
           extra_controls=(add_default_apps_box,))
    dialog('ErrorDlg', 'Setup did not complete. No successful installation is claimed.\n'
           'Use the Windows Installer log to diagnose the failure.', 'Close', 'EndDialog', 'Return')
    dialog('CancelDlg', 'Setup was cancelled.', 'Close', 'EndDialog', 'Return')
    seq = node(ui, 'InstallUISequence')
    node(seq, 'Show', Dialog='WelcomeDlg', Before='ExecuteAction').text = 'NOT REMOVE'
    node(seq, 'Show', Dialog='ExitDlg', OnExit='success').text = 'NOT REMOVE'
    node(seq, 'Show', Dialog='ErrorDlg', OnExit='error').text = '1'
    node(seq, 'Show', Dialog='CancelDlg', OnExit='cancel').text = '1'


def parse_idt(text: str) -> list[dict[str, str]]:
    """Parse `msiinfo export` IDT text into row dictionaries."""
    lines = text.splitlines()
    if len(lines) < 3:
        raise RuntimeError('Malformed IDT export: missing header')
    columns = lines[0].split('\t')
    expected_tabs = len(columns) - 1
    rows: list[dict[str, str]] = []
    buf = ''
    for line in lines[3:]:
        if not buf and not line:
            continue
        buf = line if not buf else buf + '\n' + line
        tabs = buf.count('\t')
        if tabs < expected_tabs:
            continue
        if tabs > expected_tabs:
            raise RuntimeError(f'Malformed IDT row: expected {len(columns)} columns')
        rows.append(dict(zip(columns, buf.split('\t'))))
        buf = ''
    if buf:
        raise RuntimeError('Malformed IDT export: truncated row')
    return rows


def validate_ui_tables(dialogs: list[dict[str, str]], controls: list[dict[str, str]]) -> None:
    """Enforce Windows Installer ICE20/ICE23 dialog focus and Control_Next invariants."""
    if not dialogs:
        raise RuntimeError('MSI defines no UI dialogs')
    by_dialog: dict[str, dict[str, dict[str, str]]] = {}
    for row in controls:
        by_dialog.setdefault(row['Dialog_'], {})[row['Control']] = row
    for dlg in dialogs:
        name = dlg['Dialog']
        dlg_controls = by_dialog.get(name, {})
        first = dlg.get('Control_First', '')
        default = dlg.get('Control_Default', '')
        cancel = dlg.get('Control_Cancel', '')
        for field, cid in (('Control_First', first), ('Control_Default', default), ('Control_Cancel', cancel)):
            if not cid or cid not in dlg_controls:
                raise RuntimeError(f'Dialog {name} has missing or unknown {field}: {cid!r}')
        if dlg_controls[first]['Type'] in NON_TABBABLE_CONTROL_TYPES:
            raise RuntimeError(f'Dialog {name} Control_First {first!r} is non-interactive ({dlg_controls[first]["Type"]})')
        if dlg_controls[default]['Type'] != 'PushButton':
            raise RuntimeError(f'Dialog {name} Control_Default {default!r} must be a PushButton')
        if dlg_controls[cancel]['Type'] != 'PushButton':
            raise RuntimeError(f'Dialog {name} Control_Cancel {cancel!r} must be a PushButton')
        interactive = {cid for cid, row in dlg_controls.items()
                       if row['Type'] not in NON_TABBABLE_CONTROL_TYPES}
        linked = {cid: row['Control_Next'] for cid, row in dlg_controls.items() if row.get('Control_Next')}
        for cid, nxt in linked.items():
            if cid not in interactive:
                raise RuntimeError(f'Dialog {name} non-interactive control {cid!r} has Control_Next={nxt!r}')
            if nxt not in interactive:
                raise RuntimeError(f'Dialog {name} control {cid!r} has invalid Control_Next={nxt!r}')
        if len(interactive) > 1:
            if set(linked) != interactive:
                raise RuntimeError(
                    f'Dialog {name} has interactive controls missing Control_Next: {sorted(interactive - set(linked))}'
                )
            cur = first
            seen: set[str] = set()
            while cur not in seen:
                seen.add(cur)
                cur = linked[cur]
            if cur != first or seen != interactive:
                raise RuntimeError(
                    f'Dialog {name} Control_Next pointers do not form a single loop through {first!r}'
                )
        else:
            if linked and linked != {first: first}:
                raise RuntimeError(f'Dialog {name} single-control Control_Next is invalid: {linked!r}')


def export_table(msi: Path, table: str) -> list[dict[str, str]]:
    raw = subprocess.check_output(['msiinfo', 'export', str(msi), table])
    return parse_idt(raw.decode('utf-8'))


def verify_ui_dialogs(msi: Path) -> None:
    validate_ui_tables(export_table(msi, 'Dialog'), export_table(msi, 'Control'))


def make_xml(payload: Path, manifest: dict, version: str, destination: Path, cleanup_dll: Path = Path('msi-cleanup.dll')) -> tuple[str, list[tuple[str, str]]]:
    if not re.fullmatch(r'\d+\.\d+\.\d+', version):
        raise ValueError('MSI requires a three-part numeric version')
    major, minor, build = map(int, version.split('.'))
    if major > 255 or minor > 255 or build > 65535:
        raise ValueError('Version exceeds Windows Installer limits')
    product_code = guid('product:' + version)
    payload_manifest = payload / 'release-manifest.json'
    payload_metadata = json.loads(payload_manifest.read_text(encoding='utf-8')) if payload_manifest.exists() else {'version': version}
    executable_version = payload_metadata.get('executable_file_version', payload_metadata['version'] + '.0')
    if not re.fullmatch(r'\d+\.\d+\.\d+\.\d+', executable_version):
        raise ValueError('Invalid executable resource version')
    wix = ET.Element('Wix', xmlns='http://schemas.microsoft.com/wix/2006/wi')
    product = node(wix, 'Product', Id=product_code, Name='SuiSuiView', Language='1033',
                   Version=version, Manufacturer='BK927', UpgradeCode=UPGRADE_CODE)
    node(product, 'Package', Id='*', InstallerVersion='500', Compressed='yes', InstallScope='perUser',
         Description='SuiSuiView Windows x64', Manufacturer='BK927')
    node(product, 'MajorUpgrade', DowngradeErrorMessage='A newer SuiSuiView is already installed.')
    node(product, 'MediaTemplate', EmbedCab='yes')
    node(product, 'Property', Id='ARPNOMODIFY', Value='1')
    node(product, 'Property', Id='ARPURLINFOABOUT', Value='https://github.com/BK927/SuiSuiView')
    node(product, 'Condition', Message='64-bit Windows is required.').text = 'VersionNT64'
    node(product, 'Condition', Message='This package installs for the current user only.').text = 'NOT ALLUSERS'
    root = node(product, 'Directory', Id='TARGETDIR', Name='SourceDir')
    local = node(root, 'Directory', Id='LocalAppDataFolder')
    programs = node(local, 'Directory', Id='UserProgramsDir', Name='Programs')
    install = node(programs, 'Directory', Id='INSTALLDIR', Name='SuiSuiView')
    menu = node(node(root, 'Directory', Id='ProgramMenuFolder'), 'Directory', Id='MenuDir', Name='SuiSuiView')
    feature = node(product, 'Feature', Id='Application', Title='SuiSuiView', Level='1')
    directories = {'': install}
    def directory(relative):
        if relative not in directories:
            path = Path(relative)
            directories[relative] = node(directory(path.parent.as_posix() if path.parent != Path('.') else ''),
                                         'Directory', Id=identity('dir', relative), Name=path.name)
        return directories[relative]
    for file in sorted(payload.rglob('*')):
        if not file.is_file():
            continue
        relative = file.relative_to(payload).as_posix()
        parent = file.parent.relative_to(payload).as_posix()
        comp_id = identity('cmp', relative)
        component = node(directory('' if parent == '.' else parent), 'Component', Id=comp_id,
                         Guid=guid('file:' + relative), Win64='yes')
        # wixl does not harvest PE version resources. Without this, Windows sees
        # the installed EXE as newer than the unversioned MSI row and omits it
        # after removing the old product during a transactional upgrade.
        version_attrs = {'DefaultVersion': executable_version} if relative == 'suisuiview.exe' else {}
        node(component, 'File', Id=identity('file', relative), Source=str(file), Name=file.name, KeyPath='no', **version_attrs)
        # ICE38: components below a user's profile need a HKCU key path so
        # Windows Installer tracks each user's installation independently.
        node(component, 'RegistryValue', Id=identity('key', relative), Root='HKCU',
             Key=INSTALLER_KEY + r'\Components', Name=comp_id, Type='integer', Value='1', KeyPath='yes')
        node(feature, 'ComponentRef', Id=comp_id)
    component = node(install, 'Component', Id='Registration', Guid=guid('registration'), Win64='yes')
    node(feature, 'ComponentRef', Id='Registration')
    index = 0
    def reg(key, name, value, key_path=False):
        nonlocal index
        index += 1
        attrs = dict(Id=f'reg{index}', Root='HKCU', Key=key, Type='string', Value=value)
        if name:
            attrs['Name'] = name
        if key_path:
            attrs['KeyPath'] = 'yes'
        node(component, 'RegistryValue', **attrs)
    reg(INSTALLER_KEY, 'InstallLocation', '[INSTALLDIR]', True)
    reg(INSTALLER_KEY, 'ProductVersion', version)
    reg(INSTALLER_KEY, 'ProductCode', product_code)
    reg(CAPABILITIES, 'ApplicationName', 'SuiSuiView')
    reg(CAPABILITIES, 'ApplicationDescription', 'Image and comic viewer')
    reg(CAPABILITIES, 'ApplicationIcon', '"[INSTALLDIR]suisuiview.exe",0')
    reg(CAPABILITIES, 'OwnedExecutable', '[INSTALLDIR]suisuiview.exe')
    reg(r'Software\RegisteredApplications', APP_ID, CAPABILITIES)
    known = set(manifest['known_extensions'])
    defaults = set(manifest['default_extensions'])
    # Generic archives (ZIP, 7Z, RAR) stay opt-in; many of them are not comics.
    if not defaults <= known or {'.zip', '.7z', '.rar'} & defaults or '.cbz' not in defaults:
        raise ValueError('Unexpected verified file association defaults')
    node(product, 'Binary', Id='AssociationCleanup', SourceFile=str(cleanup_dll))
    node(product, 'CustomAction', Id='AddOwnedAssociationCleanup', BinaryKey='AssociationCleanup',
         DllEntry='AddOwnedAssociationCleanup', Return='check')
    node(product, 'Property', Id='SUI_OPTIONAL_EXTENSIONS', Value=';'.join(sorted(known - defaults)))
    cleanup = []
    for extension in sorted(known):
        if not re.fullmatch(r'\.[a-z0-9_]+', extension):
            raise ValueError('Invalid file extension in validated manifest')
        prog_id = APP_ID + extension
        class_key = 'Software\\Classes\\' + prog_id
        # Cleanup covers dynamically selected formats too, without touching
        # portable registrations or another application's OpenWith entry.
        cleanup.append((class_key, '-'))
        if extension not in defaults:
            continue
        reg(CAPABILITIES + r'\FileAssociations', extension, prog_id)
        reg(rf'Software\Classes\{extension}\OpenWithProgids', prog_id, '')
        reg(class_key, '', f'SuiSuiView {extension[1:]} file')
        reg(class_key, 'FriendlyTypeName', f'SuiSuiView {extension[1:]} file')
        reg(class_key + r'\DefaultIcon', '', '"[INSTALLDIR]suisuiview.exe",0')
        reg(class_key + r'\shell\open\command', '', '"[INSTALLDIR]suisuiview.exe" "%1"')
    cleanup.extend([(CAPABILITIES.rsplit('\\', 1)[0], '-'), (INSTALLER_KEY, '-')])
    shortcut = node(menu, 'Component', Id='StartMenu', Guid=guid('start-menu'), Win64='yes')
    node(feature, 'ComponentRef', Id='StartMenu')
    node(shortcut, 'Shortcut', Id='Launch', Name='SuiSuiView', Target='[INSTALLDIR]suisuiview.exe',
         WorkingDirectory='INSTALLDIR')
    node(shortcut, 'RegistryValue', Root='HKCU', Key=INSTALLER_KEY, Name='StartMenu', Value='1', Type='integer', KeyPath='yes')
    node(shortcut, 'RemoveFolder', Id='RemoveMenu', On='uninstall')
    node(product, 'CustomAction', Id=SET_EXPLORER_ACTION, Property=EXPLORER_PROPERTY,
         Value='[WindowsFolder]explorer.exe')
    node(product, 'CustomAction', Id=OPEN_DEFAULT_APPS_ACTION, Property=EXPLORER_PROPERTY,
         ExeCommand=DEFAULT_APPS_URI, Return='asyncNoWait')
    node(product, 'UIRef', Id='SuiSuiViewUI')
    add_ui(node(wix, 'Fragment'))
    ET.indent(wix)
    ET.ElementTree(wix).write(destination, encoding='utf-8', xml_declaration=True)
    return product_code, cleanup


def build(payload: Path, associations: dict, version: str, output: Path, cleanup_dll: Path, fail=False):
    xml = output.with_suffix('.wxs')
    product_code, cleanup = make_xml(payload, associations, version, xml, cleanup_dll)
    # Enable wixl's UI table support with first-party empty extension entrypoints;
    # do not import its MS-RL dialogs, strings, bitmaps or DLLs into our MSI.
    with tempfile.TemporaryDirectory(prefix='msi-ui-', dir=output.parent) as temp:
        ext = Path(temp) / 'ui'
        ext.mkdir()
        for name in ('Common', 'CancelDlg'):
            (ext / f'{name}.wxs').write_text('<Wix xmlns="http://schemas.microsoft.com/wix/2006/wi"><Fragment /></Wix>')
        subprocess.run(['wixl', '--ext', 'ui', '--extdir', temp, '-a', 'x64', '-o', str(output), str(xml)], check=True)
    # Remove the previous version in its own transaction, right after
    # InstallValidate and before this install's transaction starts (WiX's
    # default). Rolling back a removal inside the transaction cannot restore
    # Windows Installer's own records for a per-user product installed by a
    # standard user, so a failed upgrade used to keep the files but lose the
    # registration. A failed or cancelled upgrade now leaves no installation;
    # user data stays and installing again restores the app.
    sql(output, 'UPDATE `InstallExecuteSequence` SET `Sequence` = 1401 WHERE `Action` = \'RemoveExistingProducts\'')
    # Every version uses the same fixed per-user location and owned namespace.
    # Preserve app-selected optional associations while replacing the product;
    # final uninstall still removes all entries owned by the installed edition.
    sql(output, "UPDATE `InstallExecuteSequence` SET `Condition` = 'NOT UPGRADINGPRODUCTCODE' WHERE `Action` = 'RemoveRegistryValues'")
    # Reopening the same-version MSI performs a real repair, including missing
    # files, without requiring the user to know msiexec's /fa option.
    for action, prop, value, sequence in [
        ('RepairInstalledMode', 'REINSTALLMODE', 'amus', 750),
        ('RepairInstalledFiles', 'REINSTALL', 'ALL', 751),
    ]:
        sql(output, 'INSERT INTO `CustomAction` (`Action`, `Type`, `Source`, `Target`) VALUES '
            f"({sql_string(action)}, 51, {sql_string(prop)}, {sql_string(value)})")
        sql(output, 'INSERT INTO `InstallExecuteSequence` (`Action`, `Condition`, `Sequence`) VALUES '
            f"({sql_string(action)}, {sql_string('Installed AND NOT REMOVE AND NOT ' + prop)}, {sequence})")
    # Registry table "-" rows remove only our dedicated subtrees on uninstall.
    # Optional OpenWith rows are added only during uninstall by the first-party
    # helper; permanent NULL rows would also write empty values during install.
    for index, (key, name) in enumerate(cleanup):
        sql(output, 'INSERT INTO `Registry` (`Registry`, `Root`, `Key`, `Name`, `Component_`) VALUES '
            f"('cleanup{index}', 1, {sql_string(key)}, {sql_string(name)}, 'Registration')")
    sql(output, 'INSERT INTO `InstallExecuteSequence` (`Action`, `Condition`, `Sequence`) VALUES '
        "('AddOwnedAssociationCleanup', 'REMOVE~=\"ALL\" AND NOT UPGRADINGPRODUCTCODE', 2500)")
    if fail:
        # Run the install script first, so the new files and registry values
        # are really written before the failure and the rollback has to undo
        # them. Without it the script would only run at InstallFinalize.
        sql(output, 'INSERT INTO `InstallExecuteSequence` (`Action`, `Condition`, `Sequence`) VALUES '
            "('InstallExecute', 'NOT Installed', 6498)")
        sql(output, 'INSERT INTO `CustomAction` (`Action`, `Type`, `Target`) VALUES '
            "('TestRollbackFailure', 19, 'Intentional disposable-runner rollback test')")
        sql(output, 'INSERT INTO `InstallExecuteSequence` (`Action`, `Condition`, `Sequence`) VALUES '
            "('TestRollbackFailure', 'NOT Installed', 6499)")
    # Validate UI dialog focus/tab-loop tables before extraction so wixl
    # Control_First / Control_Next regressions (MSI error 2834) fail fast.
    verify_ui_dialogs(output)
    # Extracting the MSI and comparing every payload byte catches missing CAB
    # entries and accidental harvest omissions before the Windows install job.
    with tempfile.TemporaryDirectory(prefix='msi-extract-', dir=output.parent) as temp:
        subprocess.run(['msiextract', '-C', temp, str(output)], check=True, stdout=subprocess.DEVNULL)
        verify_payload(payload, Path(temp))
    xml.unlink()
    return product_code


def verify_archive_worker(payload: Path, manifest: dict) -> None:
    """The RAR worker beside suisuiview.exe must be the tested one."""
    worker = payload / manifest['archive_worker']
    if (Path(manifest['archive_worker']).name != manifest['archive_worker']
            or hashlib.sha256(worker.read_bytes()).hexdigest() != manifest['archive_worker_sha256']):
        raise ValueError('Archive worker differs from the tested worker')


def verify_payload(payload: Path, extracted: Path) -> None:
    roots = list(extracted.rglob('suisuiview.exe'))
    if len(roots) != 1:
        raise RuntimeError('Expected exactly one extracted application')
    installed = roots[0].parent
    expected = {p.relative_to(payload) for p in payload.rglob('*') if p.is_file()}
    actual = {p.relative_to(installed) for p in installed.rglob('*') if p.is_file()}
    if actual != expected:
        raise RuntimeError('MSI file list differs from ZIP payload')
    for relative in expected:
        if (payload / relative).read_bytes() != (installed / relative).read_bytes():
            raise RuntimeError(f'MSI payload differs: {relative}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--zip', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--test-fixtures', type=Path)
    parser.add_argument('--cleanup-dll', type=Path, required=True)
    parser.add_argument('--cleanup-receipt', type=Path, required=True)
    args = parser.parse_args()
    if subprocess.check_output(['wixl', '--version'], text=True).strip() != '0.106':
        raise RuntimeError('Use pinned wixl 0.106')
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='msi-stage-', dir=args.output.resolve()) as temp:
        stage = Path(temp)
        with zipfile.ZipFile(args.zip) as archive:
            for info in archive.infolist():
                path = Path(info.filename)
                if path.is_absolute() or '..' in path.parts or '\\' in info.filename or ':' in info.filename:
                    raise ValueError('Unsafe ZIP path')
            archive.extractall(stage)
        roots = list(stage.iterdir())
        if len(roots) != 1 or not roots[0].is_dir():
            raise ValueError('Expected exactly one payload directory')
        payload = roots[0]
        manifest = json.loads((payload / 'release-manifest.json').read_text())
        receipt = json.loads((payload / 'build-receipt.json').read_text(encoding='utf-8-sig'))
        if receipt['commit'] != manifest['commit'] or receipt['regression_tests'] != 'passed':
            raise ValueError('MSI input is not the validated build')
        exe_hash = hashlib.sha256((payload / 'suisuiview.exe').read_bytes()).hexdigest()
        if exe_hash != manifest['executable_sha256']:
            raise ValueError('MSI executable differs from tested executable')
        verify_archive_worker(payload, manifest)
        associations = json.loads((payload / 'file-associations.json').read_text())
        cleanup = json.loads(args.cleanup_receipt.read_text(encoding='utf-8'))
        if cleanup['commit'] != manifest['commit'] or cleanup['sha256'] != hashlib.sha256(args.cleanup_dll.read_bytes()).hexdigest():
            raise ValueError('MSI helper differs from audited build')
        version = manifest['version']
        output = args.output.resolve() / f'SuiSuiView-{version}-windows-x64.msi'
        code = build(payload, associations, version, output, args.cleanup_dll.resolve())
        evidence = {'commit': manifest['commit'], 'version': version, 'product_code': code,
                    'upgrade_code': UPGRADE_CODE, 'installer': output.name, 'per_user': True,
                    'signed': False, 'helper': cleanup, 'payload_matches_zip': True, 'clean_pc_tested': False,
                    'sha256': hashlib.sha256(output.read_bytes()).hexdigest()}
        (args.output / 'msi-manifest.json').write_text(json.dumps(evidence, indent=2))
        if args.test_fixtures:
            args.test_fixtures.mkdir(parents=True, exist_ok=True)
            # Test versions are never release assets and share the UpgradeCode.
            major, minor, patch = map(int, version.split('.'))
            older = f'{major}.{minor-1}.0' if patch == 0 and minor else f'{major}.{minor}.{max(0, patch-1)}'
            if older == version and major:
                older = f'{major-1}.255.65535'
            if older == version:
                raise ValueError('No lower test version available')
            fixture_codes = {}
            for label, test_version, fail in [('older', older, False), ('rollback', f'{major}.{minor}.{patch+1}', True)]:
                fixture_payload = stage / f'fixture-{label}'
                shutil.copytree(payload, fixture_payload)
                # Different bytes and an extra file prove that replacement and
                # rollback happened, rather than merely retaining an untouched MSI.
                marker = f'MSI TEST FIXTURE: {label} {test_version}'
                with (fixture_payload / 'SOURCE.txt').open('a', encoding='utf-8') as file:
                    file.write('\n' + marker + '\n')
                (fixture_payload / 'msi-test-marker.txt').write_text(marker)
                fixture_codes[label] = build(fixture_payload, associations, test_version,
                    args.test_fixtures.resolve() / f'{label}.msi', args.cleanup_dll.resolve(), fail=fail)
            (args.test_fixtures / 'versions.json').write_text(json.dumps(
                {'older': older, 'current': version, 'product_codes': fixture_codes}))


if __name__ == '__main__':
    main()
