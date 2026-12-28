"""Build portable, offline, per-user Playwright packages. No installed browser is read."""

import argparse
import hashlib
import json
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
PINS = json.loads((HERE / "pins.json").read_text())
NODE = PINS["node"]
CHROME = PINS["chrome"]
FFMPEG = PINS["ffmpeg"]
TARGETS = {
    "linux-x64": ("linux64", "linux", "tar.gz"),
    "darwin-arm64": ("mac-arm64", "mac-arm64", "tar.gz"),
    "win-x64": ("win64", "win64", "zip"),
}


def sha(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for part in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(part)
    return digest.hexdigest()


def fetch(cache, name, url):
    target = cache / name
    if not target.exists():
        with (
            urllib.request.urlopen(url, timeout=120) as src,
            tempfile.NamedTemporaryFile(dir=cache, delete=False) as out,
        ):
            shutil.copyfileobj(src, out)
        tmp = Path(out.name)
        if sha(tmp) != PINS["sha256"][name]:
            tmp.unlink()
            raise ValueError(f"Unexpected download: {name}")
        tmp.replace(target)
    if sha(target) != PINS["sha256"][name]:
        raise ValueError(f"Unexpected cache contents: {name}")
    return target


def unpack(archive, directory, prefix=""):
    with zipfile.ZipFile(archive) as src:
        for item in src.infolist():
            if item.is_dir():
                continue
            if not item.filename.startswith(prefix):
                raise ValueError("Unexpected browser layout")
            file = directory / item.filename[len(prefix) :]
            if not file.resolve().is_relative_to(directory.resolve()):
                raise ValueError("Unexpected archive path")
            file.parent.mkdir(parents=True, exist_ok=True)
            with src.open(item) as stream, file.open("xb") as dst:
                shutil.copyfileobj(stream, dst)
            if item.external_attr >> 16 & 0o111:
                file.chmod(0o755)


def runtime(cache, target, root):
    chrome, ffmpeg, ext = TARGETS[target]
    node = f"node-v{NODE}-{target}"
    name = f"{node}.{ext}"
    archive = fetch(cache, name, f"https://nodejs.org/dist/v{NODE}/{name}")
    if ext == "zip":
        with zipfile.ZipFile(archive) as src:
            for f in ("node.exe", "LICENSE"):
                (root / f).write_bytes(src.read(f"{node}/{f}"))
    else:
        with tarfile.open(archive) as src:
            for f in ("bin/node", "LICENSE"):
                with (
                    src.extractfile(f"{node}/{f}") as read,
                    (root / Path(f).name).open("xb") as out,
                ):
                    shutil.copyfileobj(read, out)
            (root / "node").chmod(0o755)
    shell = f"chrome-headless-shell-{chrome}"
    archive = fetch(
        cache,
        chrome + ".zip",
        f"https://cdn.playwright.dev/builds/cft/{CHROME}/{chrome}/{shell}.zip",
    )
    dest = root / "browsers/shell"
    unpack(archive, dest, shell + "/")
    if ext != "zip":
        (dest / "chrome-headless-shell").chmod(0o755)
    name = f"ffmpeg-{ffmpeg}.zip"
    archive = fetch(
        cache,
        name,
        f"https://cdn.playwright.dev/dbazure/download/playwright/builds/ffmpeg/{FFMPEG}/{name}",
    )
    unpack(archive, root / f"browsers/ffmpeg-{FFMPEG}")


def build(target, cache, output):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "Playwright"
        root.mkdir()
        for file in [
            "package.json",
            "package-lock.json",
            "launch.cjs",
            "install.cjs",
            "smoke.cjs",
            "README.md",
            "SKILL.md",
        ]:
            shutil.copyfile(HERE / file, root / file)
        subprocess.run(
            [
                "npm",
                "ci",
                "--ignore-scripts",
                "--omit=optional",
                "--no-audit",
                "--no-fund",
            ],
            cwd=root,
            check=True,
        )
        shutil.rmtree(root / "node_modules/.bin", ignore_errors=True)
        runtime(cache, target, root)
        windows = target.startswith("win")
        installer = "Install.cmd" if windows else "install.sh"
        shutil.copyfile(HERE / installer, root / installer)
        if not windows:
            (root / installer).chmod(0o755)
        files = {
            p.relative_to(root).as_posix(): sha(p)
            for p in sorted(root.rglob("*"))
            if p.is_file()
        }
        (root / "manifest.json").write_text(
            json.dumps(
                {"target": "win32-x64" if windows else target, "files": files}, indent=2
            )
        )
        result = Path(
            shutil.make_archive(
                str(output / f"Playwright-{target}"),
                "zip" if windows else "gztar",
                tmp,
                root.name,
            )
        )
        Path(str(result) + ".sha256").write_text(f"{sha(result)}  {result.name}\n")
        print(result.name, result.stat().st_size, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=list(TARGETS))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--cache", type=Path, required=True)
    args = parser.parse_args()
    for path in (args.cache, args.output):
        path.mkdir(parents=True, exist_ok=True)
    for t in [args.target] if args.target else TARGETS:
        build(t, args.cache.resolve(), args.output.resolve())
