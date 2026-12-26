"""Publishes the files in target/dist for everyone, new downloads and automatic updates.

    python packaging/publish.py            publish (main must be committed and pushed)
    python packaging/publish.py --new-key  make the signing key, once
    python packaging/publish.py --samples  make the text used by the tests

Installed apps only accept updates signed with the private key, which is never in this
repository: ~/.replay-clip-studio/update-key.pem. Losing it means that existing copies can
no longer update themselves. Anyone who has it can update every copy, so keep it private.
"""
import hashlib, os, re, shutil, subprocess, sys, tempfile, time, urllib.request
from pathlib import Path
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, utils

ROOT = Path(__file__).resolve().parent.parent
KEY = Path.home() / ".replay-clip-studio" / "update-key.pem"
PUBLIC = ROOT / "packaging" / "update-key.pub"
REPO = "relyondrugs/replay-clip-studio"
RAW = f"https://raw.githubusercontent.com/{REPO}"
CURVE = ec.SECP256R1()


def public_hex(key):
    n = key.public_key().public_numbers()
    return (n.x.to_bytes(32, "big") + n.y.to_bytes(32, "big")).hex()


def signed(key, version, size, sha, url):
    body = (f"Replay Clip Studio update 1\nversion={version}\nsize={size}\n"
            f"sha256={sha}\nurl={url}\n").encode()
    r, s = utils.decode_dss_signature(key.sign(body, ec.ECDSA(hashes.SHA256())))
    return (r.to_bytes(32, "big") + s.to_bytes(32, "big")).hex().encode() + b"\n" + body


def load_key():
    return serialization.load_pem_private_key(KEY.read_bytes(), None)


def git(*a, cwd=ROOT):
    return subprocess.run(["git", *a], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


def new_key():
    if KEY.exists() or PUBLIC.exists():
        sys.exit("There is a key already. A new one would cut off every existing copy.")
    key = ec.generate_private_key(CURVE)
    KEY.parent.mkdir(exist_ok=True)
    KEY.write_bytes(key.private_bytes(serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
    PUBLIC.write_text(public_hex(key) + "\n")
    print("Made", KEY, "- back it up somewhere private")


def samples():
    key = ec.generate_private_key(CURVE)  # thrown away
    text = signed(key, "9.8.7", 5, hashlib.sha256(b"hello").hexdigest(), "https://example.invalid/a.exe")
    (ROOT / "packaging/update-sample.txt").write_bytes(public_hex(key).encode() + b"\n" + text)


def publish():
    version = re.search(r'^version = "(.+)"', (ROOT / "Cargo.toml").read_text(), re.M)[1]
    dist = ROOT / "target/dist"
    exe, setup = dist / "Replay Clip Studio.exe", dist / "Replay Clip Studio Setup.exe"
    key = load_key()
    if public_hex(key) != PUBLIC.read_text().strip():
        sys.exit("The private key does not belong to packaging/update-key.pub")
    git("fetch", "-q")
    if git("status", "--porcelain") or git("rev-parse", "HEAD") != git("rev-parse", "origin/main"):
        sys.exit("Commit and push main first")
    if f"## {version} (" not in (ROOT / "CHANGELOG.md").read_text(encoding="utf-8"):
        sys.exit(f"CHANGELOG.md has no part for {version}")
    data = exe.read_bytes()
    if public_hex(key).encode() not in data or version.encode() not in data:
        sys.exit("The built program is not this version. Run build.ps1 first")
    if b"REPLAY_TEST_KEY" in data:
        sys.exit("That is a test build")
    sha, sha2 = (hashlib.sha256(p.read_bytes()).hexdigest() for p in (exe, setup))
    who = ["-c", "user.name=Replay Clip Studio", "-c", "user.email=noreply@localhost"]
    tmp = Path(tempfile.mkdtemp())
    tree = tmp / "downloads"
    git("worktree", "add", "-q", "--detach", str(tree), "origin/downloads")
    try:
        shutil.copy(exe, tree / "Replay.Clip.Studio.exe")
        shutil.copy(setup, tree / "Replay.Clip.Studio.Setup.exe")
        (tree / "README.md").write_text(f"""# Downloads

Replay Clip Studio {version} for 64-bit Windows 10 and 11.

- Replay.Clip.Studio.Setup.exe installs the app.
- Replay.Clip.Studio.exe is the same app as one file.
- latest.txt is what installed copies read to update themselves. It is signed.

The source code is on the main branch, under GPL-3.0.

SHA-256:

    {sha2}  Replay.Clip.Studio.Setup.exe
    {sha}  Replay.Clip.Studio.exe
""", encoding="utf-8", newline="\n")
        (tree / ".gitattributes").write_text("latest.txt -text\n", newline="\n")
        git("add", "-A", cwd=tree)
        if git("status", "--porcelain", cwd=tree):
            git(*who, "commit", "-q", "-m", f"Replay Clip Studio {version}", cwd=tree)
        # The address names that exact commit, so an update can never be half old, half new.
        at = git("rev-parse", "HEAD", cwd=tree)
        text = signed(key, version, len(data), sha, f"{RAW}/{at}/Replay.Clip.Studio.exe")
        (tree / "latest.txt").write_bytes(text)
        git("add", "-A", cwd=tree)
        git(*who, "commit", "-q", "-m", f"Offer {version} to installed copies", cwd=tree)
        git("push", "-q", "origin", "HEAD:downloads", cwd=tree)
        head = git("rev-parse", "HEAD", cwd=tree)
    finally:
        git("worktree", "remove", "--force", str(tree))
    live = urllib.request.urlopen(f"{RAW}/{head}/latest.txt", timeout=30).read()
    if live != text:
        sys.exit("GitHub serves something else than was signed")
    print(f"Published {version}. Installed copies see it within about four hours.")


if __name__ == "__main__":
    {"--new-key": new_key, "--samples": samples}.get(" ".join(sys.argv[1:]), publish)()
