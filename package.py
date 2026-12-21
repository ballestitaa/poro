"""Empaqueta Poro: crea crates/poro-setup/payload.bin con los archivos de target/release."""
import os, struct, sys, zlib
root = os.path.dirname(os.path.abspath(__file__))
rel = os.path.join(root, "target", "release")
runtime = os.path.join(root, "vendor", "runtime")  # DLLs de Vosk y modelo (ver README)
exes = ["poro.exe", "poro-settings.exe", "poro-player.exe"]
dlls = ["libvosk.dll", "libgcc_s_seh-1.dll", "libstdc++-6.dll", "libwinpthread-1.dll"]
items = [(f, os.path.join(rel, f)) for f in exes] + [(f, os.path.join(runtime, f)) for f in dlls]
model = os.path.join(runtime, "model")
rel = runtime
for d, _, names in os.walk(model):
    for n in names:
        full = os.path.join(d, n)
        items.append((os.path.relpath(full, rel).replace("\\", "/"), full))
out = bytearray()
for name, full in items:
    raw = open(full, "rb").read()
    comp = zlib.compress(raw, 9)
    nb = name.encode()
    out += struct.pack("<H", len(nb)) + nb + struct.pack("<QQ", len(raw), len(comp)) + comp
open(os.path.join(root, "crates", "poro-setup", "payload.bin"), "wb").write(out)
print(len(items), "archivos,", len(out) // 1024 // 1024, "MB")
