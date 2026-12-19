"""Check stable Sawyer releases before installation or package generation."""

import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tarfile
import zipfile

REPO = 'javiermuniz/sawyer'
WINDOWS = 'x86_64-pc-windows-msvc'
MACS = ('aarch64-apple-darwin', 'x86_64-apple-darwin')
TARGETS = (*MACS, WINDOWS, 'x86_64-unknown-linux-gnu',
           'x86_64-unknown-linux-musl', 'aarch64-unknown-linux-musl')
ASSETS = {t: 'sawyer-' + t + ('.zip' if t == WINDOWS else '.tar.gz') for t in TARGETS}
MAX_SIZE = 512 * 1024 * 1024


def require(ok, message):
    if not ok:
        raise ValueError(message)


def stable(tag):
    require(isinstance(tag, str) and re.fullmatch(r'v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}', tag),
            'Expected a stable vX.Y.Z tag')
    return tag


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), 'Duplicate JSON field')
    return result


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def regular(path, limit=MAX_SIZE):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and
            not (getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)
            and 0 < info.st_size <= limit, f'Unsafe file: {path}')
    return info


def gh(*args):
    return subprocess.check_output(['gh', *args], env={**os.environ, 'GH_HOST': 'github.com',
                                   'GH_PROMPT_DISABLED': '1'}, timeout=300)


def download(folder, tag, name, limit):
    path = folder / name
    repo = 'github.com/' + REPO
    gh('release', 'download', tag, '-R', repo, '--pattern', name, '--dir', str(folder))
    regular(path, limit)
    gh('release', 'verify-asset', tag, str(path), '-R', repo)
    return path


def metadata(folder, requested):
    endpoint = 'latest' if requested == 'stable' else 'tags/' + stable(requested)
    release = json.loads(gh('api', '--hostname', 'github.com', f'repos/{REPO}/releases/{endpoint}'),
                         object_pairs_hook=unique)
    tag = stable(release['tag_name'])
    require(requested in ('stable', tag) and release['immutable'] is True and
            release['draft'] is False and release['prerelease'] is False, 'Not an immutable stable release')
    _, hashes = checked_manifest(folder, tag)
    return tag, hashes


def checked_manifest(folder, tag):
    manifest = download(folder, tag, 'manifest.json', 65536)
    sums = download(folder, tag, 'SHA256SUMS.txt', 4096)
    data = json.loads(manifest.read_text('utf-8'), object_pairs_hook=unique)
    for key in ('schema', 'protocol_version'):
        require(type(data[key]) is int and data[key] == 1, 'Unsupported release schema or protocol')
    require(data['repository'] == REPO and data['release'] == tag and data['version'] == tag[1:]
            and data['assets'] == ASSETS, 'Release identity or inventory mismatch')
    for key in ('commit', 'runtime_commit'):
        require(re.fullmatch('[0-9a-f]{40}', data[key]), 'Invalid revision')
    commit = gh('api', '--hostname', 'github.com', f'repos/{REPO}/commits/{tag}', '--jq', '.sha')
    require(commit.decode().strip() == data['commit'], 'Tag revision mismatch')
    hashes = {}
    for line in sums.read_text('ascii').splitlines():
        match = re.fullmatch(r'([0-9a-f]{64})  (\S+)', line)
        require(match and match[2] not in hashes, 'Invalid checksum entry')
        hashes[match[2]] = match[1]
    require(hashes.keys() == set(ASSETS.values()), 'Wrong checksum inventory')
    return data['commit'], hashes


def unpack(folder, tag, hashes, target):
    name = ASSETS[target]
    archive = download(folder, tag, name, MAX_SIZE)
    require(digest(archive) == hashes[name], 'Archive checksum mismatch')
    dest = folder / target
    dest.mkdir()
    binary = dest / ('sawyer.exe' if target == WINDOWS else 'sawyer')
    # Never let the archive select a destination, mode, or link target.
    if target == WINDOWS:
        with zipfile.ZipFile(archive) as z:
            item, = z.infolist()
            require(item.orig_filename == binary.name and stat.S_IFMT(item.external_attr >> 16)
                    in (0, stat.S_IFREG) and not item.external_attr & 0x400, 'Unsafe ZIP member')
            with z.open(item) as source:
                copy(source, binary, item.file_size)
    else:
        with tarfile.open(archive, 'r:gz') as tar:
            item = tar.next()
            require(item and item.name == binary.name and item.type in (tarfile.REGTYPE, tarfile.AREGTYPE)
                    and item.sparse is None, 'Unsafe tar member')
            with tar.extractfile(item) as source:
                copy(source, binary, item.size)
            require(tar.next() is None, 'Extra archive member')
    binary.chmod(0o755)
    return binary


def copy(source, dest, size):
    require(0 < size <= MAX_SIZE, 'Invalid binary size')
    with dest.open('xb') as output:
        while size:
            chunk = source.read(min(1024 * 1024, size))
            require(chunk, 'Truncated binary')
            output.write(chunk)
            size -= len(chunk)
        require(not source.read(1), 'Oversized binary')


def check_binary(binary, tag, target, pin):
    publisher = None
    if target == WINDOWS:
        require(os.name == 'nt' and pin and re.fullmatch('[a-fA-F0-9]{64}', pin),
                'Windows requires the reviewed signer certificate SHA-256')
        command = r'''
$ErrorActionPreference = 'Stop'
$s = Get-AuthenticodeSignature -LiteralPath $env:SAWYER_FILE
if ($s.Status -ne 'Valid' -or !$s.TimeStamperCertificate) { throw 'Invalid signature or timestamp' }
$hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($s.SignerCertificate.RawData))
if ($hash -ne $env:SAWYER_PIN) { throw 'Wrong publisher certificate' }
$s.SignerCertificate.GetNameInfo('SimpleName', $false)
'''
        publisher = subprocess.check_output(['pwsh', '-NoProfile', '-NonInteractive', '-Command', command],
                                            env={**os.environ, 'SAWYER_FILE': str(binary), 'SAWYER_PIN': pin},
                                            timeout=60).decode().strip()
        require(publisher and publisher.isprintable(), 'Invalid publisher')
    elif target in MACS:
        # spctl assesses app bundles. Require Apple's Developer ID chain and notarization for this CLI.
        requirement = ('anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists '
                       'and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and notarized')
        subprocess.run(['/usr/bin/codesign', '--verify', '--strict', '--check-notarization',
                        '-R=' + requirement, str(binary)], check=True)
    actual = subprocess.check_output([str(binary), '--version'], timeout=30).decode().strip()
    require(actual == 'sawyer ' + tag[1:], 'Wrong Sawyer version')
    return publisher
