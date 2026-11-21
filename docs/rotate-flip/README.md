# Rotation and flip pixel evidence

The Leafturn reader ran under a private headless sway instance with a
1200 × 900 Wayland output at 125%. `grim` captured the window after the
compositor had refined each frame.

| Capture | Reader action |
| --- | --- |
| [Filtered 45° turn](rotated.png) | Open the [641 × 481 source](orientation.png) at the default fit, then press **]**. |
| [Flipped nearest](nearest-flipped.png) | Press **H**, then **N**. |
| [Navigator turn](navigator.png) | Press **Shift+]**. |
| [Forced left](forced-left.png) | Open the source with `BookSetting.AutoRotate = "ForcedLeft"` in native settings. |

For the two 45° captures, the view centre was (600, 480) in physical pixels
and the fit scale was 780/481. The comparison inverse-mapped device pixel
centres through that fit, the 45° turn and the horizontal reflection for the
nearest capture. It checked every centre inside both the page and the
canvas. All 671,928 RGB pixels matched in each capture. The filtered oracle
interpolated four texels in linear light before encoding sRGB. The nearest
oracle selected the level-0 texel containing each inverse-mapped centre.

The Windows comparisons for `rotate-manual`, `rotate-auto-left-right` and
`rotate-auto-forced` are tracked in [#80](https://github.com/poipoi300/leafturn/issues/80).
