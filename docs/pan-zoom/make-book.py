from PIL import Image, ImageDraw
import sys, pathlib
out = pathlib.Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True)
for n in (1, 2):
    im = Image.new("RGB", (1800, 2600), (240, 240, 240))
    d = ImageDraw.Draw(im)
    for gx in range(0, 1800, 200):
        for gy in range(0, 2600, 200):
            c = ((gx * 7 + gy * 3 + n * 50) % 200 + 40, (gx * 3 + gy * 5) % 200 + 40, (gx + gy * 2) % 200 + 40)
            d.rectangle([gx, gy, gx + 199, gy + 199], fill=c, outline=(0, 0, 0))
            d.text((gx + 10, gy + 10), f"{gx//200},{gy//200}", fill=(255, 255, 255))
    im.save(out / f"p{n}.png")
