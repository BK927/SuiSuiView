"""Exercise the publishing boundary and common broken-site failure modes."""

from pathlib import Path
import struct
import stat
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import patch
import zlib

import build


def small_png():
    def chunk(kind, data):
        checksum = zlib.crc32(kind + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", checksum)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", 2, 2, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(b"\x00" + b"\x50\xa0\xf0" * 2 + b"\x00" + b"\x20\x40\x60" * 2))
        + chunk(b"IEND", b"")
    )


class PublicSiteTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        fixture = self.root / "sample.png"
        fixture.write_bytes(small_png())
        self.assets = {name: fixture for name in build.ASSETS}
        self.output = self.root / "public"
        build.build(self.output, self.assets)

    def edit_page(self, old, new, language="en"):
        path = self.output / build.route(language) / "index.html"
        text = path.read_text(encoding="utf-8")
        self.assertIn(old, text)
        path.write_text(text.replace(old, new, 1), encoding="utf-8")

    def test_build_has_only_public_files_and_all_locales(self):
        build.validate(self.output)
        for language in build.LANGUAGES:
            content = (self.output / build.route(language) / "index.html").read_text(encoding="utf-8")
            self.assertIn(f'<html lang="{language}">', content)
            self.assertIn("cargo run --release --locked", content)

    def test_internal_file_accidentally_added_to_artifact_is_rejected(self):
        (self.output / "private-notes.md").write_text("Should never be published.")
        with self.assertRaisesRegex(ValueError, "Deployment file mismatch"):
            build.validate(self.output)

    def test_missing_public_image_is_rejected(self):
        (self.output / "assets" / "reading-spread.webp").unlink()
        with self.assertRaisesRegex(ValueError, "Deployment file mismatch"):
            build.validate(self.output)

    def test_wrong_canonical_is_rejected(self):
        self.edit_page('rel="canonical" href="' + build.BASE_URL + 'ko/"', 'rel="canonical" href="' + build.BASE_URL + '"', "ko")
        with self.assertRaisesRegex(ValueError, "canonical"):
            build.validate(self.output)

    def test_missing_language_alternate_is_rejected(self):
        self.edit_page('hreflang="ja"', 'hreflang="xx"')
        with self.assertRaisesRegex(ValueError, "alternates"):
            build.validate(self.output)

    def test_broken_anchor_is_rejected(self):
        self.edit_page('href="#quality"', 'href="#missing-section"')
        with self.assertRaisesRegex(ValueError, "Broken anchor"):
            build.validate(self.output)

    def test_nested_page_link_outside_project_is_rejected(self):
        self.edit_page('href="/SuiSuiView/ja/"', 'href="/ja/"', "ko")
        with self.assertRaisesRegex(ValueError, "escapes project"):
            build.validate(self.output)

    def test_missing_screenshot_description_is_rejected(self):
        alt = build.load_locales()["en"]["screens"]["reading-spread"][0]
        self.edit_page(f'alt="{build.escape(alt)}"', 'alt=""')
        with self.assertRaisesRegex(ValueError, "image text"):
            build.validate(self.output)

    def test_script_injection_is_rejected(self):
        self.edit_page("</body>", '<script src="https://example.com/tracker.js"></script></body>')
        with self.assertRaisesRegex(ValueError, "active content"):
            build.validate(self.output)

    def test_inline_script_is_rejected_even_without_a_source(self):
        self.edit_page("</body>", "<script>document.title = 'x'</script></body>")
        with self.assertRaisesRegex(ValueError, "active content"):
            build.validate(self.output)

    def test_site_script_is_the_only_external_file_script(self):
        self.edit_page(f'<script src="{build.SITE_SCRIPT}" defer></script>', f'<script src="{build.BASE_PATH}assets/other.js" defer></script>')
        with self.assertRaisesRegex(ValueError, "active content"):
            build.validate(self.output)

    def test_site_script_with_inline_code_is_rejected(self):
        self.edit_page(f'<script src="{build.SITE_SCRIPT}" defer></script>', f'<script src="{build.SITE_SCRIPT}" defer>alert(1)</script>')
        with self.assertRaisesRegex(ValueError, "active content"):
            build.validate(self.output)

    def test_font_ships_with_its_license_and_credit(self):
        self.assertTrue((self.output / "assets" / "fonts" / "OFL.txt").read_text(encoding="utf-8").startswith("Copyright"))
        for language in build.LANGUAGES:
            content = (self.output / build.route(language) / "index.html").read_text(encoding="utf-8")
            self.assertIn("assets/fonts/OFL.txt", content)
            credit = "ブラックジャックによろしく · 佐藤秀峰" if language == "ja" else "Give My Regards to Black Jack · SHUHO SATO"
            self.assertIn(credit, content)

    def test_structured_data_describes_each_page_and_its_visible_faq(self):
        for language in build.LANGUAGES:
            page = build.Page((self.output / build.route(language) / "index.html").read_text(encoding="utf-8"))
            graph = {node["@type"]: node for node in build.json.loads(page.data_blocks()[0])["@graph"]}
            self.assertEqual(graph["WebPage"]["url"], build.BASE_URL + build.route(language))
            self.assertEqual(graph["SoftwareApplication"]["operatingSystem"], "Windows")
            self.assertEqual(graph["SoftwareSourceCode"]["codeRepository"], build.GITHUB_URL)
            self.assertEqual(len(graph["FAQPage"]["mainEntity"]), len(page.summaries))

    def test_structured_faq_that_drifts_from_the_page_is_rejected(self):
        question = build.load_locales()["en"]["faq"][1][0]
        self.edit_page(build.json_for_html(question), build.json_for_html(question + " (changed)"))
        with self.assertRaisesRegex(ValueError, "visible FAQ"):
            build.validate(self.output)

    def test_llms_txt_lists_every_language_page(self):
        text = (self.output / "llms.txt").read_text(encoding="utf-8")
        self.assertTrue(text.startswith("# SuiSuiView\n\n> "))
        (self.output / "llms.txt").write_text(text.replace(build.BASE_URL + "ja/", build.BASE_URL), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "language page"):
            build.validate(self.output)

    def test_image_dimensions_read_png_webp_and_jpeg_headers(self):
        riff = lambda chunk: b"RIFF" + struct.pack("<I", 4 + len(chunk)) + b"WEBP" + chunk
        samples = {
            "lossless.webp": (riff(b"VP8L" + struct.pack("<I", 5) + b"\x2f" + struct.pack("<I", 1159 | (869 << 14))), (1160, 870)),
            "lossy.webp": (riff(b"VP8 " + struct.pack("<I", 10) + b"\x00\x00\x00\x9d\x01\x2a" + struct.pack("<HH", 2160, 1446)), (2160, 1446)),
            "extended.webp": (riff(b"VP8X" + struct.pack("<I", 10) + b"\x10\x00\x00\x00" + (899).to_bytes(3, "little") + (1199).to_bytes(3, "little")), (900, 1200)),
            "image.jpg": (b"\xff\xd8\xff\xe0" + struct.pack(">H", 16) + b"JFIF\x00" + bytes(9)
                          + b"\xff\xc2" + struct.pack(">HBHH", 17, 8, 803, 1200) + bytes(12), (1200, 803)),
            "image.png": (small_png(), (2, 2)),
        }
        for name, (data, size) in samples.items():
            path = self.root / name
            path.write_bytes(data)
            self.assertEqual(build.image_dimensions(path), size, name)
        bad = self.root / "bad.webp"
        bad.write_bytes(b"RIFF\x00\x00\x00\x00WEBPVP8Lxxxx")
        with self.assertRaisesRegex(ValueError, "Expected a PNG, WebP or JPEG"):
            build.image_dimensions(bad)

    def test_wrong_image_dimensions_are_rejected(self):
        self.edit_page('width="2" height="2"', 'width="3" height="2"')
        with self.assertRaisesRegex(ValueError, "dimensions"):
            build.validate(self.output)

    def test_rebuild_is_deterministic(self):
        original = {name: (self.output / name).read_bytes() for name in build.expected_files()}
        build.build(self.output, self.assets)
        self.assertEqual(original, {name: (self.output / name).read_bytes() for name in build.expected_files()})

    def test_rebuild_preserves_unexpected_files_and_does_not_write(self):
        page = self.output / "index.html"
        page.write_text("Previous output", encoding="utf-8")
        unknown = self.output / "private-notes.md"
        unknown.write_text("User-owned data", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "unexpected files"):
            build.build(self.output, self.assets)
        self.assertEqual(unknown.read_text(encoding="utf-8"), "User-owned data")
        self.assertEqual(page.read_text(encoding="utf-8"), "Previous output")

    def test_windows_junction_attributes_are_rejected(self):
        info = SimpleNamespace(st_mode=stat.S_IFDIR, st_file_attributes=0x400)
        with patch.object(Path, "lstat", return_value=info):
            with self.assertRaisesRegex(ValueError, "reparse points"):
                build.build(self.output, self.assets)

    def test_redirected_child_directory_is_rejected_without_touching_target(self):
        outside = self.root / "outside"
        outside.mkdir()
        note = outside / "keep.txt"
        note.write_text("User-owned data", encoding="utf-8")
        nested_page = self.output / "ko" / "privacy" / "index.html"
        nested_page.unlink()
        nested_page.parent.rmdir()
        try:
            nested_page.parent.symlink_to(outside, target_is_directory=True)
        except OSError as error:
            self.skipTest(f"Creating symlinks is unavailable: {error}")
        with self.assertRaisesRegex(ValueError, "symlinks"):
            build.build(self.output, self.assets)
        self.assertEqual(note.read_text(encoding="utf-8"), "User-owned data")
        self.assertFalse((outside / "index.html").exists())

    def test_privacy_pages_are_linked_translated_and_script_free(self):
        for language in build.LANGUAGES:
            home = (self.output / build.route(language) / "index.html").read_text(encoding="utf-8")
            self.assertIn(f'href="{build.BASE_PATH}{build.privacy_route(language)}"', home)
            path = self.output / build.privacy_route(language) / "index.html"
            page = build.Page(path.read_text(encoding="utf-8"))
            self.assertEqual(page.attrs("html"), [{"lang": language}])
            self.assertEqual(page.scripts, [])
            self.assertIn({"href": "https://github.com/BK927/SuiSuiView/issues"}, page.attrs("a"))
        sitemap = (self.output / "sitemap.xml").read_text(encoding="utf-8")
        self.assertIn(build.BASE_URL + "ja/privacy/", sitemap)

    def test_privacy_page_script_is_rejected(self):
        path = self.output / build.privacy_route("ko") / "index.html"
        text = path.read_text(encoding="utf-8")
        path.write_text(text.replace("</head>", f'<script src="{build.SITE_SCRIPT}" defer></script></head>', 1), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "active content"):
            build.validate(self.output)

    def test_privacy_alternate_pointing_at_the_home_page_is_rejected(self):
        path = self.output / build.privacy_route("ja") / "index.html"
        text = path.read_text(encoding="utf-8")
        old = f'hreflang="ko" href="{build.BASE_URL}ko/privacy/"'
        self.assertIn(old, text)
        path.write_text(text.replace(old, f'hreflang="ko" href="{build.BASE_URL}ko/"', 1), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "alternates"):
            build.validate(self.output)

    def test_privacy_links_allow_only_https_markup(self):
        self.assertEqual(build.linked_text("[Issues](https://example.com/a?b=1&c=2)"),
                         '<a href="https://example.com/a?b=1&amp;c=2">Issues</a>')
        self.assertEqual(build.linked_text("[x](http://example.com) <b>"),
                         "[x](http://example.com) &lt;b&gt;")
        self.assertEqual(build.linked_text('[x](https://e.com" onclick="y)'),
                         "[x](https://e.com&quot; onclick=&quot;y)")

    def test_locale_copy_is_escaped_as_text(self):
        data = build.load_locales()["en"]
        data["intro"] = '<script>"hello"</script>'
        template = build.Template((build.SITE / "template.html").read_text(encoding="utf-8"))
        dimensions = {name: (2, 2) for name in build.ASSETS}
        rendered = build.render_page("en", data, template, dimensions)
        page = build.Page(rendered)
        self.assertEqual(page.attrs("script"), [{"src": build.SITE_SCRIPT, "defer": None}, {"type": "application/ld+json"}])
        self.assertIn("&lt;script&gt;&quot;hello&quot;&lt;/script&gt;", rendered)
        self.assertNotIn("<script>", page.data_blocks()[0])
        graph = {node["@type"]: node for node in build.json.loads(page.data_blocks()[0])["@graph"]}
        self.assertEqual(graph["SoftwareApplication"]["description"], data["intro"])


if __name__ == "__main__":
    unittest.main()
