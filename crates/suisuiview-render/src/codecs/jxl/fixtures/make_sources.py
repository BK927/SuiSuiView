"""Write synthetic PNG/APNG sources for the JPEG XL fixtures.

Every image has an unambiguous orientation marker (a red block in the
top-left corner, a blue block in the top-right) so a decoder that rotates
twice, or not at all, is visible in a pixel check.
"""
import sys
from pathlib import Path

import numpy as np
from PIL import Image

out = Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)
W, H = 320, 200


def base_rgb():
    y, x = np.mgrid[0:H, 0:W]
    img = np.zeros((H, W, 3), np.uint8)
    img[..., 0] = (x * 255 // (W - 1)).astype(np.uint8)
    img[..., 1] = (y * 255 // (H - 1)).astype(np.uint8)
    img[..., 2] = 96
    img[0:40, 0:60] = (255, 0, 0)      # top-left marker: red
    img[0:40, W - 60:W] = (0, 0, 255)  # top-right marker: blue
    return img


rgb = base_rgb()
Image.fromarray(rgb).save(out / "plain.png")

# Alpha: opaque left half, 50% alpha band, fully transparent right edge.
rgba = np.dstack([rgb, np.full((H, W), 255, np.uint8)])
rgba[:, W // 2:W - 40, 3] = 128
rgba[:, W - 40:, 3] = 0
Image.fromarray(rgba, "RGBA").save(out / "alpha.png")

# Orientation 6 (rotate 90 CW to display) stored in an eXIf chunk. The stored
# pixels are the display image rotated 90 CCW, so the decoded, oriented result
# must equal plain.png.
stored = np.rot90(rgb, k=1).copy()
exif = Image.Exif()
exif[0x0112] = 6
Image.fromarray(stored).save(out / "orient6.png", exif=exif.tobytes())

# Animation: three frames with a moving marker.
frames = []
for i in range(3):
    f = rgb.copy()
    f[H // 2 - 10:H // 2 + 10, 40 + i * 80:60 + i * 80] = (255, 255, 255)
    frames.append(Image.fromarray(f))
frames[0].save(out / "anim.png", save_all=True, append_images=frames[1:], duration=200, loop=0)
print("wrote", sorted(p.name for p in out.iterdir()))
