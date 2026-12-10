import tempfile
import unittest
from pathlib import Path
import xml.etree.ElementTree as ET
from build_msi import make_xml, verify_archive_worker, verify_payload, APP_ID, UPGRADE_CODE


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
            self.assertEqual(old.find(".//w:Property[@Id='SUI_OPTIONAL_EXTENSIONS']", ns).get('Value'), '.zip')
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

    def test_finish_dialog_offers_default_apps_without_changing_defaults(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            payload = root / 'payload'
            payload.mkdir()
            (payload / 'suisuiview.exe').write_bytes(b'fixture')
            association = {'known_extensions': ['.png', '.cbz'], 'default_extensions': ['.png', '.cbz']}
            make_xml(payload, association, '0.1.0', root / 'setup.wxs')
            tree = ET.parse(root / 'setup.wxs')
            ns = {'w': 'http://schemas.microsoft.com/wix/2006/wi'}
            exit_dialog = tree.find(".//w:Dialog[@Id='ExitDlg']", ns)
            box = exit_dialog.find("w:Control[@Type='CheckBox']", ns)
            self.assertEqual(box.get('Property'), 'SUI_OPEN_DEFAULT_APPS')
            self.assertEqual(box.get('CheckBoxValue'), '1')
            # Unchecked unless the user ticks it: no Property row sets it.
            self.assertIsNone(tree.find(".//w:Property[@Id='SUI_OPEN_DEFAULT_APPS']", ns))
            events = exit_dialog.findall("w:Control[@Id='Continue']/w:Publish", ns)
            self.assertEqual([(e.get('Event'), e.get('Value'), e.get('Order')) for e in events],
                             [('DoAction', 'SetExplorerPath', '1'), ('DoAction', 'OpenDefaultApps', '2'),
                              ('EndDialog', 'Return', '3')])
            self.assertTrue(all(e.get('Condition') == 'SUI_OPEN_DEFAULT_APPS = "1"' for e in events[:2]))
            actions = {e.get('Id'): e for e in tree.findall('.//w:CustomAction', ns)}
            self.assertEqual(actions['SetExplorerPath'].get('Value'), '[WindowsFolder]explorer.exe')
            self.assertEqual(actions['OpenDefaultApps'].get('Property'), 'SUI_EXPLORER')
            self.assertEqual(actions['OpenDefaultApps'].get('ExeCommand'),
                             f'ms-settings:defaultapps?registeredAppUser={APP_ID}')
            self.assertEqual(actions['OpenDefaultApps'].get('Return'), 'asyncNoWait')
