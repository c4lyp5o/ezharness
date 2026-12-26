"""Prepare the pinned offline CPU profile. Run explicitly against an ezharness home."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import tarfile
import tempfile
from urllib.request import urlopen
import zipfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("home", type=Path)
parser.add_argument("--asset-dir", type=Path, help="verify/copy assets from this directory instead of downloading")
parser.add_argument("--encoders-only", action="store_true", help="install only the encoder assets")
args = parser.parse_args()
manifest = json.loads(Path(__file__).with_name("model-manifest.json").read_text())
root = args.home / "memory-models"
root.mkdir(parents=True, exist_ok=True, mode=0o700)
# ezharness loads ONNX Runtime from here to run the search models itself.
LIBRARY = {"Windows": "onnxruntime.dll", "Darwin": "libonnxruntime.dylib"}.get(platform.system(), "libonnxruntime.so")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def fetch(url, name, sha256, stream):
    """Copy the file into stream, from --asset-dir or the web, and check it."""
    if args.asset_dir:
        with (args.asset_dir / name).open("rb") as source:
            shutil.copyfileobj(source, stream)
    else:
        with urlopen(url, timeout=60) as source:
            shutil.copyfileobj(source, stream)
    stream.flush()
    if digest(Path(stream.name)) != sha256:
        raise ValueError(f"SHA-256 check failed for {name}")


def runtime(section):
    """The ONNX Runtime library for this computer, from its pinned release archive."""
    system, machine = platform.system().lower(), platform.machine().lower()
    machine = {"x86_64": "amd64" if system == "windows" else "x86_64", "arm64": "aarch64" if system == "linux" else "arm64"}.get(machine, machine)
    archive = section["archives"].get(f"{system}-{machine}")
    if archive is None:
        print(f"No ONNX Runtime build for {system}-{machine}: search uses the Python worker instead.", flush=True)
        return None
    dest = root / LIBRARY
    name = archive["url"].rsplit("/", 1)[1]
    installed = json.loads((root / "manifest.json").read_text()).get("runtime", {}) if (root / "manifest.json").is_file() else {}
    if installed.get("archive") == archive["sha256"] and dest.is_file() and digest(dest) == installed["files"]["library"]["sha256"]:
        return installed
    print(f"Preparing {LIBRARY}", flush=True)
    with tempfile.TemporaryDirectory(dir=root) as work:
        packed = Path(work) / name
        with packed.open("wb") as stream:
            fetch(archive["url"], name, archive["sha256"], stream)
        # The library itself, not its links, wherever the archive keeps it.
        wanted = lambda member: Path(member).parent.name == "lib" and (Path(member).name.startswith(LIBRARY.rsplit(".", 1)[0] + ".") or Path(member).name == LIBRARY)
        if name.endswith(".zip"):
            with zipfile.ZipFile(packed) as z:
                member = next(m for m in z.namelist() if wanted(m) and Path(m).name == LIBRARY)
                data = z.read(member)
        else:
            with tarfile.open(packed) as t:
                member = max((m for m in t.getmembers() if m.isfile() and wanted(m.name) and "providers" not in m.name), key=lambda m: m.size)
                data = t.extractfile(member).read()
        unpacked = Path(work) / LIBRARY
        unpacked.write_bytes(data)
        unpacked.chmod(0o600)
        os.replace(unpacked, dest)
    return {"version": section["version"], "archive": archive["sha256"], "files": {"library": {"path": LIBRARY, "sha256": digest(dest)}}}


for key, section in list(manifest.items()):
    if key == "runtime":
        found = runtime(section)
        if found:
            manifest[key] = found
        else:
            manifest.pop(key)
        continue
    if args.encoders_only and key == "extract":
        continue
    for entry in section["files"].values():
        filename = entry["path"]
        dest = root / filename
        if dest.is_file() and digest(dest) == entry["sha256"]:
            continue
        print(f"Preparing {filename}", flush=True)
        with tempfile.NamedTemporaryFile(dir=root, delete=False) as stream:
            temporary = Path(stream.name)
            try:
                url = f"https://huggingface.co/{section['repo']}/resolve/{section['revision']}/{entry['remote']}"
                fetch(url, filename, entry["sha256"], stream)
                os.replace(temporary, dest)
            finally:
                temporary.unlink(missing_ok=True)
if args.encoders_only:
    manifest.pop("extract")
with tempfile.NamedTemporaryFile(dir=root, mode="w", delete=False) as stream:
    json.dump(manifest, stream, indent=2)
os.replace(stream.name, root / "manifest.json")
