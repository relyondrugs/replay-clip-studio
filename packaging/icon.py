"""Draws the app's mark as packaging/app.ico and packaging/logo.png (needs Pillow).
examples/support/look.rs draws the same shapes: a letter R with a rewind arrow."""
import pathlib
from PIL import Image, ImageDraw
S = 2048
WHITE, ORANGE = (244, 242, 238, 255), (255, 90, 38, 255)
im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
d = ImageDraw.Draw(im)
d.rounded_rectangle((0, 0, S - 1, S - 1), S * 0.2, fill=(10, 10, 11, 255))
k = S * 0.66 / 160
at = lambda x, y: (S / 2 + (x - 69) * k, S / 2 + (y - 80) * k)
d.rectangle((*at(0, 0), *at(77, 112)), fill=WHITE)
d.ellipse((*at(21, 0), *at(133, 112)), fill=WHITE)
d.rectangle((*at(0, 0), *at(42, 160)), fill=WHITE)
d.polygon([at(58, 110), at(104, 106), at(138, 160), at(90, 160)], fill=WHITE)
d.polygon([at(36, 57), at(87, 28), at(87, 86)], fill=ORANGE)
here = pathlib.Path(__file__)
small = im.resize((256, 256), Image.LANCZOS)
small.save(here.with_name("logo.png"))
sizes = [16, 20, 24, 32, 48, 64, 128, 256]
small.save(here.with_name("app.ico"), sizes=[(n, n) for n in sizes],
           append_images=[im.resize((n, n), Image.LANCZOS) for n in sizes[:-1]])
