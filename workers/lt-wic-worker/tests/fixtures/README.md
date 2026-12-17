# JPEG XR fixture

`rgba-17x19.jxr` is a lossless RGBA pattern generated with imagecodecs
2026.11.11. The non-square size and varying alpha exercise row packing,
channel order, and straight alpha.

```python
from pathlib import Path

import imagecodecs
import numpy as np

y, x = np.indices((19, 17))
rgba = np.stack([32 + 3 * x, 96 + 2 * y, 160 - x - y, 128 + 2 * x + y], axis=-1)
rgba = rgba.astype(np.uint8)
encoded = imagecodecs.jpegxr_encode(rgba, level=1.0)
assert np.array_equal(imagecodecs.jpegxr_decode(encoded), rgba)
Path("rgba-17x19.jxr").write_bytes(encoded)
```
