"""Prepare one Sawyer release from a trusted revision and exercise each archive."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile


TARGETS = (
    'aarch64-apple-darwin', 'x86_64-apple-darwin', 'x86_64-pc-windows-msvc',
    'x86_64-unknown-linux-gnu', 'x86_64-unknown-linux-musl', 'aarch64-unknown-linux-musl',
)


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


PUBLIC = 'javiermuniz/sawyer'
BETA_TAG = 'v0.2.0-beta.1'
EVIDENCE = {'sawyer.cdx.json', 'NOTICES.txt'}


def assets():
    return {t: f'sawyer-{t}' + ('.zip' if 'windows' in t else '.tar.gz') for t in TARGETS}


def manifest(commit, tag, cargo, lock, repository=PUBLIC):
    require(repository == PUBLIC, 'Unexpected repository')
    require(re.fullmatch('[a-f0-9]{40}', commit), 'Expected a full source revision')
    version = cargo['workspace']['package']['version']
    require(re.fullmatch(r'\d+\.\d+\.\d+', version) or 'v' + version == BETA_TAG,
            'Invalid workspace version')
    require(tag in ('v' + version, 'dev-' + commit), 'Release name does not match the source')
    sources = {p.get('source', '') for p in lock['package']
               if p['name'] == 'sawyer-runtime' or p['name'].startswith('sawyer-runtime-')}
    require(len(sources) == 1, 'Expected one locked Sawyer runtime')
    if repository == PUBLIC:
        require(next(iter(sources)).startswith('git+https://github.com/javiermuniz/sawyer-runtime.git?'),
                'Public builds require the public runtime')
    runtime = re.fullmatch(r'git\+https://github\.com/javiermuniz/sawyer-runtime\.git\?[^#]+#([a-f0-9]{40})', sources.pop())
    require(runtime, 'Unknown Sawyer runtime source')
    return dict(schema=1, repository=repository, release=tag, commit=commit,
                version=version, runtime_commit=runtime[1], protocol_version=1,
                assets=assets())


def prepare():
    def git(*args):
        return subprocess.check_output(['git', *args], text=True).strip()

    tagged = os.environ['GITHUB_EVENT_NAME'] == 'push'
    require(os.environ['GITHUB_REF'].startswith('refs/tags/v') if tagged else
            os.environ['GITHUB_REF'] == 'refs/heads/main', 'Expected a version tag or main dispatch')
    requested = os.environ.get('REVISION', '')
    require(not tagged or not requested, 'A release tag already selects its source')
    commit = requested or git('rev-parse', 'HEAD')
    require(re.fullmatch('[a-f0-9]{40}', commit), 'Expected a full source revision')
    require(commit in git('rev-list', '--first-parent', 'origin/main').splitlines(),
            'The source must be a main revision')
    tag = os.environ['GITHUB_REF_NAME'] if tagged else 'dev-' + commit
    cargo, lock = (tomllib.loads(git('show', f'{commit}:Cargo.{suffix}')) for suffix in ('toml', 'lock'))
    data = manifest(commit, tag, cargo, lock, os.environ['GITHUB_REPOSITORY'])
    Path('manifest.json').write_text(json.dumps(data, indent=2, sort_keys=True) + '\n', encoding='utf-8')
    with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as out:
        print(f'commit={commit}', f'tag={tag}', 'version=' + data['version'],
              'beta=' + str(tag == BETA_TAG).lower(), sep='\n', file=out)


def smoke(binary, version):
    command = [str(binary.resolve())]
    actual = subprocess.check_output([*command, '--version'], text=True, timeout=30).strip()
    require(actual == 'sawyer ' + version, 'Unexpected Sawyer version')
    request = dict(jsonrpc='2.0', id=1, method='initialize', params=dict(
        protocolVersion=1, clientCapabilities={'_meta': {'dev.sawyer/host': 1}}))
    output = subprocess.check_output([*command, 'acp'], text=True, input=json.dumps(request) + '\n', timeout=30)
    reply = json.loads(output)
    result = reply['result']
    require(reply['id'] == 1 and reply['jsonrpc'] == '2.0' and result['protocolVersion'] == 1
            and result['agentInfo']['name'] == 'sawyer' and result['agentInfo']['version'] == version,
            'Unexpected ACP initialize response')


def package(target, version, legacy=False):
    windows = 'windows' in target
    name = 'sawyer.exe' if windows else 'sawyer'
    binary = Path('source/target') / target / 'release' / name
    if windows:
        with binary.open('rb') as exe:
            require(exe.read(2) == b'MZ', 'Missing DOS header')
            exe.seek(0x3c)
            exe.seek(int.from_bytes(exe.read(4), 'little'))
            require(exe.read(6) == b'PE\0\0\x64\x86', 'Expected x86-64 PE')
    else:
        binary.chmod(0o755)
    if 'linux' in target:
        machine = 'AArch64' if target.startswith('aarch64') else 'Advanced Micro Devices X86-64'
        info = subprocess.check_output(['readelf', '-hldW', binary], text=True)
        require(machine in info, 'Wrong Linux architecture')
        if target.endswith('musl'):
            require('INTERP' not in info and '(NEEDED)' not in info, 'Guest requires dynamic libraries')
        else:
            symbols = subprocess.check_output(['readelf', '-V', binary], text=True)
            for major, minor in re.findall(r'GLIBC_(\d+)\.(\d+)', symbols):
                require((int(major), int(minor)) <= (2, 35), 'Linux requires glibc newer than 2.35')
    if 'darwin' in target:
        arch = 'arm64' if target.startswith('aarch64') else 'x86_64'
        subprocess.run(['lipo', str(binary), '-verify_arch', arch], check=True)
    Path('dist').mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        if windows:
            path = Path('dist') / f'sawyer-{target}.zip'
            with zipfile.ZipFile(path, 'w', zipfile.ZIP_DEFLATED) as archive:
                archive.write(binary, name)
            with zipfile.ZipFile(path) as archive:
                archive.extract(name, tmp)
        else:
            path = Path('dist') / f'sawyer-{target}.tar.gz'
            with tarfile.open(path, 'w:gz') as archive:
                archive.add(binary, name)
            with tarfile.open(path) as archive:
                archive.extract(name, tmp, filter='data')
        extracted = Path(tmp) / name
        smoke(extracted, version)
        if not legacy:
            subprocess.run([sys.executable, Path(__file__).with_name('roundtrip.py'), extracted],
                           check=True, timeout=90)


def inventory(directory, public=False, final=False):
    data = json.loads((directory / 'manifest.json').read_text(encoding='utf-8'))
    require(data['assets'] == assets() and data['schema'] == data['protocol_version'] == 1,
            'Unexpected manifest contract')
    expected = {'manifest.json', *assets().values()}
    if public:
        expected.update(EVIDENCE)
        if data['release'] == BETA_TAG:
            require(data['version'] == BETA_TAG[1:], 'Beta version mismatch')
            expected.add('source.tar.gz')
    if final:
        expected.add('SHA256SUMS.txt')
    require({p.name for p in directory.iterdir()} == expected and
            all(p.is_file() and not p.is_symlink() and p.stat().st_size for p in directory.iterdir()),
            'Unexpected, empty or missing release file')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    actions = parser.add_subparsers(dest='action', required=True)
    actions.add_parser('prepare')
    actions.add_parser('inventory').add_argument('--final', action='store_true')
    build = actions.add_parser('package')
    build.add_argument('target', choices=TARGETS)
    build.add_argument('version')
    build.add_argument('--legacy', action='store_true')
    args = parser.parse_args()
    if args.action == 'prepare':
        prepare()
    elif args.action == 'package':
        package(args.target, args.version, args.legacy)
    else:
        inventory(Path('dist'), os.environ.get('PUBLIC_TAG') == 'true', args.final)
