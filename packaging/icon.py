"""Draws the app's mark as packaging/app.ico (needs Pillow)."""
import pathlib
from PIL import Image, ImageDraw
S = 1024
im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
d = ImageDraw.Draw(im)
d.rounded_rectangle((0, 0, S - 1, S - 1), S * 0.2, fill=(10, 10, 11, 255))
for tip in (7, 30):
    k = S / 64
    d.polygon([(tip * k, 32 * k), ((tip + 24) * k, 14 * k), ((tip + 24) * k, 50 * k)], fill=(255, 90, 38, 255))
im.resize((256, 256), Image.LANCZOS).save(
    pathlib.Path(__file__).with_name("app.ico"),
    sizes=[(n, n) for n in (16, 20, 24, 32, 48, 64, 128, 256)])
