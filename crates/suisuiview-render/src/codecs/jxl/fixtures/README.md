Test files for `worker/jxl/fixture_tests.rs`, generated from synthetic images
(`make_sources.py`, Pillow and NumPy) with `cjxl` 0.13.0 from libjxl; no
third-party image content. Every image is 320x200 (red block top-left, blue
block top-right, R = x and G = y ramps, B = 96):

- `lossy_xyb.jxl`: VarDCT, `-d 1`.
- `alpha_lossless.jxl`: lossless RGBA; alpha 255 on the left half, 128 up to
  the last 40 columns, 0 there.
- `p3_enum.jxl`: lossless, enum color encoding D65 / P3 primaries / sRGB
  transfer, no ICC profile.
- `orient6.jxl`: lossless, stored 200x320 with codestream orientation 6.
- `hdr_pq.jxl`: lossless, Rec.2100 primaries, PQ transfer, intensity target
  1000 nits.
- `anim3.jxl`: three 200 ms frames; a white bar moves from x 40 to 120 to 200.
- `jpeg_recompressed.jxl`: lossless JPEG recompression of a JPEG of the
  source, with reconstruction data.
