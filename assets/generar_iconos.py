"""Genera assets/poro.png, poro.ico y los iconos BGRA de la bandeja a partir del logo.
El archivo poro.res que se enlaza en los .exe sale de `rc /fo poro.res poro.rc` (poro.rc apunta a poro.ico);
el .res que escribe este script es equivalente, pero el versionado es el de rc."""
import io, struct, sys
from PIL import Image, ImageDraw, ImageEnhance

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

# Bandeja: 32x32 BGRA; el estado "sin grabar" va en grises y atenuado.
t = circle(im, 32)
def bgra(img):
    return b"".join(bytes((b, g, r, a)) for r, g, b, a in img.getdata())
open(f"{out}/tray_on.bgra", "wb").write(bgra(t))
rgb = ImageEnhance.Color(t.convert("RGB")).enhance(0.0)
rgb = ImageEnhance.Brightness(rgb).enhance(0.6).convert("RGBA")
rgb.putalpha(t.getchannel("A"))
open(f"{out}/tray_off.bgra", "wb").write(bgra(rgb))
print("ok", len(res))
