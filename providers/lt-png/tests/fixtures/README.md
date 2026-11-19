# PNG fixtures

`rgba-41-adam7.png` and `rgba-64-adam7.png` hold the pixel pattern of
`rgba()` in `src/tests.rs` at 41×19 and 64×48, Adam7-interlaced. The `png`
crate cannot write interlaced images, so they were produced from a
non-interlaced encode with ImageMagick 7.1.2-35:

```sh
magick in.png -define png:color-type=6 -interlace PNG rgba-41-adam7.png
```

Licence: CC0-1.0 (generated test data).
