"""Install only into the per-user standalone location."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import platform
import stat
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release
from release import require

OWNER = 'javiermuniz/sawyer:standalone:1'
REFUSE = ('Not an owned standalone file. Use Lattis for a managed copy or the original '
          'package manager for a package. Leave unknown files in place.')


def target():
    system = platform.system()
    arch = platform.machine().lower()
    if arch == 'amd64':
        arch = 'x86_64'
    if arch == 'arm64':
        arch = 'aarch64'
    require(arch in ('x86_64', 'aarch64'), 'Unsupported CPU')
    if system == 'Windows':
        require(arch == 'x86_64', 'Windows requires x64')
        return release.WINDOWS
    if system == 'Darwin':
        return arch + '-apple-darwin'
    require(system == 'Linux', 'Unsupported OS')
    # The musl builds are static. They also support older or unknown libc versions.
    try:
        libc, version = os.confstr('CS_GNU_LIBC_VERSION').split()
        if arch == 'x86_64' and libc == 'glibc' and tuple(map(int, version.split('.'))) >= (2, 35):
            return arch + '-unknown-linux-gnu'
    except (AttributeError, OSError, ValueError):
        pass
    return arch + '-unknown-linux-musl'


def destination():
    if os.name == 'nt':
        root = Path(os.environ['LOCALAPPDATA'])
        path = root / 'Sawyer' / 'bin' / 'sawyer.exe'
        require(not root.drive.startswith('\\') and root == Path.home() / 'AppData' / 'Local',
                'Expected local user profile')
    else:
        root = Path.home()
        path = root / '.local' / 'bin' / 'sawyer'
    require(root.is_absolute() and root != root.parent and '..' not in root.parts
            and str(root).isprintable(), 'Unsafe home')
    for directory in reversed(path.parents):
        if directory.is_relative_to(root) and directory != root:
            directory.mkdir(mode=0o700, exist_ok=True)
        info = directory.lstat()
        require(stat.S_ISDIR(info.st_mode) and not (getattr(info, 'st_file_attributes', 0)
                & stat.FILE_ATTRIBUTE_REPARSE_POINT), f'Unsafe directory: {directory}')
        if os.name != 'nt':
            require(info.st_uid in (0, os.getuid()) and
                    (not info.st_mode & 0o022 or (info.st_mode & stat.S_ISVTX and directory in root.parents)),
                    f'Untrusted directory: {directory}')
            if directory.is_relative_to(root):
                require(info.st_uid == os.getuid(), 'Expected user-owned directory')
    return path


@contextmanager
def locked(directory):
    lock = directory / '.sawyer-install.lock'
    try:
        lock.mkdir(mode=0o700)
    except FileExistsError:
        raise ValueError(f'Installer busy or stale lock: {lock}') from None
    try:
        with tempfile.TemporaryDirectory(dir=lock) as tmp:
            yield Path(tmp)
    finally:
        lock.rmdir()


def present(path):
    try:
        path.lstat()
        return True
    except FileNotFoundError:
        return False


def identity(path):
    info = release.regular(path)
    if os.name != 'nt':
        require(info.st_uid == os.getuid() and not info.st_mode & 0o022, REFUSE)
    require(info.st_ino, REFUSE)
    return [info.st_dev, info.st_ino, release.digest(path)]


def current(binary, receipt):
    if not present(receipt):
        require(not present(binary), REFUSE)
        return None, None
    release.regular(receipt, 4096)
    stamp = identity(receipt)
    data = json.loads(receipt.read_bytes(), object_pairs_hook=release.unique)
    require(data['owner'] == OWNER and data['path'] == str(binary) and present(binary), REFUSE)
    actual = identity(binary)
    # An interrupted swap can leave two records. Only the live file can select one.
    records = data['records']
    require(isinstance(records, list) and 1 <= len(records) <= 2, REFUSE)
    matches = [r for r in records if r['identity'] == actual]
    require(len(matches) == 1, REFUSE)
    record = matches[0]
    release.stable(record['tag'])
    if record['previous'] is not None:
        release.stable(record['previous'])
    return record, stamp


def save(tmp, receipt, binary, records, stamp):
    staged = tmp / 'receipt'
    with staged.open('x', encoding='utf-8') as out:
        staged.chmod(0o600)
        json.dump(dict(owner=OWNER, path=str(binary), records=records), out)
        out.flush()
        os.fsync(out.fileno())
    if stamp is None:
        os.link(staged, receipt)
        staged.unlink()
    else:
        require(identity(receipt) == stamp, REFUSE)
        os.replace(staged, receipt)
    return identity(receipt)


def apply(action, version='stable', pin=None):
    machine = target()
    binary = destination()
    receipt = binary.with_name('.sawyer-install.json')
    with locked(binary.parent) as tmp:
        old, stamp = current(binary, receipt)
        if action == 'install':
            require(not old, 'Already installed. Use update.')
        else:
            require(old, 'No standalone installation. Use the original installer.')
        if action == 'remove':
            require(identity(binary) == old['identity'], REFUSE)
            binary.unlink()
            require(identity(receipt) == stamp, REFUSE)
            receipt.unlink()
            print(f'Removed {binary}')
            return
        if action == 'rollback':
            require(old['previous'], 'No previous version')
            version = old['previous']
        tag, hashes = release.metadata(tmp, version)
        if old:
            if old['tag'] == tag:
                print(f'Already installed: {tag}')
                return
            if version == 'stable':
                require(tuple(map(int, tag[1:].split('.'))) > tuple(map(int, old['tag'][1:].split('.'))),
                        'Use an explicit version for a downgrade')
        candidate = release.unpack(tmp, tag, hashes, machine)
        file_id = identity(candidate)
        release.check_binary(candidate, tag, machine, pin)
        require(identity(candidate) == file_id and current(binary, receipt) == (old, stamp), REFUSE)
        new = dict(identity=file_id, tag=tag, previous=old['tag'] if old else None)
        pending = save(tmp, receipt, binary, [old, new] if old else [new], stamp)
        try:
            if old:
                require(identity(binary) == old['identity'], REFUSE)
                os.replace(candidate, binary)
            else:
                os.link(candidate, binary)
        except OSError:
            if old:
                save(tmp, receipt, binary, [old], pending)
            elif identity(receipt) == pending:
                receipt.unlink()
            raise
        if old:
            save(tmp, receipt, binary, [new], pending)
        else:
            candidate.unlink()
        require(identity(binary) == file_id, REFUSE)
        print(f'Installed {tag}: {binary}\nAdd this directory to PATH: {binary.parent}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('install', 'update', 'rollback', 'remove'))
    parser.add_argument('--version', help='stable or vX.Y.Z')
    parser.add_argument('--publisher-sha256')
    args = parser.parse_args()
    if args.action in ('rollback', 'remove') and args.version is not None:
        parser.error('This action does not accept --version')
    try:
        if args.version != 'stable' and args.version is not None:
            release.stable(args.version)
        apply(args.action, args.version or 'stable', args.publisher_sha256)
    except Exception as exc:
        sys.exit(f'Sawyer installer: {exc}')
