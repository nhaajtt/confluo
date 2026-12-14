"""Writes the file type model's numbers as one flat file.

Reads the pinned ONNX file (checked against its SHA-256), takes the nine tensors the model
uses, and writes crates/confluo-engine/assets/magika/weights.bin. The tensors are found by their
shape, so a different model file is refused. Run: python -I scripts/kind-weights.py
"""
import hashlib, struct, sys, pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
DIR = ROOT / "crates/confluo-engine/assets/magika"
ONNX_SHA256 = "fe2d2eb49c5f88a9e0a6c048e15d6ffdf86235519c2afc535044de433169ec8c"


def varint(b, i):
    r = s = 0
    while True:
        c = b[i]; i += 1; r |= (c & 127) << s; s += 7
        if c < 128:
            return r, i


def fields(b):
    i = 0
    while i < len(b):
        k, i = varint(b, i)
        f, w = k >> 3, k & 7
        if w == 0:
            v, i = varint(b, i)
        elif w == 2:
            n, i = varint(b, i); v = b[i:i + n]; i += n
        elif w == 5:
            v = b[i:i + 4]; i += 4
        elif w == 1:
            v = b[i:i + 8]; i += 8
        else:
            raise SystemExit("unexpected wire type")
        yield f, v


def tensors(model):
    graph = next(v for f, v in fields(model) if f == 7)
    for f, v in fields(graph):
        if f != 5:
            continue
        t = {}
        for q, y in fields(v):
            t.setdefault(q, []).append(y)
        if t.get(2) != [1] or 9 not in t:  # 32-bit floats stored raw
            continue
        raw = t[9][0]
        yield t[8][0].decode(), tuple(t.get(1, [])), struct.unpack("<%df" % (len(raw) // 4), raw)


P = "jax2tf_get_logits_/pjit_get_logits_/MagikaV2/"
# Each tensor by its name in the graph and the shape it must have.
WANTED = [
    ("jax2tf_get_logits_/Const:0", (257, 64)),  # one value per byte (and one for "no byte")
    (P + "Dense_0/Reshape:0", (1, 1, 64)),
    (P + "LayerNorm_0/Reshape_2:0", (1, 512, 1)),  # scale
    (P + "LayerNorm_0/Reshape_3:0", (1, 512, 1)),  # shift
    (P + "Conv_0/transpose_3:0", (512, 256, 5, 1)),  # needs the reordering below
    ("const_fold_opt__209", (1, 512, 1)),  # added after the convolution
    (P + "LayerNorm_1/Reshape_2:0", (1, 512)),
    (P + "LayerNorm_1/Reshape_3:0", (1, 512)),
    ("jax2tf_get_logits_/Const_24:0", (512, 214)),
    (P + "Dense_1/Reshape:0", (1, 214)),
]


def main():
    data = (DIR / "model.onnx").read_bytes()
    if hashlib.sha256(data).hexdigest() != ONNX_SHA256:
        raise SystemExit("model.onnx is not the pinned file")
    found = {n: (d, v) for n, d, v in tensors(data)}
    parts = []
    for name, dims in WANTED:
        if name not in found or found[name][0] != dims:
            raise SystemExit("missing tensor %s %r" % (name, dims))
        parts.append(list(found[name][1]))
    conv = parts[4]
    # Convolution weights as [block of 4 filters][channel][tap][filter in block].
    tiled = [0.0] * len(conv)
    for o in range(512):
        for c in range(256):
            for k in range(5):
                tiled[(((o // 4) * 256 + c) * 5 + k) * 4 + o % 4] = conv[(o * 256 + c) * 5 + k]
    parts[4] = tiled
    head = b"CFKW" + struct.pack("<II", 1, len(parts)) + b"".join(struct.pack("<I", len(p)) for p in parts)
    body = b"".join(struct.pack("<%df" % len(p), *p) for p in parts)
    (DIR / "weights.bin").write_bytes(head + body)
    print("weights.bin", len(head + body), "bytes,", sum(len(p) for p in parts), "numbers")
    print("sha256", hashlib.sha256(head + body).hexdigest())


main()
