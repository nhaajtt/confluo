"""Makes a harmless set of mislabelled files for scripts/kind-eval.sh: programs and scripts behind the names
of pictures, documents, archives and films. Nothing here can run: the stubs have no code, the scripts do nothing.
usage: python -I scripts/kind-made-up.py <empty output dir> [a Windows program or DLL to copy as one more payload]"""
import struct, sys, pathlib

out = pathlib.Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)
if any(out.iterdir()):
    sys.exit("the output folder must be empty")


def pe_stub():
    dos = bytearray(64); dos[:2] = b"MZ"; dos[60:64] = struct.pack("<I", 64)
    coff = struct.pack("<HHIIIHH", 0x8664, 1, 0, 0, 0, 240, 0x22)
    opt = bytearray(240); opt[:2] = struct.pack("<H", 0x20B)
    struct.pack_into("<I", opt, 16, 0x1000); struct.pack_into("<Q", opt, 24, 0x140000000)
    struct.pack_into("<II", opt, 32, 0x1000, 0x200); struct.pack_into("<I", opt, 56, 0x2000); struct.pack_into("<I", opt, 60, 0x200)
    struct.pack_into("<H", opt, 68, 3); struct.pack_into("<I", opt, 108, 16)
    sect = b".text\0\0\0" + struct.pack("<IIIIIIHHI", 0x10, 0x1000, 0x200, 0x200, 0, 0, 0, 0, 0x60000020)
    body = bytes(dos) + b"PE\0\0" + coff + bytes(opt) + sect
    return body + bytes(0x200 - len(body) % 0x200) + b"\xc3" + bytes(0x1ff)


def elf_stub():
    h = b"\x7fELF\x02\x01\x01" + bytes(9) + struct.pack("<HHIQQQIHHHHHH", 2, 0x3E, 1, 0x400078, 64, 0, 0, 64, 56, 1, 0, 0, 0)
    ph = struct.pack("<IIQQQQQQ", 1, 5, 0, 0x400000, 0x400000, 0x79, 0x79, 0x1000)
    return h + ph + b"\xc3" + bytes(1000)


def macho_stub():
    return struct.pack("<IiiIIII", 0xFEEDFACF, 0x01000007, 3, 2, 0, 0, 0) + bytes(1000)


def lnk_stub():
    return (struct.pack("<I", 0x4C) + bytes.fromhex("0114020000000000c000000000000046") + struct.pack("<I", 0x81)
            + bytes(60) + b"\x00" * 800)


payloads = {
    "pe-stub": pe_stub(), "elf-stub": elf_stub(), "macho-stub": macho_stub(), "lnk-stub": lnk_stub(),
    "batch": b"@echo off\r\nrem does nothing\r\necho hello\r\nset NAME=world\r\nif exist missing.txt goto end\r\n:end\r\n" * 8,
    "powershell": b"param([string]$Name = 'world')\r\nWrite-Host \"hello $Name\"\r\nGet-ChildItem | Where-Object { $_.Length -gt 10 } | Select-Object Name\r\n" * 8,
}
if len(sys.argv) > 2:
    payloads["pe-real"] = pathlib.Path(sys.argv[2]).read_bytes()
names = {
    "jpg": "holiday-photo", "jpeg": "portrait-2026", "png": "screenshot", "gif": "funny-cat", "bmp": "scan-001", "webp": "banner",
    "ico": "favicon", "tiff": "scan-page", "pdf": "invoice-2026", "doc": "cover-letter", "docx": "meeting-notes", "xls": "budget",
    "xlsx": "expenses-q3", "ppt": "slides", "pptx": "pitch-deck", "odt": "report", "rtf": "contract", "epub": "novel",
    "zip": "photos-backup", "rar": "archive-old", "7z": "project-files", "gz": "logs", "mp4": "wedding-video", "mkv": "movie-1080p",
    "avi": "clip", "mov": "trip", "webm": "recording",
}
n = 0
for ext, stem in names.items():
    for kind, data in payloads.items():
        (out / f"{stem}-{kind}.{ext}").write_bytes(data)
        n += 1
print(f"{n} files of {len(names)} kinds, {len(payloads)} payloads")
