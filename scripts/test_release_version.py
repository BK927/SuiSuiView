import unittest

from check_release_version import cargo_version, conflicting_assets, releases_with_version

RELEASES = [
    {'tag': 'v1.2.2-rc.1', 'assets': [
        {'name': 'SHA256SUMS.txt', 'digest': 'sha256:aa'},
        {'name': 'SuiSuiView-1.2.2-windows-x64.msi', 'digest': 'sha256:msi122'},
        {'name': 'SuiSuiView-1.2.2-windows-x64.zip', 'digest': 'sha256:zip122'},
    ]},
    {'tag': 'v1.1.1', 'assets': [
        {'name': 'SuiSuiView-1.1.1-windows-x64.msi', 'digest': 'sha256:msi111'},
    ]},
]


class ReleaseVersion(unittest.TestCase):
    def test_reads_the_package_version(self):
        self.assertEqual(cargo_version('[package]\nname = "suisuiview"\nversion = "1.2.3"\n'), '1.2.3')

    def test_a_published_version_is_found_by_its_packages(self):
        self.assertEqual(releases_with_version(RELEASES, '1.2.2'), ['v1.2.2-rc.1'])
        self.assertEqual(releases_with_version(RELEASES, '1.2.3'), [])
        # Names match exactly: 1.2.22 is not 1.2.2, and checksum files carry no version.
        self.assertEqual(releases_with_version(RELEASES, '1.2.22'), [])

    def test_publishing_the_same_bytes_again_is_allowed(self):
        files = {'SuiSuiView-1.2.2-windows-x64.msi': 'msi122', 'SuiSuiView-1.2.2-windows-x64.zip': 'zip122'}
        self.assertEqual(conflicting_assets(RELEASES, files), [])

    def test_a_rebuilt_package_under_a_published_name_is_refused(self):
        files = {'SuiSuiView-1.2.2-windows-x64.msi': 'rebuilt', 'SuiSuiView-1.2.3-windows-x64.msi': 'new'}
        self.assertEqual(conflicting_assets(RELEASES, files), ['v1.2.2-rc.1/SuiSuiView-1.2.2-windows-x64.msi'])


if __name__ == '__main__':
    unittest.main()
