# Plugins

A plugin adds something to SuiSuiView without changing SuiSuiView. It is a folder
with a `plugin.json` that says **what it contributes** and **which program does
it**. This page is the contract for authors, for `"protocol": "1"`.

If you have a command-line tool that reads a folder of images and writes changed
images to another folder, you need nothing but a `plugin.json`:
[suisuiview-mangajanai](https://github.com/BK927/suisuiview-mangajanai) is a
complete example to copy.

## What a plugin can contribute

| `contributes` | For | The program |
| --- | --- | --- |
| `pageTools` | Changing pages, for example an upscaler | Started for a few pages, then ends |
| `sources` | Opening books: file types SuiSuiView cannot read, or a remote place | Stays while it is used |
| `catalogs` | Book lists of a source to pick from. The app draws them; you supply titles, covers and filters | Stays while it is used |
| `actions` | Buttons in the settings, for example "Log in" | Stays while it is used |
| `settings` | Options the user can change | Stays while it is used |

A plugin that is not used costs nothing: no program runs, and with no plugin
turned on not even the folder is read.

## Who decides what

| | Decides |
| --- | --- |
| **Your `plugin.json`** | What is contributed, how the program is started, which scales a page tool can make |
| **SuiSuiView** | When something is needed: which pages, when, and which of your scales |
| **Your program** | The result |
| **The user** | Which program file is started, and whether the plugin is on |

While a page tool is on, neither the waiting page nor its result is passed
through a built-in upscaler: plain enlargement stands in until the result is
ready, and a built-in upscaler takes over only if the tool pauses. What the user
sees is your tool's work, only resized to fit the window.

## A complete page tool

```json
{
  "id": "my-upscaler",
  "name": "My Upscaler",
  "version": "1.0.0",
  "protocol": "1",
  "description": {
    "en": "Sharpens scanned manga.",
    "ko": "스캔한 만화를 선명하게 만듭니다."
  },
  "homepage": "https://example.com/my-upscaler",
  "program": "my-upscaler.exe",
  "contributes": {
    "pageTools": [
      {
        "id": "upscale",
        "kind": "upscale",
        "scales": [2, 4],
        "run": ["-i", "{in}", "-o", "{out}", "-s", "{scale}"]
      }
    ]
  },
  "permissions": { "network": [] }
}
```

### The plugin

| Field | Required | Meaning |
| --- | --- | --- |
| `id` | yes | Your own name: `a-z`, `0-9`, `.`, `_`, `-`, up to 64 characters, starting and ending with a letter or digit, without two dots in a row. Adding a plugin with the same `id` replaces the earlier one |
| `name` | yes | Shown to the user. One text, or one per language |
| `version` | yes | Your version, for example `1.0.0` |
| `protocol` | yes | `"1"` |
| `description` | no | What it does, up to 600 characters |
| `homepage` | with `program` | Where users get the plugin or its program. Must start with `https://` |
| `command` | one of the two | A program **inside the plugin folder**, as a relative path |
| `args` | no | Arguments for `command` when it is started for sources, catalogs and actions |
| `program` | one of the two | File name of a program **the user installs**. Only for page tools |
| `setup` | no | Arguments that make `program` get ready, for example by downloading models |
| `contributes` | yes | See above |
| `permissions` | no | What the plugin says it uses. Shown to the user, not enforced |
| `contentWarning` | no | `true` hides catalog thumbnails until the user shows them |

Fields SuiSuiView does not know are ignored, and named when the plugin is added,
so a typing mistake does not go unnoticed.

### A page tool

| Field | Required | Meaning |
| --- | --- | --- |
| `id` | yes | A short name: `a-z`, `0-9`, `_`, `-`, up to 32 characters |
| `title` | no | Shown instead of the plugin's name |
| `kind` | yes | `upscale`, the only kind so far |
| `scales` | yes | The scales it can make, smallest first: whole numbers from 2 to 8 |
| `run` | yes | The arguments, one per entry, up to 64 |

| In `run` | Becomes |
| --- | --- |
| `{in}` | The folder with the pages. Required |
| `{out}` | The empty folder for the results. Required |
| `{scale}` | The scale for this run, for example `4`. Required if `scales` has more than one entry |

- Each entry reaches the program as one argument, even if the folder name has
  spaces. Do not add quotes.
- A placeholder may be part of an entry: `"--output={out}"`.
- No shell is involved, so `|`, `>`, `&&` and `%NAME%` have no meaning.

## Scales

1. SuiSuiView works out how much larger than its own size a page is shown. Pages
   that need less than 1.1x (the user can change this) are not sent.
2. It asks for the **smallest scale in `scales` that is large enough** (a
   shortfall of 1% does not count). If none is, it asks for the largest one.
3. If the result would not fit the graphics card or the 256 MB limit, or your tool
   returned nothing usable for the page at that scale, it asks for the next
   smaller one.
4. The result is reduced to the size on screen. If the page is shown even larger
   than your largest scale, the rest is a plain enlargement.

With `"scales": [2, 4]`:

| Page shown at | Asked for | Then |
| --- | --- | --- |
| 1.0x | nothing | |
| 1.5x | 2 | reduced |
| 2.0x | 2 | shown as it is |
| 3.0x | 4 | reduced |
| 5.0x | 4 | plain enlargement for the rest |

When the window grows and a page needs a larger scale, the picture made before
stays on screen until the new one is ready.

List only scales your tool really makes well. If it has one 2x model, write
`"scales": [2]` and leave `{scale}` out.

## A run of a page tool

1. `{in}` holds one to four pages named `000.png`, `001.png` and so on: 8-bit
   grayscale or RGB, with an alpha channel only if the page is transparent.
2. SuiSuiView starts the program. Its working folder is a temporary one.
3. For each page, write one image to `{out}` with the same name before the
   extension: `000.png`, `000.jpg` or `000.webp`.
4. **Each result must be the page times the requested scale**, within 2 pixels
   per side. A 700 x 1000 page at scale 4 is 2800 x 4000.
5. A transparent page must come back with transparency. A grayscale page is shown
   in grayscale, also if your file is RGB.
6. Exit when you are done. A finished PNG is shown while the program still works
   on the next page, so write each result as soon as you have it, the pages in
   order, and do not change it afterwards. Other formats are read after the
   program has ended. Once SuiSuiView has read a PNG for every page, the program
   has about one second left to end.

All pages in a run use the same scale. If one result is missing or wrong, only
that page keeps its normal look.

Your program must also cope with this:

- **It is started again for every run.** The page on screen comes alone, the
  following ones up to four at a time. Fast start-up matters more than speed over
  hundreds of pages.
- **It can be stopped at any time**, for example when the user turns the page.
  Everything it started is stopped with it. Do not leave files outside the two
  folders that need tidying up.
- **It has two minutes per run.** After that it counts as hung.
- **It must not ask questions.** There is no window and no input.
- The folders are deleted right after the run.

The exit code is not checked, only the results. If no page came back, SuiSuiView
shows the last line your program printed, so make that line say what went wrong.
The pages of a failed run are tried again one by one, so a single difficult page
does not cost the others. After three failed runs of a single page in a row the
tool is paused and the user is told.

### Making it fast

SuiSuiView prepares the pages of the next turn while the current one is read, for
every upscaler. If your program needs less time for a page than the user takes to
read it, they rarely wait. Otherwise they see a plain enlargement first and your
picture later. What helps most:

- **Write PNG, with fast compression.** The files are read once and deleted, so
  their size hardly matters, and only a PNG is shown before the whole run ends.
  With one 1000 x 1500 grayscale page at scale 4, MangaJaNai's picture was on
  screen after about 2.6 seconds as PNG and 5 seconds as WebP. If your program has
  an option for the format, set it in `run`: `"--format", "png"`.
- **Start quickly.** The program starts again for every run, so load only the
  model this run needs, and check for updates somewhere else.
- **Finish the pages in order**, `000` first. It is the one the user sees next.
- **Offer a small scale too.** With only `4` in `scales`, a page shown at 1.5x
  costs as much as one shown at 4x.

The time shown when a plugin is added is for a small page (256 x 384). Real pages
take longer, so try your program on a page of the size people read.

### Setup

Some programs need a download before their first use. With `setup`, when every
scale fails on the first check, SuiSuiView asks to run one-time setup with a
**Start setup** button that runs your program with these arguments in a visible
console window, and checks again automatically when it ends. Nothing is
downloaded without that click.

## How users add it

1. They drop `plugin.json`, or the folder it is in, on the SuiSuiView window.
2. SuiSuiView looks for your `program` in the same folder and one folder below.
   If you put `plugin.json` into your own download, users never have to look for
   anything.
3. One window shows what the plugin is, with the program and exact command under
   **Details**. **Add** checks a small generated page through every entry in
   `scales`, adds the plugin and turns it on.

A plugin with a `command` is copied with its whole folder, which must be named
like its `id`. One with a `program` is only its `plugin.json`; the program stays
where the user put it.

A new version replaces the whole folder. Only `settings.json`, the options the user
chose, is kept, so a program must not store anything else there.

## Sources, catalogs and actions

These talk to one long-running program over its standard input and output, with
JSON-RPC 2.0 messages. `suisuiview-cli --plugin-check <plugin-dir>` checks a
plugin folder, its handshake, and on request one book (`--open <source> <locator>`)
or catalog (`--catalog <id>`, with `--search <text>` to try a search). Only the
messages of catalogs are described here yet; please
[open an issue](https://github.com/BK927/SuiSuiView/issues) if you want to write
such a plugin.

SuiSuiView ends the program after about five minutes without a request, and when
the user changes one of its settings. The next request starts it again. Cursors,
locators and thumbnail references must therefore mean the same to a program that
was just started.

## A catalog

SuiSuiView draws the list, remembers what the user has read, and handles the
keyboard. Your program says what can be searched and filtered, and supplies the
items. Everything marked optional can be left out, and the list then simply has
no such part.

### What can be chosen

Asked when the list opens and when the user refreshes it.

**`catalog/describe` parameters**

```json
{ "catalogId": "all" }
```

**`catalog/describe` result**

```json
{
  "search": { "placeholder": "Title or author" },
  "filters": [
    {
      "id": "sort",
      "label": "Sort",
      "style": "tabs",
      "default": "new",
      "options": [
        { "id": "new", "label": "New" },
        { "id": "popular", "label": "Popular" }
      ]
    },
    {
      "id": "kind",
      "label": "Kind",
      "options": [
        { "id": "any", "label": "All" },
        { "id": "color", "label": "Full color" }
      ]
    }
  ]
}
```

| Field | Required | Meaning |
| --- | --- | --- |
| `search` | no | Shows a search field. `placeholder` is the text in it while it is empty. Without `search` there is no field and you never receive a `query` |
| `filters` | no | Groups of options. One option of each group is always chosen |
| `id`, `label` | yes | What you receive, and what the user reads |
| `options` | yes | At least one. More than eight become a drop-down |
| `default` | no | The option chosen at first. Otherwise the first one |
| `style` | no | `"tabs"` shows the group as tabs beside the name of the list, without its `label`. Only for one group; if your plugin has several lists or the window is narrow, it stands with the other filters |

### The items

Asked for the first page, for more about one screen before the user reaches the
end, and again from the start when a filter or the search changes, even while an
earlier request is not answered yet.

**`catalog/list` parameters**

```json
{
  "catalogId": "all",
  "filters": { "sort": "new", "kind": "any" },
  "query": "cat",
  "cursor": null
}
```

- `query` is there only while the user searches: the text without spaces around
  it, never empty. Without it, list everything.
- The filters stay chosen during a search. If your search cannot be combined with
  a filter, ignore the filter.
- `cursor` is `null` for the first page, then the `nextCursor` of the page before.
  It always comes back with the same `query` and `filters`.

**`catalog/list` result**

```json
{
  "items": [
    {
      "locator": "books/1024",
      "title": "The Cat's Bookshop, Volume 3",
      "author": "Kim Haneul",
      "time": "2 hours ago",
      "subtitle": "Comic, 12 comments",
      "pageCountHint": 23,
      "thumbnail": "covers/1024",
      "badges": [{ "label": "New", "highlight": true }, "Full color"]
    }
  ],
  "nextCursor": { "page": 2 }
}
```

| Field | Required | Meaning |
| --- | --- | --- |
| `items` | yes | At most 500 per page. Without a `locator` an item is left out |
| `locator` | yes | What your source opens. Keep it the same for the same book: the reading position belongs to it |
| `title` | yes | Shown in up to two lines |
| `author`, `time`, `subtitle` | no | Shown as you write them |
| `pageCountHint` | no | Number of pages |
| `thumbnail` | no | Any text that tells you which picture is meant |
| `badges` | no | Up to three short labels on the cover. Text, or an object with `highlight` for the one that should stand out |
| `nextCursor` | no | Anything you like that still works after your program was started again. `null` or missing at the end of the list |

### The pictures

Asked only for items on the screen, several at a time.

**`catalog/readThumbnail` parameters**

```json
{ "ref": "covers/1024" }
```

The result is an attachment, like a page of a source, with the image file: JPEG,
PNG or WebP. Upright covers
fill their place, about 7 wide to 10 high, and may lose a little at the sides.
Pictures that are much wider are shown whole. About 420 pixels on the long side
are enough.

### Your own look

Everything here is optional. Without it the list shows covers in the colours of
SuiSuiView.

**`catalog/describe` result with a look**

```json
{
  "color": "#40BEA0",
  "view": "board",
  "columns": [{ "id": "votes", "label": "Votes" }],
  "buttons": [{ "id": "like", "label": "Recommend" }],
  "filters": []
}
```

| Field | Meaning |
| --- | --- |
| `color` | `#RRGGBB`. Marks the open tab, the chosen filter and what the user has read. A colour too dark to be seen is shown lighter |
| `view` | How the items look at first. `"covers"`: covers with titles. `"board"`: lines with columns, and the chosen item beside them. `"gallery"`: pictures in their own shape, with the title under the pointer |
| `columns` | Up to three columns of a board, beside author and time |
| `buttons` | Up to four things your program can do with an item, shown beside it on a board and in its right-click menu everywhere |

An item can carry more for these views:

| Field | Meaning |
| --- | --- |
| `description` | A few sentences, shown on a board and in a banner |
| `tags` | Short words below the description |
| `category` | `{ "label": "Short story", "color": "#40BEA0" }`, at the start of a line on a board |
| `comments` | A number after the title on a board |
| `values` | The columns of a board: `{ "votes": "148" }` |
| `picture` | A wide picture behind a banner, asked for like a `thumbnail` |
| `thumbnailSize` | `[width, height]` of the thumbnail. A gallery needs it to place a picture before it has arrived |

### A front page

The first page of `catalog/list` can put sections above its items. To have a front
page only on one tab, send `sections` only when that tab is chosen.

**`catalog/list` result with sections**

```json
{
  "sections": [
    {
      "type": "banner",
      "items": [
        {
          "locator": "books/7",
          "title": "Letters from Across the Sea",
          "description": "An island postman finds a letter that belongs to nobody.",
          "thumbnail": "covers/7",
          "picture": "wide/7"
        }
      ]
    },
    { "type": "continue", "title": "Continue reading" },
    {
      "type": "ranking",
      "title": "Popular this week",
      "items": [{ "locator": "books/9", "title": "Winter Train", "thumbnail": "covers/9" }],
      "more": { "sort": "popular" }
    }
  ],
  "itemsTitle": "New books",
  "items": [{ "locator": "books/1024", "title": "The Cat's Bookshop, Volume 3" }],
  "nextCursor": null
}
```

| `type` | Shows |
| --- | --- |
| `banner` | One item over the whole width |
| `continue` | What the user has begun to read from your plugin. SuiSuiView fills it from its own records; you do not learn what is in it, and it is left out while there is nothing |
| `ranking` | Items in a line, numbered from 1 |
| `row` | Items in a line |

`more` names the filters that show the whole section; the user then gets a "Show
all" link. A `type` that the user's version does not know is skipped, and versions
before 1.2.7 show only `items`, so put what matters there as well.

### Your buttons

**`catalog/runButton` parameters**

```json
{ "catalogId": "all", "buttonId": "like", "locator": "books/1024" }
```

**`catalog/runButton` result**

```json
{ "message": "Recommended", "refresh": false }
```

Both fields are optional. `message` is shown for a moment. `refresh` asks for the
list again, for example after an item was removed. The list then starts again
from its first page, so leave it out if nothing in the list changed. Answer with
an error if it did not work; its text is shown to the user.

## Versions

Protocol 1 will keep its meaning. New optional fields may be added; a change that
could break a plugin gets a new number, and a SuiSuiView that is too old for a
plugin says so.

Page tools, `program`, `setup`, `description` and `homepage` need SuiSuiView
1.2.7 or later. `search`, `style`, `badges`, the look, the sections and the buttons
of catalogs work from 1.2.7 on; earlier versions ignore them.

## Share it

Put the plugin in a repository with a few lines on how to install it, and
[open an issue](https://github.com/BK927/SuiSuiView/issues) to have it listed in
the README. Say it clearly if the tool or its models have license limits, such as
non-commercial use only.
