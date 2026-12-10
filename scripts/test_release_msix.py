import unittest
import xml.etree.ElementTree as ET

from build_msix import TEST_IDENTITY, association_groups, manifest_xml, msix_version, validate_identity

FOUNDATION = '{http://schemas.microsoft.com/appx/manifest/foundation/windows10}'
UAP = '{http://schemas.microsoft.com/appx/manifest/uap/windows10}'


class MsixPackaging(unittest.TestCase):
    def test_version_gets_the_zero_revision_the_store_requires(self):
        self.assertEqual(msix_version('0.1.0'), '0.1.0.0')
        with self.assertRaises(ValueError):
            msix_version('1.2')
        with self.assertRaises(ValueError):
            msix_version('1.2.70000')

    def test_generic_zip_stays_unclaimed_and_comics_get_their_own_group(self):
        groups = association_groups(['.PNG', '.jpg', '.cbz', '.zip'])
        self.assertEqual(groups, {'images': ['.jpg', '.png'], 'comics': ['.cbz']})

    def test_generic_7z_stays_unclaimed_and_cb7_is_a_comic(self):
        groups = association_groups(['.svg', '.jxl', '.cb7', '.7z', '.cbz'])
        self.assertEqual(groups, {'images': ['.jxl', '.svg'], 'comics': ['.cb7', '.cbz']})

    def test_generic_rar_stays_unclaimed_and_cbr_is_a_comic(self):
        groups = association_groups(['.cbr', '.rar', '.cbz', '.png'])
        self.assertEqual(groups, {'images': ['.png'], 'comics': ['.cbr', '.cbz']})

    def test_manifest_is_well_formed_full_trust_and_declares_the_file_types(self):
        root = ET.fromstring(manifest_xml(TEST_IDENTITY, '0.1.0', association_groups(['.png', '.cbz'])))
        identity = root.find(f'{FOUNDATION}Identity')
        self.assertEqual(identity.get('Version'), '0.1.0.0')
        application = root.find(f'{FOUNDATION}Applications/{FOUNDATION}Application')
        self.assertEqual(application.get('Id'), 'SuiSuiView')
        self.assertEqual(application.get('EntryPoint'), 'Windows.FullTrustApplication')
        file_types = [element.text for element in root.iter(f'{UAP}FileType')]
        self.assertEqual(file_types, ['.png', '.cbz'])
        capabilities = [element.get('Name') for element in root.find(f'{FOUNDATION}Capabilities')]
        self.assertEqual(capabilities, ['runFullTrust'])

    def test_identity_values_are_checked(self):
        with self.assertRaises(ValueError):
            validate_identity('x', 'CN=Someone', 'Someone')
        with self.assertRaises(ValueError):
            validate_identity('BK927.SuiSuiView', 'Someone', 'Someone')
        with self.assertRaises(ValueError):
            association_groups(['png'])


if __name__ == '__main__':
    unittest.main()
