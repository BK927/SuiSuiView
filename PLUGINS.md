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

While a page tool is on, its picture is not passed through another upscaler. What
the user sees is your tool's work, only resized to fit the window.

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
| `id` | yes | Your own name: `a-z`, `0-9`, `.`, `_`, `-`, up to 64 characters. Adding a plugin with the same `id` replaces the earlier one |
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
6. Exit when you are done. Results are read after the program has ended.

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
After three failed runs in a row the tool is paused and the user is told.

### Setup

Some tools need a download before their first use. With `setup`, a user whose
test failed gets a button that runs your program with these arguments in a
visible console window, and the test is repeated when it ends. Nothing is
downloaded without that click.

## How users add it

1. They drop `plugin.json`, or the folder it is in, on the SuiSuiView window.
2. SuiSuiView looks for your `program` in the same folder and one folder below.
   If you put `plugin.json` into your own download, users never have to look for
   anything.
3. One window shows what the plugin is, which program is started and the exact
   command. **Test and turn on** runs a small generated page through every entry
   in `scales` and turns the plugin on.

A plugin with a `command` is copied with its whole folder, which must be named
like its `id`. One with a `program` is only its `plugin.json`; the program stays
where the user put it.

## Sources, catalogs and actions

These talk to one long-running program over its standard input and output, with
JSON-RPC 2.0 messages. `suisuiview-cli --plugin-check <plugin-dir>` checks a
plugin folder, its handshake, and on request one book or catalog. The messages
are not described here yet; please
[open an issue](https://github.com/BK927/SuiSuiView/issues) if you want to write
such a plugin.

## Versions

Protocol 1 will keep its meaning. New optional fields may be added; a change that
could break a plugin gets a new number, and a SuiSuiView that is too old for a
plugin says so.

Page tools, `program`, `setup`, `description` and `homepage` need SuiSuiView
1.2.7 or later.

## Share it

Put the plugin in a repository with a few lines on how to install it, and
[open an issue](https://github.com/BK927/SuiSuiView/issues) to have it listed in
the README. Say it clearly if the tool or its models have license limits, such as
non-commercial use only.
