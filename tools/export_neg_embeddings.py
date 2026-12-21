"""Exporta los embeddings de los audios negativos para la calibración local de Poro.

Pasa cada .wav (mono, 16 kHz) por melspectrogram.onnx -> embedding_model.onnx con la misma
lógica que el detector en Rust (bloques de 1280 muestras, 480 de solape, ventana de 76
frames mel) y guarda ventanas de 16 embeddos x 96 en un binario plano:

    u32 N, u32 dim (1536), N x dim float32 (little endian)

Uso (desde la carpeta del entrenador):

    python export_neg_embeddings.py --out C:\\ruta\\a\\poro\\wakeword\\neg_embeddings.bin

Es un script puntual: solo hay que volver a ejecutarlo si cambian los audios negativos.
"""

import argparse
import random
import struct
import wave
from pathlib import Path

import numpy as np
import onnxruntime as ort

CHUNK = 1280
MEL_OVERLAP = 480
MEL_WINDOW = 76
MEL_BANDS = 32
EMB_FRAMES = 16
EMB_DIM = 96
WARMUP = 10          # embeddings iniciales que se descartan (el espectrograma aun se llena)
STRIDE = 4           # una ventana cada 4 embeddings (320 ms)
LIMITS = {"hardneg": 700, "otros": 1300}   # ventanas como maximo por grupo


def read_wav(path: Path) -> np.ndarray:
    with wave.open(str(path)) as w:
        assert w.getframerate() == 16000 and w.getsampwidth() == 2, f"{path}: se espera 16 kHz / 16 bit"
        pcm = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(np.float32)
        if w.getnchannels() > 1:
            pcm = pcm.reshape(-1, w.getnchannels()).mean(axis=1)
    return pcm


def embeddings(mel, emb, pcm: np.ndarray) -> np.ndarray:
    """Un embedding por cada bloque de 80 ms, como en `Features::push`."""
    mel_in, emb_in = mel.get_inputs()[0].name, emb.get_inputs()[0].name
    audio = np.zeros(CHUNK + MEL_OVERLAP, dtype=np.float32)
    mel_buf = np.zeros((MEL_WINDOW, MEL_BANDS), dtype=np.float32)
    out = []
    for i in range(len(pcm) // CHUNK):
        audio = np.concatenate([audio[CHUNK:], pcm[i * CHUNK:(i + 1) * CHUNK]])
        new = mel.run(None, {mel_in: audio.reshape(1, -1)})[0].reshape(-1, MEL_BANDS) / 10.0 + 2.0
        mel_buf = np.concatenate([mel_buf[len(new):], new])
        out.append(emb.run(None, {emb_in: mel_buf.reshape(1, MEL_WINDOW, MEL_BANDS, 1)})[0].reshape(-1)[:EMB_DIM])
    return np.array(out, dtype=np.float32)


def main() -> None:
    here = Path(__file__).resolve().parent
    ap = argparse.ArgumentParser()
    ap.add_argument("--wavs", type=Path, default=here / "data" / "negative")
    ap.add_argument("--models", type=Path, default=here / "models" / "openwakeword")
    ap.add_argument("--out", type=Path, required=True)
    args = ap.parse_args()

    opts = ort.SessionOptions()
    opts.intra_op_num_threads = 1
    mel = ort.InferenceSession(str(args.models / "melspectrogram.onnx"), opts, providers=["CPUExecutionProvider"])
    emb = ort.InferenceSession(str(args.models / "embedding_model.onnx"), opts, providers=["CPUExecutionProvider"])

    rng = np.random.default_rng(0)
    groups: dict[str, list[np.ndarray]] = {"hardneg": [], "otros": []}
    files = sorted(args.wavs.glob("*.wav"))
    for n, path in enumerate(files, 1):
        pcm = read_wav(path)
        # Relleno con ruido suave antes y despues: llena los bufferes del modelo y permite
        # ventanas completas en los audios cortos, sin silencio digital perfecto.
        pad = lambda k: rng.normal(0, 15, k * CHUNK).astype(np.float32)
        pcm = np.concatenate([pad(WARMUP), pcm, pad(EMB_FRAMES)])
        e = embeddings(mel, emb, pcm)
        group = "hardneg" if path.name.startswith("hardneg") else "otros"
        for s in range(WARMUP, len(e) - EMB_FRAMES + 1, STRIDE):
            groups[group].append(e[s:s + EMB_FRAMES].reshape(-1))
        if n % 100 == 0:
            print(f"{n}/{len(files)}")

    chosen = []
    for name, windows in groups.items():
        random.Random(0).shuffle(windows)
        print(f"{name}: {len(windows)} ventanas, se guardan {min(len(windows), LIMITS[name])}")
        chosen += windows[:LIMITS[name]]
    data = np.array(chosen, dtype="<f4")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with open(args.out, "wb") as f:
        f.write(struct.pack("<II", len(data), data.shape[1]))
        f.write(data.tobytes())
    print(f"{args.out}: {len(data)} x {data.shape[1]} ({args.out.stat().st_size / 1e6:.1f} MB)")


if __name__ == "__main__":
    main()
