"""Empaqueta Poro: crea crates/poro-setup/payload.bin con los archivos de target/release."""
import os, struct, sys, zlib
root = os.path.dirname(os.path.abspath(__file__))
rel = os.path.join(root, "target", "release")
runtime = os.path.join(root, "vendor", "runtime")  # onnxruntime.dll (ver README)
exes = ["poro.exe", "poro-settings.exe", "poro-hub.exe"]
dlls = ["onnxruntime.dll"]
items = [(f, os.path.join(rel, f)) for f in exes] + [(f, os.path.join(runtime, f)) for f in dlls]
# Los tres modelos del detector de voz (openWakeWord) van a `wakeword\` junto al exe.
for n in sorted(os.listdir(os.path.join(root, "wakeword"))):
    if n.endswith((".onnx", ".bin")):
        items.append(("wakeword/" + n, os.path.join(root, "wakeword", n)))
out = bytearray()
for name, full in items:
    raw = open(full, "rb").read()
    comp = zlib.compress(raw, 9)
    nb = name.encode()
    out += struct.pack("<H", len(nb)) + nb + struct.pack("<QQ", len(raw), len(comp)) + comp
open(os.path.join(root, "crates", "poro-setup", "payload.bin"), "wb").write(out)
print(len(items), "archivos,", len(out) // 1024 // 1024, "MB")
