"""Publishes the files in target/dist for everyone, new downloads and automatic updates.

    python packaging/publish.py            publish (main must be committed and pushed)
    python packaging/publish.py --new-key  make the signing key, once
    python packaging/publish.py --samples  make the text used by the tests

An update is the program and nothing else. It never carries anyone's scenes, sources or
settings, and it never changes the ones a person has. publish() refuses to go on when it
finds something from this PC in the files.

Installed apps only accept updates signed with the private key, which is never in this
repository: ~/.replay-clip-studio/update-key.pem. Losing it means that existing copies can
no longer update themselves. Anyone who has it can update every copy, so keep it private.
"""
import hashlib, json, os, re, shutil, subprocess, sys, tempfile, time, urllib.request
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


def personal():
    """Names from this PC and its own settings, which must never reach anyone else."""
    names = {str(Path.home())}
    out = subprocess.run(["powershell", "-NoProfile", "-Command",
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8;"
        "Get-PnpDevice -PresentOnly -Class Camera,Image,AudioEndpoint,Monitor "
        "-ErrorAction SilentlyContinue | % FriendlyName"], capture_output=True, encoding="utf-8").stdout
    names.update(n.strip() for n in out.splitlines() if "(" in n)
    mine = Path(os.environ["LOCALAPPDATA"]) / "Replay Clip Studio Native" / ".replay-studio-scenes-v1.json"
    if mine.is_file():
        for scene in json.loads(mine.read_text(encoding="utf-8"))["scenes"]:
            for row in scene["sources"]:
                names.update((row["last"], row["url"]))
    generic = re.compile(r"(Display|Screen|Generic).{0,14}")
    return {n for n in names if len(n) > 8 and not generic.fullmatch(n)}


def nothing_personal(files, tree):
    names = personal()
    for f in files:
        data = f.read_bytes().lower()
        for n in names:
            if n.lower().encode() in data or n.lower().encode("utf-16-le") in data:
                sys.exit(f"{f.name} contains something from this PC. Not published")
    allowed = {".git", ".gitattributes", "README.md", "latest.txt",
               "Replay.Clip.Studio.exe", "Replay.Clip.Studio.Setup.exe"}
    extra = {p.name for p in tree.iterdir()} - allowed
    if extra:
        sys.exit(f"Files that do not belong in a download: {sorted(extra)}")


def newer(version, tree):
    numbers = lambda v: tuple(int(n) for n in v.split("."))
    live = re.search(r"^version=(.+)$", (tree / "latest.txt").read_text(), re.M)[1]
    if numbers(version) <= numbers(live):
        sys.exit(f"{live} is out already; nobody would get {version}")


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
        newer(version, tree)
        nothing_personal([exe, setup], tree)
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
    print(f"Published {version}. Installed copies see it within about half an hour.")


if __name__ == "__main__":
    {"--new-key": new_key, "--samples": samples}.get(" ".join(sys.argv[1:]), publish)()
