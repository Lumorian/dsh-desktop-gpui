"""Stage the private Harness runtime and package a native release for this host."""
import argparse
import hashlib
import json
import platform
import plistlib
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
TARGET = ROOT / "target"
DIST = ROOT / "dist"
OS = {"Windows": "win", "Darwin": "darwin", "Linux": "linux"}[platform.system()]
ARCH = {"amd64": "x64", "x86_64": "x64", "aarch64": "arm64", "arm64": "arm64"}[platform.machine().lower()]
EXE = ".exe" if OS == "win" else ""
NAME = f"DSH-Desktop-{OS}-{ARCH}"
VERSION = "26.15.1"


def node(binary_dir):
    prefix = f"node-v{VERSION}-{OS}-{ARCH}"
    name = prefix + {"linux": ".tar.xz", "darwin": ".tar.gz", "win": ".zip"}[OS]
    digest = {file: sha for sha, file in (line.split() for line in (HERE / "node.sha256").read_text().splitlines())}[name]
    archive = TARGET / name
    if not archive.exists() or hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        urllib.request.urlretrieve(f"https://nodejs.org/dist/v{VERSION}/{name}", archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        raise ValueError(f"SHA256 mismatch for {name}")
    binary_dir.mkdir()
    dest = binary_dir / ("node" + EXE)
    license_file = binary_dir / "NODE-LICENSE"
    if EXE:
        with zipfile.ZipFile(archive) as z:
            dest.write_bytes(z.read(prefix + "/node.exe"))
            license_file.write_bytes(z.read(prefix + "/LICENSE"))
    else:
        with tarfile.open(archive) as t:
            dest.write_bytes(t.extractfile(prefix + "/bin/node").read())
            license_file.write_bytes(t.extractfile(prefix + "/LICENSE").read())
        dest.chmod(0o755)


def stage(runtime, modules=HERE / "node_modules"):
    manifest = json.loads((HERE / "package.json").read_text())
    for package, version in manifest["dependencies"].items():
        if json.loads((modules / package / "package.json").read_text())["version"] != version:
            raise ValueError("Run npm ci --prefix packaging --ignore-scripts first")
    runtime.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=runtime.parent) as temp:
        out = Path(temp)
        node(out / "bin")
        shutil.copy2(HERE / "package.json", out)
        shutil.copytree(modules, out / "node_modules", symlinks=True)
        for link in (out / "node_modules").rglob("*"):
            if link.is_symlink() and (link.readlink().is_absolute() or not link.resolve().is_relative_to(out)):
                raise ValueError(f"Non-portable link: {link}")
        system = "win32" if EXE else OS
        pnpm = out / f"node_modules/@pnpm/exe.{system}-{ARCH}" / ("pnpm" + EXE)
        if not pnpm.is_file():
            raise FileNotFoundError(pnpm)
        if EXE:
            shutil.copy2(pnpm, out / "bin/pnpm.exe")
        else:
            (out / "bin/pnpm").symlink_to(Path("..") / pnpm.relative_to(out))
        if runtime.exists():
            shutil.rmtree(runtime)
        out.chmod(0o755)
        out.rename(runtime)
    print("Runtime:", runtime, flush=True)


def write_archive(build, path):
    binary = build / ("dsh-desktop-gpui" + EXE)
    runtime = build / "runtime"
    if OS == "win":
        with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=2) as z:
            for file in [binary, *runtime.rglob("*")]:
                if file.is_file():
                    z.write(file, NAME + "/" + file.relative_to(build).as_posix())
    elif OS == "darwin":
        with tempfile.TemporaryDirectory(dir=path.parent) as temp:
            app = Path(temp) / "DSH Desktop.app"
            contents = app / "Contents"
            (contents / "MacOS").mkdir(parents=True)
            shutil.copy2(binary, contents / "MacOS")
            shutil.copytree(runtime, contents / "Resources/runtime", symlinks=True)
            (contents / "Info.plist").write_bytes(plistlib.dumps(dict(
                CFBundleName="DSH Desktop", CFBundleExecutable=binary.name,
                CFBundleIdentifier="io.dsh.desktop.gpui", CFBundlePackageType="APPL",
                CFBundleShortVersionString="0.2.2", CFBundleVersion="4", NSHighResolutionCapable=True)))
            subprocess.run(["codesign", "--force", "--sign", "-", str(app)], check=True)
            subprocess.run(["ditto", "-c", "-k", "--keepParent", str(app), str(path)], check=True)
    else:
        with tarfile.open(path, "w:gz", compresslevel=2) as t:
            t.add(binary, NAME + "/" + binary.name)
            t.add(runtime, NAME + "/runtime")


def package(build, *, verify=None):
    DIST.mkdir(exist_ok=True)
    destination = DIST / (NAME + (".tar.gz" if OS == "linux" else ".zip"))
    # Keep the expected basename for extraction and stay on the same filesystem
    # for the final atomic replacement. Never truncate a known-good release.
    with tempfile.TemporaryDirectory(dir=DIST) as temp:
        candidate = Path(temp) / destination.name
        write_archive(build, candidate)
        if verify is not None:
            verify(candidate)
        candidate.replace(destination)
    print(destination, flush=True)
    return destination


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage-only", action="store_true")
    parser.add_argument("--debug", action="store_true")
    args = parser.parse_args()
    build = TARGET / ("debug" if args.debug else "release")
    stage(build / "runtime")
    if not args.stage_only:
        package(build)
