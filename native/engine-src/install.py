"""Copies the freshly built engine into native/abi-v2 and pins its size and hash."""
import hashlib, pathlib, re, shutil
root = pathlib.Path(__file__).resolve().parents[2]
new = root / "native/engine-src/out/replay_compositor_v2.dll"
data = new.read_bytes()
pin = root / "crates/checked-engine/src/shim_integrity.rs"
s = pin.read_bytes().decode()
s = re.sub(r"PINNED_BYTES: usize = \d+", f"PINNED_BYTES: usize = {len(data)}", s)
h = ",".join(f"0x{b:02x}" for b in hashlib.sha256(data).digest())
s = re.sub(r"const SHA256: \[u8;32\] = \[[^\]]*\]", f"const SHA256: [u8;32] = [{h}]", s)
pin.write_bytes(s.encode())
shutil.copyfile(new, root / "native/abi-v2/replay_compositor_v2.dll")
print(len(data), hashlib.sha256(data).hexdigest())
shutil.copyfile(root / "native/engine-src/out/replay_camera.dll", root / "native/abi-v2/replay_camera.dll")
