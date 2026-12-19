"""Install the first signed beta separately from the stable executable."""

import argparse
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import install
import release
from release import require

TAG = 'v0.2.0-beta.1'


def apply(pin=None):
    machine = install.target()
    name = 'sawyer-beta.exe' if machine == release.WINDOWS else 'sawyer-beta'
    binary = install.destination().with_name(name)
    with install.locked(binary.parent) as tmp:
        require(not install.present(binary), f'Will not replace {binary}')
        repo = release.REPO
        info = json.loads(release.gh('api', '--hostname', 'github.com',
                                     f'repos/{repo}/releases/tags/{TAG}'),
                          object_pairs_hook=release.unique)
        require(info['tag_name'] == TAG and info['immutable'] is True and info['draft'] is False
                and info['prerelease'] is True, 'Not the expected immutable prerelease')
        commit, hashes = release.checked_manifest(tmp, TAG)
        candidate = release.unpack(tmp, TAG, hashes, machine)
        release.gh('attestation', 'verify', str(tmp / release.ASSETS[machine]),
                   '--repo', 'github.com/' + repo, '--source-ref', 'refs/tags/' + TAG,
                   '--source-digest', commit, '--signer-workflow', repo + '/.github/workflows/release.yml')
        identity = install.identity(candidate)
        release.check_binary(candidate, TAG, machine, pin)
        require(install.identity(candidate) == identity, 'Beta executable changed during validation')
        os.link(candidate, binary)
        candidate.unlink()
        require(install.identity(binary) == identity, 'Unexpected beta installation')
    print(f'Installed {TAG}: {binary}')
    return binary


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--publisher-sha256', help='Expected Windows signer certificate SHA-256')
    args = parser.parse_args()
    try:
        apply(args.publisher_sha256)
    except Exception as exc:
        sys.exit(f'Sawyer beta: {exc}')
