# Public introduction site

The four language pages and their privacy-policy pages (`privacy/`, the URL
the Microsoft Store listing needs) are generated from two HTML templates, local
CSS and complete language files. Python 3.10 or later is enough; no packages
are needed. Locale text is escaped; the only markup it may carry is
`[label](https://...)`, and only in the privacy policy. Privacy pages carry no
script. When what the app stores or sends changes, update the privacy copy in
all four locales together with the README data section.

```text
python -m unittest discover -s site -p "test_*.py"
python site/build.py
python site/build.py --check
```

The output is `site/_build/`, which is ignored by Git. The public URL is
`https://bk927.github.io/SuiSuiView/`; root-relative paths intentionally include
the GitHub Pages project name. For local browser review, serve the output under
that same `/SuiSuiView/` path.

`build.py` copies only the named screenshots, the three `proof-*.png` upscaler
strips, the `social.jpg` link preview, the icon, the self-hosted display font with its OFL licence
(`assets/site/fonts/`) and the site's own `style.css` and `site.js`. It never
copies a repository directory wholesale. Validation rejects extra deployed
files, missing assets, broken local links and anchors, incorrect language
metadata and image dimensions, external page dependencies, and active content.
Two `<script>` elements are allowed: the site's own deferred `assets/site.js`
(no inline code; the page works without it) and the generated Schema.org
JSON-LD data block, which must describe the same page and repeat exactly the
visible FAQ questions, so search and AI summaries cannot drift from the page.
The build also writes `llms.txt` from the English copy for language-model
crawlers. Existing unexpected output files, symlinks and Windows junctions stop
the build before any output is written; the build never deletes them. All
locale files must have the same content structure.

The `proof-*.png` strips are crops of real app captures of *Give My Regards to
Black Jack* vol. 1 (Shuho Sato's free-use terms). Every page must show the
credit next to them, worded exactly as the terms require: 「ブラックジャックによろしく」
「佐藤秀峰」 on the Japanese page, "Give My Regards to Black Jack" "SHUHO SATO"
elsewhere. Do not crop, resample or replace them with generated images; any new
comparison must be a new capture of the same page area for every method.

The six app screenshots (`custom-*.webp`, `reading-*.webp`) are crops of real
captures of the same book, cut to what each caption names and never resampled.
Settings, bookmark and quick-pick crops are lossless WebP; the two-page and
vertical views, which the app shows downscaled, are lossy WebP. Each group of
screenshots carries the same credit line. `social.jpg` is the two-page capture
scaled to 1200 px for link previews. The build reads PNG, WebP and JPEG sizes
from the file headers.

The Pages workflow runs these checks before uploading the generated directory.
Only changes to the site, its public images, icon or workflow on `main`, and
manual runs, trigger it. The deployment job runs only from `main`.

When release availability changes, update every locale together. Keep the
free GitHub route visible when adding a paid Store route. Add executable or
Store links only after the corresponding release is publicly available.
