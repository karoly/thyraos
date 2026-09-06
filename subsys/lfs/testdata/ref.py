"""The reference implementation as a judge: build a known image, list a
directory, dump a file, or add to an image in place.
usage: ref.py make|list|cat|stat|mkdir|put <img> <bs> <bc> [path] [text]"""
import sys
from littlefs import LittleFS

cmd, img, bs, bc = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])

def pattern(n):
    return bytes(((i * 31) ^ (i >> 8)) & 0xFF for i in range(n))

def fresh(mount=True):
    try:
        return LittleFS(block_size=bs, block_count=bc, mount=mount, disk_version=0x00020000)
    except TypeError:
        return LittleFS(block_size=bs, block_count=bc, mount=mount)

def load():
    fs = fresh(mount=False)
    fs.context.buffer = bytearray(open(img, "rb").read())
    fs.mount()
    return fs

if cmd == "make":
    fs = fresh()
    fs.makedirs("/docs/nested")
    with fs.open("/readme.txt", "wb") as f:
        f.write(b"hello littlefs\n")
    with fs.open("/big.bin", "wb") as f:
        f.write(pattern(100_000))
    with fs.open("/docs/nested/deep.txt", "wb") as f:
        f.write(b"deep\n")
    with fs.open("/empty.bin", "wb") as f:
        pass
    fs.makedirs("/many")
    for i in range(300):
        with fs.open(f"/many/f{i:04}.txt", "wb") as f:
            f.write(b"x")
    open(img, "wb").write(bytes(fs.context.buffer))
elif cmd == "list":
    fs = load()
    for e in fs.scandir(sys.argv[5]):
        print(e.type, e.size, e.name)
elif cmd == "cat":
    fs = load()
    with fs.open(sys.argv[5], "rb") as f:
        sys.stdout.buffer.write(f.read())
elif cmd == "mkdir":
    fs = load()
    fs.makedirs(sys.argv[5])
    open(img, "wb").write(bytes(fs.context.buffer))
elif cmd == "put":
    fs = load()
    with fs.open(sys.argv[5], "wb") as f:
        f.write(sys.argv[6].encode())
    open(img, "wb").write(bytes(fs.context.buffer))
elif cmd == "stat":
    fs = load()
    st = fs.fs_stat()
    print(st.block_size, st.block_count, fs.used_block_count if hasattr(fs, "used_block_count") else -1)
else:
    sys.exit(2)
