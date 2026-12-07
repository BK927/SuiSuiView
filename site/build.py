"""Build and validate the public introduction site using Python's standard library."""

import argparse
import html
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import shutil
import stat
import struct
from string import Template
from urllib.parse import unquote, urlsplit
import xml.etree.ElementTree as ET


SITE = Path(__file__).resolve().parent
ROOT = SITE.parent
OUTPUT = SITE / "_build"
BASE_URL = "https://bk927.github.io/SuiSuiView/"
BASE_PATH = "/SuiSuiView/"
GITHUB_URL = "https://github.com/BK927/SuiSuiView"
DOWNLOAD_URL = GITHUB_URL + "/releases/latest"
LANGUAGES = {"en": "English", "ko": "한국어", "ja": "日本語", "zh-hans": "简体中文"}
OG_LOCALES = {"en": "en_US", "ko": "ko_KR", "ja": "ja_JP", "zh-hans": "zh_CN"}
# The app's own interface languages (src/core/i18n), not the website languages.
APP_LANGUAGES = ("en", "ko")
LICENSE_URL = "https://spdx.org/licenses/GPL-3.0-only.html"
AUTHOR = {"@type": "Person", "name": "BK927", "url": "https://github.com/BK927"}
# Link previews read JPEG everywhere; this is the two-page capture scaled to 1200 px wide.
SOCIAL_IMAGE = "social.jpg"
ICON_EXTERNAL = (
    '<svg class="icon" viewBox="0 0 16 16" aria-hidden="true" focusable="false">'
    '<path d="M6 3.5h6.5V10M12.5 3.5 3.5 12.5" fill="none" stroke="currentColor" '
    'stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>'
)
ICON_DOWN = (
    '<svg class="icon" viewBox="0 0 16 16" aria-hidden="true" focusable="false">'
    '<path d="M8 2.5v11M3.5 9 8 13.5 12.5 9" fill="none" stroke="currentColor" '
    'stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>'
)
# App captures cropped to what each caption names. Settings, bookmarks and the CuNNy page are
# lossless WebP; the two downscaled reading views are lossy WebP. Provenance is in the internal record.
SCREENSHOTS = {
    "reading-spread": "reading-spread.webp",
    "reading-vertical": "reading-vertical.webp",
    "reading-bookmarks": "reading-bookmarks.webp",
    "custom-controls": "custom-controls.webp",
    "custom-mouse": "custom-mouse.webp",
    "custom-toolbar": "custom-toolbar.webp",
}
# Real app captures of one licensed manga page, one per upscaler; provenance is in
# the internal capture record. Labels are the app's own method names.
PROOFS = {"bilinear": "Bilinear", "anime4k": "Anime4K", "cunny": "CuNNy"}
# Proof circles on the control each settings capture's caption names: centre x/y, width/height in % of the image.
MARKS = {
    "custom-controls": (58.4, 64.5, 13, 6.5),
    "custom-mouse": (55.2, 70.9, 32, 7.5),
    "custom-toolbar": (89.7, 20.8, 13, 6),
}
ASSETS = {file: ROOT / "assets" / "site" / file for file in SCREENSHOTS.values()}
ASSETS.update({f"proof-{key}.png": ROOT / "assets" / "site" / f"proof-{key}.png" for key in PROOFS})
ASSETS["icon.png"] = ROOT / "assets" / "site" / "icon.png"
ASSETS[SOCIAL_IMAGE] = ROOT / "assets" / "site" / SOCIAL_IMAGE
FONTS = ROOT / "assets" / "site" / "fonts"
# First-party static files copied verbatim; the OFL text travels with the font it licenses.
STATIC = {
    "assets/style.css": SITE / "style.css",
    "assets/site.js": SITE / "site.js",
    "assets/fonts/sofia-sans-condensed-latin.woff2": FONTS / "sofia-sans-condensed-latin.woff2",
    "assets/fonts/OFL.txt": FONTS / "OFL-SofiaSansCondensed.txt",
}
SITE_SCRIPT = BASE_PATH + "assets/site.js"
# The privacy policy the Microsoft Store listing points to (Store Policy 10.5.1), one page per language.
PRIVACY = "privacy/"
# The only markup locale copy may carry, and only in the privacy policy: [label](https://...).
LINK = re.compile(r"\[([^\]]+)\]\((https://[^)\s]+)\)")


def route(language):
    return "" if language == "en" else language + "/"


def privacy_route(language):
    return route(language) + PRIVACY


def documents():
    """Every public HTML page: its path, language and the route suffix shared by its translations."""
    for language in LANGUAGES:
        yield route(language) + "index.html", language, ""
        yield privacy_route(language) + "index.html", language, PRIVACY


def escape(value):
    return html.escape(str(value), quote=True)


def linked_text(value):
    """Escaped text in which [label](https://...) becomes a link; nothing else is markup."""
    return LINK.sub(lambda match: f'<a href="{match[2]}">{match[1]}</a>', escape(value))


def language_links(current, suffix=""):
    return "\n".join(
        f'<a href="{BASE_PATH}{route(lang)}{suffix}" lang="{lang}" hreflang="{lang}"'
        + (' aria-current="page"' if lang == current else "")
        + f'>{label}</a>'
        for lang, label in LANGUAGES.items()
    )


def alternate_links(suffix=""):
    return "\n".join(
        f'<link rel="alternate" hreflang="{lang}" href="{BASE_URL}{route(lang)}{suffix}">'
        for lang in LANGUAGES
    ) + f'\n<link rel="alternate" hreflang="x-default" href="{BASE_URL}{suffix}">'


def image_dimensions(path):
    """Width and height of a PNG, WebP or baseline/progressive JPEG, read from its header."""
    data = path.read_bytes()
    size = None
    if data[:8] == b"\x89PNG\r\n\x1a\n" and data[12:16] == b"IHDR":
        size = struct.unpack(">II", data[16:24])
    elif data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        chunk = data[12:16]
        if chunk == b"VP8 " and len(data) >= 30 and data[23:26] == b"\x9d\x01\x2a":
            width, height = struct.unpack("<HH", data[26:30])
            size = (width & 0x3FFF, height & 0x3FFF)
        elif chunk == b"VP8L" and len(data) >= 25 and data[20] == 0x2F:
            bits = int.from_bytes(data[21:25], "little")
            size = ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
        elif chunk == b"VP8X" and len(data) >= 30:
            size = (int.from_bytes(data[24:27], "little") + 1, int.from_bytes(data[27:30], "little") + 1)
    elif data[:2] == b"\xff\xd8":
        index = 2
        while index + 9 < len(data) and data[index] == 0xFF:
            marker = data[index + 1]
            length = struct.unpack(">H", data[index + 2:index + 4])[0]
            if marker in (0xC0, 0xC1, 0xC2):
                height, width = struct.unpack(">HH", data[index + 5:index + 9])
                size = (width, height)
                break
            index += 2 + length
    if size is None:
        raise ValueError(f"Expected a PNG, WebP or JPEG image: {path}")
    if 0 in size:
        raise ValueError(f"Empty image: {path}")
    return size


def shape(value):
    """Keep every locale's public content and section structure in sync."""
    if isinstance(value, dict):
        return {key: shape(item) for key, item in value.items()}
    if isinstance(value, list):
        return [shape(item) for item in value]
    if not isinstance(value, str) or not value.strip():
        raise ValueError("Locale copy must contain non-empty strings")
    return "text"


def load_locales():
    locales = {
        language: json.loads((SITE / "locales" / f"{language}.json").read_text(encoding="utf-8"))
        for language in LANGUAGES
    }
    reference = shape(locales["en"])
    for language, data in locales.items():
        if shape(data) != reference:
            raise ValueError(f"Locale structure differs from English: {language}")
    return locales


def cards(items, css_class="feature-card"):
    return "\n".join(
        f'<article class="{css_class}"><h3>{escape(title)}</h3><p>{escape(body)}</p></article>'
        for title, body in items
    )


def figure(name, alt, caption, dimensions):
    width, height = dimensions[SCREENSHOTS[name]]
    source = BASE_PATH + "assets/" + SCREENSHOTS[name]
    mark = ""
    if name in MARKS:
        x, y, w, h = MARKS[name]
        mark = f' class="marked" style="--mark-x:{x}%;--mark-y:{y}%;--mark-w:{w}%;--mark-h:{h}%"'
    return (
        f'<figure class="pull"><figcaption class="pull-tab">{escape(caption)}</figcaption>'
        f'<a href="{source}" aria-label="{escape(alt)}"{mark}>'
        f'<img src="{source}" alt="{escape(alt)}" width="{width}" height="{height}" '
        f'loading="lazy" decoding="async"></a></figure>'
    )


def proof_pulls(data, dimensions):
    """The three upscaler strips of the first viewport, one identical crop per method."""
    pulls = []
    for key, label in PROOFS.items():
        name = f"proof-{key}.png"
        width, height = dimensions[name]
        source = BASE_PATH + "assets/" + name
        alt = escape(data["proof_alts"][key])
        pulls.append(
            f'<figure class="strip" data-method="{key}">'
            f'<figcaption class="strip-tab"><b>{escape(label)}</b>'
            f'<span>{escape(data["strip_scale"])}</span></figcaption>'
            f'<a class="strip-image" href="{source}" aria-label="{alt}">'
            f'<img src="{source}" alt="{alt}" width="{width}" height="{height}" '
            f'fetchpriority="high" decoding="async"></a></figure>'
        )
    return "\n".join(pulls)


def json_for_html(value):
    """Serialize JSON for an inline data block; escaped brackets cannot close the element."""
    text = json.dumps(value, ensure_ascii=False, separators=(",", ":"))
    return text.replace("<", "\\u003c").replace(">", "\\u003e").replace("&", "\\u0026")


def structured_data(language, data, dimensions):
    """Schema.org graph that restates facts already visible on the same page."""
    page = BASE_URL + route(language)
    width, height = dimensions[SOCIAL_IMAGE]
    software = BASE_URL + "#software"
    return {
        "@context": "https://schema.org",
        "@graph": [
            {
                "@type": "WebSite", "@id": BASE_URL + "#website", "url": BASE_URL,
                "name": "SuiSuiView", "inLanguage": list(LANGUAGES), "publisher": AUTHOR,
            },
            {
                "@type": "WebPage", "@id": page + "#webpage", "url": page, "name": data["title"],
                "description": data["description"], "inLanguage": language,
                "isPartOf": {"@id": BASE_URL + "#website"}, "about": {"@id": software},
                "primaryImageOfPage": {
                    "@type": "ImageObject", "url": BASE_URL + "assets/" + SOCIAL_IMAGE,
                    "width": width, "height": height,
                },
            },
            {
                "@type": "SoftwareApplication", "@id": software, "name": "SuiSuiView",
                "url": BASE_URL, "description": data["intro"],
                "applicationCategory": "MultimediaApplication",
                "applicationSubCategory": data["category"], "operatingSystem": "Windows",
                "inLanguage": list(APP_LANGUAGES), "featureList": data["feature_list"],
                "screenshot": [
                    BASE_URL + "assets/" + file
                    for file in (*(f"proof-{key}.png" for key in PROOFS), *SCREENSHOTS.values())
                ],
                "license": LICENSE_URL, "author": AUTHOR, "sameAs": [GITHUB_URL],
                "downloadUrl": DOWNLOAD_URL,
            },
            {
                "@type": "SoftwareSourceCode", "@id": BASE_URL + "#source",
                "name": "SuiSuiView", "codeRepository": GITHUB_URL,
                "programmingLanguage": "Rust", "license": LICENSE_URL, "author": AUTHOR,
                "targetProduct": {"@id": software},
            },
            {
                "@type": "FAQPage", "@id": page + "#faq", "url": page + "#faq",
                "inLanguage": language, "isPartOf": {"@id": page + "#webpage"},
                "mainEntity": [
                    {"@type": "Question", "name": question,
                     "acceptedAnswer": {"@type": "Answer", "text": answer}}
                    for question, answer in data["faq"]
                ],
            },
        ],
    }


def llms_text(locales):
    """Plain-text site summary for language models (llmstxt.org), built from the English copy."""
    en = locales["en"]
    lines = [
        "# SuiSuiView", "", "> " + en["intro"], "", en["faq"][0][1], "",
        "- Status: " + en["status"],
        "- Download: " + DOWNLOAD_URL,
        "- Platform: Windows",
        "- License: GPL-3.0-only",
        "- App interface languages: English and Korean",
        *("- " + feature for feature in en["feature_list"]),
        *(f"- {label}: {text}" for label, text in en["formats"]),
        "", "## Introduction pages", "",
        *(f"- [{LANGUAGES[language]}]({BASE_URL}{route(language)}): {locales[language]['title']}"
          for language in LANGUAGES),
        "", "## Source", "",
        f"- [GitHub repository]({GITHUB_URL}): Source code, issues and the full README.",
        f"- [Build from source]({GITHUB_URL}#build-from-source): Windows prerequisites and build commands.",
        f"- [License]({GITHUB_URL}/blob/main/LICENSE): GNU General Public License v3.0 only.",
        f"- [Privacy policy]({BASE_URL}{PRIVACY}): {en['privacy']['summary']}",
        "",
    ]
    return "\n".join(lines)


def render_page(language, data, template, dimensions):
    values = {key: escape(value) for key, value in data.items() if isinstance(value, str)}
    social_width, social_height = dimensions[SOCIAL_IMAGE]
    values.update(
        lang=language,
        base=BASE_PATH,
        canonical=BASE_URL + route(language),
        github=GITHUB_URL,
        download=DOWNLOAD_URL,
        icon_external=ICON_EXTERNAL,
        icon_down=ICON_DOWN,
        structured_data=json_for_html(structured_data(language, data, dimensions)),
        og_locale=OG_LOCALES[language],
        og_locale_alternates="\n".join(
            f'<meta property="og:locale:alternate" content="{OG_LOCALES[lang]}">'
            for lang in LANGUAGES if lang != language
        ),
        social_image=BASE_URL + "assets/" + SOCIAL_IMAGE,
        social_width=social_width,
        social_height=social_height,
        icon_width=dimensions["icon.png"][0],
        icon_height=dimensions["icon.png"][1],
        alternates=alternate_links(),
        languages=language_links(language),
        privacy_url=BASE_PATH + privacy_route(language),
        site_script=SITE_SCRIPT,
        proof_pulls=proof_pulls(data, dimensions),
        quality_cards=cards(data["quality_cards"]),
        control_cards=cards(data["control_cards"]),
        reading_cards=cards(data["reading_cards"]),
        format_rows="\n".join(
            f'<tr><th scope="row">{escape(label)}</th><td>{escape(text)}</td></tr>'
            for label, text in data["formats"]
        ),
        build_steps="\n".join(f"<li>{escape(step)}</li>" for step in data["build_steps"]),
        # The first answer defines the product, so it starts expanded.
        faq="\n".join(
            f'<details{" open" if index == 0 else ""}><summary>{escape(question)}</summary>'
            f'<p>{escape(answer)}</p></details>'
            for index, (question, answer) in enumerate(data["faq"])
        ),
    )
    for name in SCREENSHOTS:
        alt, caption = data["screens"][name]
        values[name.replace("-", "_")] = figure(name, alt, caption, dimensions)
    return template.substitute(values)


def render_privacy(language, data, template, dimensions):
    policy = data["privacy"]
    values = {key: escape(value) for key, value in policy.items() if isinstance(value, str)}
    values.update(
        lang=language,
        base=BASE_PATH,
        canonical=BASE_URL + privacy_route(language),
        home=BASE_PATH + route(language),
        github=GITHUB_URL,
        alternates=alternate_links(PRIVACY),
        languages=language_links(language, PRIVACY),
        og_locale=OG_LOCALES[language],
        icon_width=dimensions["icon.png"][0],
        icon_height=dimensions["icon.png"][1],
        skip=escape(data["skip"]),
        language_label=escape(data["language_label"]),
        footer=escape(data["footer"]),
        sections="\n".join(
            f'<section><h2>{escape(heading)}</h2>'
            + "".join(f"<p>{linked_text(paragraph)}</p>" for paragraph in paragraphs)
            + "</section>"
            for heading, paragraphs in policy["sections"]
        ),
    )
    return template.substitute(values)


def expected_files():
    return {
        *(path for path, _, _ in documents()),
        *("assets/" + name for name in ASSETS),
        *STATIC,
        "sitemap.xml", "llms.txt", ".nojekyll",
    }


class Page(HTMLParser):
    def __init__(self, content):
        super().__init__(convert_charrefs=True)
        self.elements = []
        self.ids = set()
        self.duplicate_ids = set()
        self.headings = []
        self.scripts = []
        self.summaries = []
        self._capture = None
        self.feed(content)
        self.close()

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        self.elements.append((tag, attrs))
        if "id" in attrs:
            if attrs["id"] in self.ids:
                self.duplicate_ids.add(attrs["id"])
            self.ids.add(attrs["id"])
        if tag in ("h1", "h2", "h3"):
            self.headings.append(int(tag[1]))
        if tag in ("script", "summary"):
            self._capture = (tag, [])

    def handle_data(self, data):
        if self._capture:
            self._capture[1].append(data)

    def handle_endtag(self, tag):
        if self._capture and self._capture[0] == tag:
            text = "".join(self._capture[1])
            if tag == "script":
                self.scripts.append((self.attrs("script")[len(self.scripts)], text))
            else:
                self.summaries.append(text)
            self._capture = None

    def data_blocks(self):
        return [text for attrs, text in self.scripts if attrs == {"type": "application/ld+json"}]

    def attrs(self, tag):
        return [attrs for name, attrs in self.elements if name == tag]


def reject_link(path):
    """lstat also exposes Windows junctions on the supported Python 3.10+."""
    try:
        info = path.lstat()
    except FileNotFoundError:
        return
    if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
        raise ValueError(f"Output must not use symlinks or Windows reparse points: {path}")


def output_files(output):
    for parent in (output, *output.parents):
        reject_link(parent)
    if not output.exists():
        return set()
    files = set()
    allowed_dirs = {"assets", "assets/fonts", *(path.rsplit("/", 1)[0] for path, _, _ in documents() if "/" in path)}
    pending = [output]
    while pending:
        for path in pending.pop().iterdir():
            reject_link(path)
            relative = path.relative_to(output).as_posix()
            if path.is_dir():
                if relative not in allowed_dirs:
                    raise ValueError(f"Unexpected output directory: {relative}")
                pending.append(path)
            elif path.is_file():
                files.add(relative)
            else:
                raise ValueError(f"Unexpected output entry: {relative}")
    return files


def validate_structured_data(path, page, canonical, language):
    """One JSON-LD block whose page, software and FAQ entries match the visible page."""
    blocks = page.data_blocks()
    if len(blocks) != 1:
        raise ValueError(f"Expected one structured-data block: {path}")
    try:
        graph = {node["@type"]: node for node in json.loads(blocks[0])["@graph"]}
    except (ValueError, KeyError, TypeError) as error:
        raise ValueError(f"Invalid structured data in {path}: {error}") from None
    required = {"WebSite", "WebPage", "SoftwareApplication", "SoftwareSourceCode", "FAQPage"}
    if set(graph) != required:
        raise ValueError(f"Unexpected structured-data types in {path}: {sorted(graph)}")
    if graph["WebPage"].get("url") != canonical or graph["WebPage"].get("inLanguage") != language:
        raise ValueError(f"Structured data does not describe this page: {path}")
    if graph["SoftwareApplication"].get("url") != BASE_URL:
        raise ValueError(f"Structured data names another application URL: {path}")
    questions = [item.get("name") for item in graph["FAQPage"].get("mainEntity", [])]
    if questions != [summary.strip() for summary in page.summaries]:
        raise ValueError(f"Structured FAQ does not match the visible FAQ: {path}")


def validate_llms(output):
    text = (output / "llms.txt").read_text(encoding="utf-8")
    if not text.startswith("# SuiSuiView\n\n> ") or "${" in text:
        raise ValueError("llms.txt must start with the site title and summary")
    for language in LANGUAGES:
        if f"]({BASE_URL}{route(language)})" not in text:
            raise ValueError(f"llms.txt is missing a language page: {language}")


def validate(output=OUTPUT):
    actual = output_files(output)
    if actual != expected_files():
        raise ValueError(f"Deployment file mismatch; extra={actual - expected_files()}, missing={expected_files() - actual}")
    pages = {}
    for path, language, suffix in documents():
        page_url = BASE_URL + route(language) + suffix
        content = (output / path).read_text(encoding="utf-8")
        page = pages[path] = Page(content)
        if page.attrs("html") != [{"lang": language}]:
            raise ValueError(f"Incorrect document language: {path}")
        if page.headings.count(1) != 1 or page.duplicate_ids:
            raise ValueError(f"Heading or duplicate ID error: {path}")
        if any(b > a + 1 for a, b in zip(page.headings, page.headings[1:])):
            raise ValueError(f"Skipped heading level: {path}")
        if "${" in content or "<title></title>" in content or not page.attrs("title"):
            raise ValueError(f"Unrendered template or missing title: {path}")
        meta = {attrs.get("name", attrs.get("property")): attrs.get("content") for attrs in page.attrs("meta")}
        if not meta.get("description") or not meta.get("viewport") or meta.get("og:url") != page_url:
            raise ValueError(f"Missing or incorrect metadata: {path}")
        canonical = [attrs.get("href") for attrs in page.attrs("link") if attrs.get("rel") == "canonical"]
        if canonical != [page_url]:
            raise ValueError(f"Incorrect canonical URL: {path}")
        alternates = {attrs.get("hreflang"): attrs.get("href") for attrs in page.attrs("link") if attrs.get("rel") == "alternate"}
        expected = {lang: BASE_URL + route(lang) + suffix for lang in LANGUAGES}
        expected["x-default"] = BASE_URL + suffix
        if alternates != expected:
            raise ValueError(f"Incomplete language alternates: {path}")
        for tag, attrs in page.elements:
            # Allowed scripts: the JSON-LD data block and the site's own deferred file, nothing inline.
            allowed_script = tag == "script" and attrs in (
                {"type": "application/ld+json"}, {"src": SITE_SCRIPT, "defer": None},
            )
            if (tag in ("script", "iframe", "object", "embed") and not allowed_script) or any(key.startswith("on") for key in attrs):
                raise ValueError(f"Unexpected active content: {path}")
            if tag == "img":
                image_path = output / unquote(attrs["src"]).removeprefix(BASE_PATH)
                width, height = image_dimensions(image_path)
                decorative_icon = attrs["src"] == BASE_PATH + "assets/icon.png" and attrs.get("alt") == ""
                if (not attrs.get("alt", "").strip() and not decorative_icon) or (attrs.get("width"), attrs.get("height")) != (str(width), str(height)):
                    raise ValueError(f"Missing image text or incorrect dimensions: {path}")
            for key in ("href", "src"):
                if key not in attrs:
                    continue
                url = urlsplit(attrs[key])
                if url.scheme or url.netloc:
                    if url.scheme != "https":
                        raise ValueError(f"Unexpected URL scheme: {attrs[key]}")
                    if key == "src" or (tag == "link" and attrs.get("rel") == "stylesheet"):
                        raise ValueError(f"External page dependency: {attrs[key]}")
                    continue
                if url.path and not url.path.startswith(BASE_PATH):
                    raise ValueError(f"Link escapes project base: {attrs[key]}")
        if suffix:
            # Secondary pages carry no script at all, not even the site's own.
            if page.scripts:
                raise ValueError(f"Unexpected active content: {path}")
        else:
            validate_structured_data(path, page, page_url, language)
        if any("src" in attrs and text.strip() for attrs, text in page.scripts):
            raise ValueError(f"Unexpected active content: {path}")
    for path, page in pages.items():
        for _, attrs in page.elements:
            for key in ("href", "src"):
                url = urlsplit(attrs.get(key, ""))
                if not attrs.get(key) or url.scheme or url.netloc:
                    continue
                target = unquote(url.path).removeprefix(BASE_PATH) if url.path else path
                if not target or target.endswith("/"):
                    target += "index.html"
                if target not in actual:
                    raise ValueError(f"Broken local link in {path}: {attrs[key]}")
                if url.fragment and (target not in pages or unquote(url.fragment) not in pages[target].ids):
                    raise ValueError(f"Broken anchor in {path}: {attrs[key]}")
    sitemap = ET.parse(output / "sitemap.xml")
    urls = {node.text for node in sitemap.findall(".//{http://www.sitemaps.org/schemas/sitemap/0.9}loc")}
    if urls != {BASE_URL + route(language) + suffix for _, language, suffix in documents()}:
        raise ValueError("Sitemap does not match the public language pages")
    validate_llms(output)


def build(output=OUTPUT, assets=None):
    assets = ASSETS if assets is None else assets
    unexpected = output_files(output) - expected_files()
    if unexpected:
        raise ValueError(f"Refusing to overwrite output with unexpected files: {unexpected}")
    locales = load_locales()
    dimensions = {name: image_dimensions(path) for name, path in assets.items()}
    template = Template((SITE / "template.html").read_text(encoding="utf-8"))
    privacy = Template((SITE / "privacy.html").read_text(encoding="utf-8"))
    rendered = {}
    for language, data in locales.items():
        rendered[route(language) + "index.html"] = render_page(language, data, template, dimensions)
        rendered[privacy_route(language) + "index.html"] = render_privacy(language, data, privacy, dimensions)
    (output / "assets").mkdir(parents=True, exist_ok=True)
    for path, content in rendered.items():
        page = output / path
        page.parent.mkdir(parents=True, exist_ok=True)
        page.write_text(content, encoding="utf-8", newline="\n")
    for name, source in assets.items():
        shutil.copyfile(source, output / "assets" / name)
    (output / "assets" / "fonts").mkdir(parents=True, exist_ok=True)
    for name, source in STATIC.items():
        shutil.copyfile(source, output / name)
    sitemap = '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">' + "".join(
        f"<url><loc>{BASE_URL}{route(language)}{suffix}</loc></url>" for _, language, suffix in documents()
    ) + "</urlset>\n"
    (output / "sitemap.xml").write_text(sitemap, encoding="utf-8", newline="\n")
    (output / "llms.txt").write_text(llms_text(locales), encoding="utf-8", newline="\n")
    (output / ".nojekyll").write_bytes(b"")
    validate(output)
    return len(expected_files())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Validate the existing build without changing it")
    args = parser.parse_args()
    if args.check:
        validate()
        print("Site validation passed.")
    else:
        print(f"Built and validated {build()} public files in {OUTPUT}.")
