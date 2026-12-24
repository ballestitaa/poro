"""Genera assets/poro.png y poro.ico a partir del logo.
El archivo poro.res que se enlaza en los .exe sale de `rc /fo poro.res poro.rc` (poro.rc apunta a poro.ico);
el .res que escribe este script es equivalente, pero el versionado es el de rc."""
import io, struct, sys
from PIL import Image, ImageDraw

src, out = sys.argv[1], sys.argv[2]
im = Image.open(src).convert("RGB")
w, h = im.size
# Recorta el cuadro azul (sin el margen blanco de la imagen).
m = int(w * 0.0565)
im = im.crop((m, m, w - m, h - m))

def circle(img, size):
    big = img.resize((size * 4, size * 4), Image.LANCZOS)
    mask = Image.new("L", big.size, 0)
    ImageDraw.Draw(mask).ellipse((0, 0, big.size[0] - 1, big.size[1] - 1), fill=255)
    mask = mask.resize((size, size), Image.LANCZOS)
    r = img.resize((size, size), Image.LANCZOS).convert("RGBA")
    r.putalpha(mask)
    return r

full = circle(im, 256)
full.save(f"{out}/poro.png", optimize=True)

sizes = [16, 24, 32, 48, 64, 128, 256]
pngs = []
for s in sizes:
    b = io.BytesIO()
    circle(im, s).save(b, "PNG")
    pngs.append((s, b.getvalue()))

# poro.ico
ico = struct.pack("<HHH", 0, 1, len(pngs))
off = 6 + 16 * len(pngs)
body = b""
for s, d in pngs:
    ico += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(d), off + len(body))
    body += d
open(f"{out}/poro.ico", "wb").write(ico + body)

# poro.res (RT_ICON = 3, RT_GROUP_ICON = 14); el grupo es el recurso 1 y da el icono del .exe.
def entry(rtype, rid, data):
    hdr = struct.pack("<II", len(data), 32)
    hdr += struct.pack("<HHHH", 0xFFFF, rtype, 0xFFFF, rid)
    hdr += struct.pack("<IHHII", 0, 0x1030, 0x0409, 0, 0)
    pad = (-len(data)) % 4
    return hdr + data + b"\0" * pad

res = struct.pack("<II", 0, 32) + struct.pack("<HHHH", 0xFFFF, 0, 0xFFFF, 0) + struct.pack("<IHHII", 0, 0, 0, 0, 0)
grp = struct.pack("<HHH", 0, 1, len(pngs))
for i, (s, d) in enumerate(pngs, start=1):
    res += entry(3, i, d)
    grp += struct.pack("<BBBBHHIH", s % 256, s % 256, 0, 0, 1, 32, len(d), i)
res += entry(14, 1, grp)
open(f"{out}/poro.res", "wb").write(res)
print("ok", len(res))
