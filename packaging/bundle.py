"""Packs ffmpeg and ffprobe into target/bundle/tools.bin for the one-file build.
usage: python bundle.py <folder with ffmpeg.exe and ffprobe.exe>
The two programs share most of their contents, so they are packed as one stream."""
import hashlib, lzma, pathlib, struct, sys
names = ["ffmpeg.exe", "ffprobe.exe"]
src = pathlib.Path(sys.argv[1])
data = [(src / n).read_bytes() for n in names]
whole = b"".join(data)
size = 1 << 20
while size < len(whole):
    size <<= 1
f = [dict(id=lzma.FILTER_LZMA1, dict_size=size, lc=3, lp=0, pb=2, mode=lzma.MODE_NORMAL, nice_len=128, mf=lzma.MF_HC4)]
packed = lzma.compress(whole, format=lzma.FORMAT_RAW, filters=f)
assert lzma.decompress(packed, format=lzma.FORMAT_RAW, filters=f)[: len(whole)] == whole
out = pathlib.Path(__file__).resolve().parents[1] / "target/bundle/tools.bin"
out.parent.mkdir(parents=True, exist_ok=True)
# sizes of both programs, SHA-256 of both together, then raw LZMA (lc 3, lp 0, pb 2)
out.write_bytes(struct.pack("<QQ", *map(len, data)) + hashlib.sha256(whole).digest() + packed)
print(len(whole), "->", out.stat().st_size)
