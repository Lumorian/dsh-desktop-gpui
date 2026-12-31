"""Run the native desktop checks and release tests on the current host."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from bundle import EXE, HERE, ROOT, TARGET, package, stage


def run(*command):
    print('+', *command, flush=True)
    subprocess.run(command, cwd=ROOT, check=True)


if __name__ == '__main__':
    os.environ.setdefault('CARGO_BUILD_JOBS', '2')
    os.environ['CARGO_TARGET_DIR'] = str(TARGET)
    run('cargo', 'fmt', '--check')
    run('cargo', 'clippy', '--release', '--locked', '--all-targets', '--', '-D', 'warnings')
    run('cargo', 'test', '--release', '--locked')
    run('cargo', 'build', '--release', '--locked')
    # Keep npm ci and staging isolated from an existing developer runtime.
    with tempfile.TemporaryDirectory() as temp:
        build = Path(temp)
        for manifest in ('package.json', 'package-lock.json'):
            shutil.copy2(HERE / manifest, build)
        run(shutil.which('npm') or 'npm', 'ci', '--prefix', temp,
            '--ignore-scripts', '--no-audit', '--no-fund')
        shutil.copy2(TARGET / 'release' / ('dsh-desktop-gpui' + EXE), build)
        stage(build / 'runtime', modules=build / 'node_modules')
        archive = package(build)
    run(sys.executable, 'tests/release.py', archive)
