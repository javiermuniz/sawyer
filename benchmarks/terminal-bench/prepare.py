"""Stage an offline grader from each reviewed task image. Never modify a worker image."""

import argparse
from hashlib import file_digest
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parent


def stage(context, wheels):
    expected = {line.split('sha256:')[1] for line in (ROOT / 'grader-requirements.txt').read_text().splitlines()}
    dest = context / 'wheels'
    dest.mkdir()
    for wheel in wheels.glob('*.whl'):
        target = dest / wheel.name
        shutil.copyfile(wheel, target)
        with target.open('rb') as f:
            sha = file_digest(f, 'sha256').hexdigest()
        if sha not in expected:
            raise ValueError('Unexpected grader wheel')
        expected.remove(sha)
    if expected or sys.version_info[:3] != (3, 13, 14) or sys.prefix == sys.base_prefix:
        raise ValueError('Expected all pinned wheels and a managed Python 3.13.14 virtual environment')
    base = Path(sys.base_prefix)
    if not base.name.startswith('cpython-3.13.14-linux-x86_64-gnu'):
        raise ValueError('Expected a clean uv-managed Python installation')
    shutil.copytree(base, context / 'python', symlinks=True, ignore=shutil.ignore_patterns('__pycache__'))
    commands = context / 'bin'
    commands.mkdir()
    with ZipFile(next(dest.glob('uv-*.whl'))) as archive:
        for command in ('uv', 'uvx'):
            path = commands / command
            path.write_bytes(archive.read('uv-0.9.5.data/scripts/' + command))
            path.chmod(0o755)
    (commands / 'env').write_text('''export PATH=/root/.local/bin:/opt/grader-python/bin:$PATH
export UV_NO_INDEX=1 UV_OFFLINE=1 UV_FIND_LINKS=/opt/grader-wheels UV_NO_PYTHON_DOWNLOADS=1
''')
    shutil.copyfile(ROOT / 'Grader.Dockerfile', context / 'Dockerfile')


def build(context, image):
    if not re.fullmatch(r'alexgshaw/[a-z0-9-]+@sha256:[a-f0-9]{64}', image):
        raise ValueError('Expected a reviewed Linux image digest')
    subprocess.run(['docker', 'image', 'inspect', image], stdout=subprocess.DEVNULL, check=True)
    image_id = subprocess.check_output(['docker', 'build', '--network=none', '--pull=false', '-q',
                                        '--build-arg', 'BASE=' + image, str(context)], text=True).strip()
    if not re.fullmatch('sha256:[0-9a-f]{64}', image_id):
        raise ValueError('Missing grader image ID')
    return image_id


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--wheels', type=Path, required=True)
    cli.add_argument('--out', type=Path, required=True)
    options = cli.parse_args()
    pins = json.loads((ROOT / 'pilot.json').read_text())['tasks']
    with TemporaryDirectory() as folder, options.out.open('x') as output:
        stage(Path(folder), options.wheels)
        graders = {}
        for task, pin in pins.items():
            print('Preparing', task, flush=True)
            graders[task] = build(Path(folder), pin['image'])
        json.dump(graders, output, sort_keys=True, indent=2)
        output.write('\n')
