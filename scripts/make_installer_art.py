"""Draw the MSI dialogs' page bitmaps from the app icon (first-party artwork).

Run with Pillow 11.3.0, as CI's packaging tests do:
    uv run --no-project --with pillow==11.3.0 python scripts/make_installer_art.py
It rewrites the bitmaps in assets/installer/, which build_msi.py embeds:

- band.bmp: the 370 x 52 installer-unit header band, white with the app
  icon at the right and a light rule along the bottom.
- white.bmp: plain white, stretched over the rest of the page around any
  progress bar or list box (a bitmap painted over those would hide them).

Windows Installer stretches a bitmap to its control, so the band is drawn
for 150 % scaling (2 px per unit).
"""
from __future__ import annotations

from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
PX_PER_UNIT = 2
BAND_WIDTH, BAND_HEIGHT = 370, 52  # installer units, as in build_msi.py
ICON_SIZE, ICON_RIGHT, ICON_TOP = 32, 20, 10  # installer units
WHITE, RULE = (255, 255, 255), (223, 223, 223)


def band() -> Image.Image:
    width, height = BAND_WIDTH * PX_PER_UNIT, BAND_HEIGHT * PX_PER_UNIT
    image = Image.new('RGB', (width, height), WHITE)
    ImageDraw.Draw(image).rectangle((0, height - 2, width, height), fill=RULE)
    size = ICON_SIZE * PX_PER_UNIT
    icon = Image.open(ROOT / 'assets/app-icon.png').convert('RGBA').resize((size, size), Image.Resampling.LANCZOS)
    image.paste(icon, (width - (ICON_RIGHT + ICON_SIZE) * PX_PER_UNIT, ICON_TOP * PX_PER_UNIT), icon)
    return image


def main() -> None:
    out = ROOT / 'assets/installer'
    out.mkdir(parents=True, exist_ok=True)
    band().save(out / 'band.bmp')
    Image.new('RGB', (8, 8), WHITE).save(out / 'white.bmp')


if __name__ == '__main__':
    main()
