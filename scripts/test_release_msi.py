import re
import tempfile
import unittest
from pathlib import Path
import xml.etree.ElementTree as ET
from build_msi import (
    APP_ID,
    CAPABILITIES,
    DATABASE_CODEPAGE,
    EXPECTED_CUSTOM_ACTION_TYPES,
    FULL_REMOVE,
    INSTALL_MODE,
    KOREAN_UI,
    LAUNCH_APP_PROPERTY,
    NON_TABBABLE_CONTROL_TYPES,
    OFFERED_KEY,
    REMOVE_MODE,
    REMOVING_PROPERTY,
    REPAIR_MODE,
    RESERVED_UI_SEQUENCES,
    UI_STRINGS,
    UPGRADE_CODE,
    UPGRADE_MODE,
    check_custom_action_types,
    make_xml,
    korean_placeholder,
    korean_targets,
    parse_idt,
    remembered_choices,
    type_component,
    ui_string,
    validate_ui_tables,
    verify_archive_worker,
    verify_payload,
)


class InstallerAuthoring(unittest.TestCase):
    def test_payload_identity_per_user_registry_and_portable_isolation(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            payload = root / 'payload'
            payload.mkdir()
            (payload / 'suisuiview.exe').write_bytes(b'fixture')
            (payload / 'LICENSE').write_text('fixture')
            association = {'known_extensions': ['.png', '.cbz', '.zip'], 'default_extensions': ['.png', '.cbz']}
            paths = [root / 'old.wxs', root / 'new.wxs']
            old_code, _ = make_xml(payload, association, '0.1.0', paths[0])
            new_code, cleanup = make_xml(payload, association, '0.1.1', paths[1])
            old, new = [ET.parse(p) for p in paths]
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            self.assertNotEqual(old_code, new_code)
            self.assertEqual(old.find('w:Product', ns).get('UpgradeCode'), UPGRADE_CODE)
            self.assertEqual(old.find('.//w:Package', ns).get('InstallScope'), 'perUser')
            self.assertEqual([e.get('Guid') for e in old.findall('.//w:Component', ns)],
                             [e.get('Guid') for e in new.findall('.//w:Component', ns)])
            registry = old.findall('.//w:RegistryValue', ns)
            self.assertTrue(all(e.get('Root') == 'HKCU' for e in registry))
            self.assertTrue(all('UserChoice' not in e.get('Key') for e in registry))
            self.assertTrue(all('Portable' not in key for key, _ in cleanup))
            self.assertTrue(all(name == '-' for _, name in cleanup))
            # Uninstall removes every "Open with" value by itself, also for
            # types that stay off until the user turns them on.
            open_with = {e.get('Name') for e in registry if e.get('Key').endswith('\\OpenWithProgids')}
            self.assertEqual(open_with, {APP_ID + e for e in association['known_extensions']})
            self.assertFalse(any(e.get('Name') == '.zip' for e in registry))
            self.assertFalse(any(e.get('Key').endswith('.zip\\shell\\open\\command') for e in registry))
            self.assertEqual(len(old.findall('.//w:File', ns)), 2)
            self.assertEqual(old.find(".//w:File[@Name='suisuiview.exe']", ns).get('DefaultVersion'), '0.1.0.0')
            for component in old.findall('.//w:Component', ns):
                key_paths = [e for e in component if e.get('KeyPath') == 'yes']
                self.assertEqual(len(key_paths), 1)
                self.assertEqual(key_paths[0].tag, '{' + ns['w'] + '}RegistryValue')
                self.assertEqual(key_paths[0].get('Root'), 'HKCU')

    def test_invalid_version_or_extension_cannot_generate_installer(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for version in ('0.1.0-alpha', '256.0.0', '1.0.65536'):
                with self.assertRaises(ValueError):
                    make_xml(root, {}, version, root / 'test.wxs')
            with self.assertRaises(ValueError):
                make_xml(root, {'known_extensions': ['.cbz', '.bad\\key'],
                               'default_extensions': ['.cbz']}, '0.1.0', root / 'test.wxs')
            # Generic 7Z, like ZIP, may not be a default association.
            with self.assertRaises(ValueError):
                make_xml(root, {'known_extensions': ['.cbz', '.cb7', '.7z'],
                               'default_extensions': ['.cbz', '.cb7', '.7z']}, '0.1.0', root / 'test.wxs')
            # Generic RAR, like ZIP, may not be a default association.
            with self.assertRaises(ValueError):
                make_xml(root, {'known_extensions': ['.cbz', '.cbr', '.rar'],
                               'default_extensions': ['.cbz', '.cbr', '.rar']}, '0.1.0', root / 'test.wxs')

    def test_the_archive_worker_must_be_the_tested_one(self):
        import hashlib
        with tempfile.TemporaryDirectory() as temp:
            payload = Path(temp)
            (payload / 'suisuiview-archive-worker.exe').write_bytes(b'worker')
            manifest = {'archive_worker': 'suisuiview-archive-worker.exe',
                        'archive_worker_sha256': hashlib.sha256(b'worker').hexdigest()}
            verify_archive_worker(payload, manifest)
            (payload / 'suisuiview-archive-worker.exe').write_bytes(b'other')
            with self.assertRaises(ValueError):
                verify_archive_worker(payload, manifest)
            with self.assertRaises(ValueError):
                verify_archive_worker(payload, {**manifest, 'archive_worker': '../worker.exe'})

    def test_payload_verification_uses_full_relative_license_paths(self):
        import shutil
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp); payload = root / 'payload'; payload.mkdir()
            (payload / 'suisuiview.exe').write_bytes(b'exe')
            (payload / 'LICENSE').write_text('application GPL')
            (payload / 'licenses').mkdir()
            (payload / 'licenses/LICENSE').write_text('third party')
            extracted = root / 'extracted'; installed = extracted / 'Programs/SuiSuiView'
            shutil.copytree(payload, installed)
            verify_payload(payload, extracted)
            (installed / 'licenses/LICENSE').write_text('wrong license')
            with self.assertRaises(RuntimeError): verify_payload(payload, extracted)

    def _setup_xml(self, root):
        payload = root / 'payload'
        payload.mkdir()
        (payload / 'suisuiview.exe').write_bytes(b'fixture')
        association = {'known_extensions': ['.png', '.cbz'], 'default_extensions': ['.png', '.cbz']}
        make_xml(payload, association, '1.1.0', root / 'setup.wxs')
        return ET.parse(root / 'setup.wxs')

    def test_finish_dialog_offers_launch_and_default_apps_without_changing_defaults(self):
        with tempfile.TemporaryDirectory() as temp:
            tree = self._setup_xml(Path(temp))
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            exit_dialog = tree.find(".//w:Dialog[@Id='ExitDlg']", ns)
            boxes = {c.get('Id'): c for c in exit_dialog.findall("w:Control[@Type='CheckBox']", ns)}
            self.assertEqual(boxes['OpenDefaultApps'].get('Property'), 'SUI_OPEN_DEFAULT_APPS')
            self.assertEqual(boxes['LaunchApp'].get('Property'), LAUNCH_APP_PROPERTY)
            for box in boxes.values():
                self.assertEqual(box.get('CheckBoxValue'), '1')
                # Nothing to launch or configure after a removal.
                self.assertEqual(box.get('HideCondition'), REMOVING_PROPERTY)
            # Default Apps stays unchecked unless the user ticks it; launch is
            # checked by default (owner decision 2026-12-17).
            self.assertIsNone(tree.find(".//w:Property[@Id='SUI_OPEN_DEFAULT_APPS']", ns))
            self.assertEqual(tree.find(f".//w:Property[@Id='{LAUNCH_APP_PROPERTY}']", ns).get('Value'), '1')
            events = exit_dialog.findall("w:Control[@Id='Finish']/w:Publish", ns)
            self.assertEqual([(e.get('Event'), e.get('Value'), e.get('Order')) for e in events],
                             [('DoAction', 'SetExplorerPath', '1'), ('DoAction', 'OpenDefaultApps', '2'),
                              ('DoAction', 'LaunchSuiSuiView', '3'), ('EndDialog', 'Return', '4')])
            self.assertTrue(all(e.get('Condition') == f'SUI_OPEN_DEFAULT_APPS = "1" AND NOT {REMOVING_PROPERTY}'
                                for e in events[:2]))
            self.assertEqual(events[2].get('Condition'), f'{LAUNCH_APP_PROPERTY} = "1" AND NOT {REMOVING_PROPERTY}')
            actions = {e.get('Id'): e for e in tree.findall('.//w:CustomAction', ns)}
            self.assertEqual(actions['SetExplorerPath'].get('Value'), '[WindowsFolder]explorer.exe')
            self.assertEqual(actions['OpenDefaultApps'].get('Property'), 'SUI_EXPLORER')
            self.assertEqual(actions['OpenDefaultApps'].get('ExeCommand'),
                             f'ms-settings:defaultapps?registeredAppUser={APP_ID}')
            self.assertEqual(actions['OpenDefaultApps'].get('Return'), 'asyncNoWait')

    def test_each_default_type_is_a_component_that_an_upgrade_can_leave_off(self):
        with tempfile.TemporaryDirectory() as temp:
            tree = self._setup_xml(Path(temp))
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            searches, conditions = remembered_choices({'.png', '.cbz'})
            components = {c.get('Id'): c.findall('w:RegistryValue', ns)
                          for c in tree.findall('.//w:Component', ns)}
            self.assertLessEqual(set(conditions), set(components))
            written = {(e.get('Key'), e.get('Name')) for values in components.values() for e in values}
            # Every search reads a value that this package writes.
            self.assertLessEqual({(key, name) for _, key, name in searches}, written)
            properties = [name for name, _, _ in searches]
            self.assertEqual(len(properties), len(set(properties)))
            for component, condition in conditions.items():
                self.assertLessEqual(len(condition), 255)
                self.assertLessEqual(set(re.findall(r'SUI_\w+', condition)), set(properties))
                # What the app deletes when a type is turned off lives in the
                # conditional component; what records the offer does not.
                self.assertFalse(any(e.get('Key') == OFFERED_KEY for e in components[component]))
            for extension in ('.png', '.cbz'):
                kind = components[type_component(extension)]
                self.assertTrue(any((e.get('Key'), e.get('Name')) == (CAPABILITIES + r'\FileAssociations', extension)
                                    for e in kind))
                self.assertTrue(any(e.get('Key').endswith('\\shell\\open\\command') for e in kind))
            always = [e.get('Key') for e in components['Registration']]
            self.assertFalse(any(k.startswith((CAPABILITIES, 'Software\\Classes\\' + APP_ID)) for k in always))

    def test_compiled_custom_action_types_are_checked(self):
        rows = [{'Action': action, 'Type': str(kind)} for action, kind in EXPECTED_CUSTOM_ACTION_TYPES.items()]
        check_custom_action_types(rows)
        # Code from the package is blocked by Smart App Control: a DLL (1),
        # also when its failure is ignored (65), and a VBScript (6).
        for kind in ('1', '65', '6'):
            with self.assertRaises(RuntimeError):
                check_custom_action_types([*rows, {'Action': 'Helper', 'Type': kind}])
        with self.assertRaises(RuntimeError):
            check_custom_action_types(rows[1:])

    def test_removing_the_only_feature_by_name_counts_as_full_removal(self):
        with tempfile.TemporaryDirectory() as temp:
            tree = self._setup_xml(Path(temp))
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            features = tree.findall('.//w:Feature', ns)
            self.assertEqual(len(features), 1)
            self.assertIn(f'REMOVE~="{features[0].get("Id")}"', FULL_REMOVE)
            sequence = {e.get('Action'): e for e in tree.findall('.//w:InstallUISequence/w:Custom', ns)}
            self.assertEqual(sequence['SuiRemovingFromCommandLine'].text, FULL_REMOVE)

    def test_every_ui_string_has_english_and_korean_text_in_the_database_code_page(self):
        with tempfile.TemporaryDirectory() as temp:
            tree = self._setup_xml(Path(temp))
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            # wixl crashes on Korean text: the XML holds ASCII placeholders and
            # build() switches the string pool to 949 and stores the Korean.
            self.assertIsNone(tree.find('w:Product', ns).get('Codepage'))
            self.assertEqual(DATABASE_CODEPAGE, 949)
            (Path(temp) / 'setup.wxs').read_text(encoding='utf-8').encode('ascii')
            targets = korean_targets()
            properties = {e.get('Id'): e.get('Value') for e in tree.findall('.//w:Property', ns)}
            actions = {e.get('Id'): e for e in tree.findall('.//w:CustomAction', ns)}
            sequence = {e.get('Action'): e for e in tree.findall('.//w:InstallUISequence/w:Custom', ns)}
            numbers = []
            for key, (english, korean) in UI_STRINGS.items():
                prop = ui_string(key)[1:-1]
                self.assertEqual(properties[prop], english)
                english.encode('ascii')
                self.assertLessEqual(len(korean.encode('cp949')), 255, key)
                self.assertNotIn("'", korean)
                self.assertRegex(korean, '[가-힣]', key)
                self.assertEqual(targets['SuiKo_' + key], korean)
                action = actions['SuiKo_' + key]
                self.assertEqual((action.get('Property'), action.get('Value')), (prop, korean_placeholder(key)))
            # Each placeholder is unique, so the Korean UPDATE touches only it.
            values = [v for e in tree.iter() for v in [*e.attrib.values(), e.text or '']]
            for key in UI_STRINGS:
                self.assertEqual(values.count(korean_placeholder(key)), 1, key)
                step = sequence['SuiKo_' + key]
                self.assertEqual(step.text, KOREAN_UI)
                numbers.append(int(step.get('Sequence')))
            # Before LaunchConditions (100), clear of standard actions, unique.
            self.assertLess(max(numbers), 100)
            self.assertFalse(set(numbers) & RESERVED_UI_SEQUENCES)
            self.assertEqual(len(numbers), len(set(numbers)))
            # Every string reference in the package names a defined string.
            text = (Path(temp) / 'setup.wxs').read_text(encoding='utf-8')
            for key in re.findall(r'\[SuiStr_(\w+)\]', text):
                self.assertIn(key, UI_STRINGS)

    def test_ui_dialogs_place_interactive_controls_before_text_and_define_cancel(self):
        with tempfile.TemporaryDirectory() as temp:
            tree = self._setup_xml(Path(temp))
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            dialogs = tree.findall('.//w:Dialog', ns)
            self.assertEqual({d.get('Id') for d in dialogs},
                             {'WelcomeDlg', 'MaintenanceDlg', 'ProgressDlg', 'CancelDlg', 'FilesInUse',
                              'ExitDlg', 'UserExitDlg', 'FatalErrorDlg'})
            for dialog in dialogs:
                controls = dialog.findall('w:Control', ns)
                self.assertGreaterEqual(len(controls), 2)
                # wixl 0.106 uses the first <Control> as Dialog.Control_First.
                self.assertNotIn(controls[0].get('Type'), NON_TABBABLE_CONTROL_TYPES)
                seen_non_tabbable = False
                for control in controls:
                    is_non_tabbable = control.get('Type') in NON_TABBABLE_CONTROL_TYPES
                    if is_non_tabbable:
                        seen_non_tabbable = True
                    else:
                        self.assertFalse(seen_non_tabbable,
                                         f"{dialog.get('Id')} places interactive control after static Text")
                defaults = [c for c in controls if c.get('Default') == 'yes']
                cancels = [c for c in controls if c.get('Cancel') == 'yes']
                self.assertEqual(len(defaults), 1)
                self.assertEqual(defaults[0].get('Type'), 'PushButton')
                self.assertEqual(len(cancels), 1)
                self.assertEqual(cancels[0].get('Type'), 'PushButton')

    def test_ui_controls_stay_inside_dialogs_and_shown_controls_do_not_overlap(self):
        with tempfile.TemporaryDirectory() as temp:
            tree = self._setup_xml(Path(temp))
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            for dialog in tree.findall('.//w:Dialog', ns):
                name, width, height = dialog.get('Id'), int(dialog.get('Width')), int(dialog.get('Height'))
                boxes, pages = [], []
                for c in dialog.findall('w:Control', ns):
                    x, y, w, h = (int(c.get(k)) for k in ('X', 'Y', 'Width', 'Height'))
                    self.assertTrue(0 <= x and x + w <= width and 0 <= y and y + h <= height,
                                    f'{name}.{c.get("Id")} leaves the dialog')
                    # No precedence between ControlCondition rows: never both.
                    self.assertFalse(c.get('ShowCondition') and c.get('HideCondition'),
                                     f'{name}.{c.get("Id")} has both a show and a hide condition')
                    # Page bitmaps lie under the page's text by design.
                    (pages if c.get('Type') == 'Bitmap' else boxes).append((c, x, y, w, h))
                for a, ax, ay, aw, ah in boxes:
                    for _, bx, by, bw, bh in pages:
                        if ax < bx + bw and bx < ax + aw and ay < by + bh and by < ay + ah:
                            # A bitmap paints over anything but transparent text
                            # (the progress bar and file list vanished that way).
                            self.assertEqual((a.get('Type'), a.get('Transparent')), ('Text', 'yes'),
                                             f'{name}.{a.get("Id")} lies on a bitmap')
                for i, (a, ax, ay, aw, ah) in enumerate(pages):
                    for b, bx, by, bw, bh in pages[i + 1:]:
                        self.assertFalse(ax < bx + bw and bx < ax + aw and ay < by + bh and by < ay + ah,
                                         f'{name}: {a.get("Id")} overlaps {b.get("Id")}')
                # Above the button bar, the bitmaps leave no grey gap except
                # where a progress bar or list box draws its own background.
                covered = sum(w * h for _, _, _, w, h in pages)
                holes = sum(w * h for c, _, _, w, h in boxes if c.get('Type') in ('ProgressBar', 'ListBox'))
                if pages:
                    self.assertEqual(covered + holes, width * 196, name)
                for i, (a, ax, ay, aw, ah) in enumerate(boxes):
                    for b, bx, by, bw, bh in boxes[i + 1:]:
                        if ax < bx + bw and bx < ax + aw and ay < by + bh and by < ay + ah:
                            # Only alternatives shown under different conditions may share space.
                            self.assertTrue(a.get('ShowCondition') and b.get('ShowCondition')
                                            and a.get('ShowCondition') != b.get('ShowCondition'),
                                            f'{name}: {a.get("Id")} overlaps {b.get("Id")}')

    def test_texts_fit_their_controls_in_both_languages(self):
        # Rough metrics for 9 pt text: one em is about nine installer units,
        # a line about twelve; the 11 pt bold title em about 11.5 units.
        # Windows Installer breaks Hangul between any two syllables, so
        # Korean lines are broken by hand and each must fit on its own line;
        # English wraps at spaces.
        def em(line):
            width = 0.0
            for ch in line:
                if '\uac00' <= ch <= '\ud7a3' or ch in '‘’·':
                    width += 1.0
                elif ch == ' ':
                    width += 0.3
                elif ch in '.,:;()\'"':
                    width += 0.35
                elif ch.isupper():
                    width += 0.65
                else:
                    width += 0.55
            return width
        sample = {'[ProductVersion]': '1.2.1', '[INSTALLDIR]': 'C:\\Users\\Someone\\AppData\\Local\\Programs\\SuiSuiView\\',
                  '[AppDataFolder]': 'C:\\Users\\Someone\\AppData\\Roaming\\',
                  '[OriginalDatabase]': 'C:\\Users\\Someone\\Downloads\\SuiSuiView-1.2.1-windows-x64.msi',
                  '[TempFolder]': 'C:\\Users\\Someone\\AppData\\Local\\Temp\\'}
        with tempfile.TemporaryDirectory() as temp:
            tree = self._setup_xml(Path(temp))
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            for dialog in tree.findall('.//w:Dialog', ns):
                for control in dialog.findall("w:Control[@Type='Text']", ns):
                    raw, width, height = control.get('Text'), int(control.get('Width')), int(control.get('Height'))
                    title = raw.startswith('{\\SuiTitle')
                    raw = re.sub(r'^\{\\\w+\}', '', raw)
                    em_units = 11.5 if title else 9.0
                    capacity = width / em_units * 0.95
                    for language in (0, 1):
                        text = re.sub(r'\[SuiStr_(\w+)\]', lambda m: UI_STRINGS[m.group(1)][language], raw)
                        for name, value in sample.items():
                            text = text.replace(name, value)
                        lines = 0
                        for line in text.split('\n'):
                            if re.search('[가-힣]', line):
                                self.assertLessEqual(em(line), capacity,
                                                     f'{dialog.get("Id")}.{control.get("Id")}: {line!r}')
                                lines += 1
                            else:
                                lines += max(1, -(-em(line) // (capacity * 0.9)))
                        label = f'{dialog.get("Id")}.{control.get("Id")} ({"ko" if language else "en"})'
                        if title:
                            self.assertEqual(lines, 1, label)
                        else:
                            self.assertLessEqual(lines * 12, height + 2, label)

    def test_mode_specific_texts_cover_every_setup_mode(self):
        with tempfile.TemporaryDirectory() as temp:
            tree = self._setup_xml(Path(temp))
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            modes = [INSTALL_MODE, UPGRADE_MODE, REPAIR_MODE, REMOVE_MODE]
            def titles(modes):
                # Each title once per language: Segoe UI or Malgun Gothic style.
                return [s for m in modes for s in (f'({m}) AND NOT ({KOREAN_UI})', f'({m}) AND ({KOREAN_UI})')]
            for dialog in ('ProgressDlg', 'ExitDlg', 'UserExitDlg'):
                controls = tree.findall(f".//w:Dialog[@Id='{dialog}']/w:Control", ns)
                shown = [c.get('ShowCondition') for c in controls if c.get('Id').startswith('Title')]
                self.assertEqual(shown, titles(modes), dialog)
                styles = [c.get('Text').split('}')[0] for c in controls if c.get('Id').startswith('Title')]
                self.assertEqual(styles, ['{\\SuiTitle', '{\\SuiTitleKo'] * 4, dialog)
            welcome = tree.findall(".//w:Dialog[@Id='WelcomeDlg']/w:Control", ns)
            self.assertEqual([c.get('ShowCondition') for c in welcome if c.get('Id').startswith('Title')],
                             titles(modes[:2]))
            fonts = {e.get('Id'): e.get('FaceName') for e in tree.findall('.//w:TextStyle', ns)}
            # build() renames the Korean face to 맑은 고딕 after wixl.
            self.assertEqual(fonts, {f'{style}{suffix}': face for style in ('SuiNormal', 'SuiTitle', 'SuiMuted')
                                     for suffix, face in (('', 'Segoe UI'), ('Ko', 'Malgun Gothic'))})
            korean_font = tree.find(".//w:InstallUISequence/w:Custom[@Action='SuiKoFont']", ns)
            self.assertEqual(korean_font.text, KOREAN_UI)
            shows = {e.get('Dialog'): e for e in tree.findall('.//w:InstallUISequence/w:Show', ns)}
            self.assertEqual(shows['WelcomeDlg'].text, 'NOT Installed')
            self.assertEqual(shows['MaintenanceDlg'].text, 'Installed AND NOT REMOVE')
            self.assertEqual({d: shows[d].get('OnExit') for d in ('ExitDlg', 'UserExitDlg', 'FatalErrorDlg')},
                             {'ExitDlg': 'success', 'UserExitDlg': 'cancel', 'FatalErrorDlg': 'error'})
            remove = tree.findall(".//w:Dialog[@Id='MaintenanceDlg']/w:Control[@Id='Remove']/w:Publish", ns)
            self.assertEqual([(e.get('Property'), e.get('Event'), e.get('Value')) for e in remove],
                             [(REMOVING_PROPERTY, None, '1'), (None, 'Remove', 'ALL'), (None, 'EndDialog', 'Return')])

    def test_validate_ui_tables_accepts_valid_loops_and_rejects_error_2834_layouts(self):
        dialog_idt = (
            'Dialog\tHCentering\tVCentering\tWidth\tHeight\tAttributes\tTitle\tControl_First\tControl_Default\tControl_Cancel\r\n'
            's72\ti2\ti2\ti2\ti2\tI4\tL128\ts50\tS50\tS50\r\n'
            'Dialog\tDialog\r\n'
            'WelcomeDlg\t50\t50\t370\t180\t7\tSuiSuiView Setup\tContinue\tContinue\tCancel\r\n'
            'ExitDlg\t50\t50\t370\t180\t7\tSuiSuiView Setup\tContinue\tContinue\tContinue\r\n'
            'ErrorDlg\t50\t50\t370\t180\t7\tSuiSuiView Setup\tContinue\tContinue\tContinue\r\n'
        )
        control_idt = (
            'Dialog_\tControl\tType\tX\tY\tWidth\tHeight\tAttributes\tProperty\tText\tControl_Next\tHelp\r\n'
            's72\ts50\ts20\ti2\ti2\ti2\ti2\tI4\tS50\tL0\tS50\tL50\r\n'
            'Control\tDialog_\tControl\r\n'
            'WelcomeDlg\tContinue\tPushButton\t260\t145\t90\t20\t3\t\tInstall\tCancel\t\r\n'
            'WelcomeDlg\tCancel\tPushButton\t160\t145\t90\t20\t3\t\tCancel\tContinue\t\r\n'
            'WelcomeDlg\tMessage\tText\t20\t25\t330\t80\t3\t\tLine 1\n\nLine 2\t\t\r\n'
            'ExitDlg\tContinue\tPushButton\t260\t145\t90\t20\t3\t\tFinish\tOpenDefaultApps\t\r\n'
            'ExitDlg\tOpenDefaultApps\tCheckBox\t20\t112\t330\t17\t3\tSUI_OPEN_DEFAULT_APPS\tOpen\tContinue\t\r\n'
            'ExitDlg\tMessage\tText\t20\t25\t330\t80\t3\t\tDone\t\t\r\n'
            'ErrorDlg\tContinue\tPushButton\t260\t145\t90\t20\t3\t\tClose\t\t\r\n'
            'ErrorDlg\tMessage\tText\t20\t25\t330\t80\t3\t\tFailed\t\t\r\n'
        )
        dialogs = parse_idt(dialog_idt)
        controls = parse_idt(control_idt)
        self.assertEqual(len(dialogs), 3)
        self.assertEqual(len(controls), 8)
        self.assertIn('\n\n', controls[2]['Text'])
        validate_ui_tables(dialogs, controls)

        # Exact v1.0.1 Error 2834 failure: Control_First points to static Text.
        broken_first = [dict(d) for d in dialogs]
        broken_first[0]['Control_First'] = 'Message'
        with self.assertRaisesRegex(RuntimeError, 'Control_First'):
            validate_ui_tables(broken_first, controls)

        # Missing Control_Cancel.
        missing_cancel = [dict(d) for d in dialogs]
        missing_cancel[1]['Control_Cancel'] = ''
        with self.assertRaisesRegex(RuntimeError, 'Control_Cancel'):
            validate_ui_tables(missing_cancel, controls)

        # Broken Control_Next dead-end.
        broken_next = [dict(c) for c in controls]
        broken_next[1]['Control_Next'] = ''
        with self.assertRaisesRegex(RuntimeError, 'missing Control_Next'):
            validate_ui_tables(dialogs, broken_next)

        # Disconnected sub-loop (Continue -> Continue while Cancel -> Cancel).
        split_loop = [dict(c) for c in controls]
        split_loop[0]['Control_Next'] = 'Continue'
        split_loop[1]['Control_Next'] = 'Cancel'
        with self.assertRaisesRegex(RuntimeError, 'single loop'):
            validate_ui_tables(dialogs, split_loop)
