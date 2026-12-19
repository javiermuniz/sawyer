"""Package the exact tagged source, build scripts, and locked Rust dependencies."""

import os
from pathlib import Path
import subprocess
import tempfile

from binaries import require


def bundle():
    head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip()
    require(head == os.environ['GITHUB_SHA'], 'Wrong source revision')
    destination = Path('dist/source.tar.gz').resolve()
    destination.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp)
        root = stage / 'sawyer'
        root.mkdir()
        source = stage / 'checkout.tar'
        subprocess.run(['git', 'archive', '--format=tar', '-o', source, head], check=True)
        subprocess.run(['tar', '-xf', source, '-C', root], check=True)
        # A relative vendor path keeps the archive independent of the build machine.
        config = subprocess.check_output(['cargo', 'vendor', '--locked', '--versioned-dirs', 'vendor'],
                                         cwd=root, text=True)
        (root / '.cargo').mkdir(exist_ok=True)
        with (root / '.cargo/config.toml').open('x', encoding='utf-8') as output:
            output.write(config)
        subprocess.run(['tar', '-czf', destination, 'sawyer'], cwd=stage, check=True)
        unpacked = stage / 'check'
        unpacked.mkdir()
        subprocess.run(['tar', '-xzf', destination, '-C', unpacked], check=True)
        subprocess.run(['cargo', 'metadata', '--frozen', '--format-version', '1'],
                       cwd=unpacked / 'sawyer', stdout=subprocess.DEVNULL, check=True,
                       env={**os.environ, 'CARGO_HOME': str(stage / 'empty-cargo')})


if __name__ == '__main__':
    bundle()
