"""Exercise the actual archive, including the packaged Node and Harness."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile

root = Path(__file__).resolve().parents[1]
if len(sys.argv) == 2:
    archive = Path(sys.argv[1]).resolve()
else:
    archive, = [p for p in (root / 'dist').glob('DSH-Desktop-*')
                if p.name.endswith(('.tar.gz', '.zip'))]
with tempfile.TemporaryDirectory() as folder:
    dest = Path(folder)
    if sys.platform == 'darwin':
        subprocess.run(['ditto', '-x', '-k', archive, dest], check=True)
        bundle = dest / 'DSH Desktop.app/Contents'
        runtime = bundle / 'Resources/runtime'
        app = bundle / 'MacOS/dsh-desktop-gpui'
    else:
        if os.name == 'nt':
            with zipfile.ZipFile(archive) as zipped:
                zipped.extractall(dest)
        else:
            subprocess.run(['tar', '-xzf', archive, '-C', dest], check=True)
        package = dest / archive.name.removesuffix('.tar.gz').removesuffix('.zip')
        runtime = package / 'runtime'
        app = package / ('dsh-desktop-gpui.exe' if os.name == 'nt' else 'dsh-desktop-gpui')
    if not app.is_file() or not os.access(app, os.X_OK):
        raise RuntimeError(f'Missing executable {app}')
    pinned = json.loads((root / 'packaging/package.json').read_text(encoding='utf-8'))['dependencies']
    for name, expected in pinned.items():
        manifest = runtime / 'node_modules' / name / 'package.json'
        actual = json.loads(manifest.read_text(encoding='utf-8'))['version']
        if actual != expected:
            raise RuntimeError(f'Archive contains {name}@{actual}, expected {expected}')
        print(f'Extracted {name}@{actual}', flush=True)
    env = dict(os.environ, DSH_RUNTIME=str(runtime), DSH_TEST_RELEASE='1')
    env.pop('DSH_TEST_LARGE', None)
    for turns, large in [(80, False), (24, True)]:
        if large:
            env['DSH_TEST_LARGE'] = '1'
        env['DSH_TEST_TURNS'] = str(turns)
        subprocess.run([sys.executable, 'tests/integration.py'], env=env, check=True, cwd=root)
