"""Offline release fixtures. Never call a live GitHub endpoint."""

import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import beta
import install
import packages
import release

HERE = Path(__file__).resolve().parent


class MacSignature(unittest.TestCase):
    def test_notarization_failure_prevents_execution(self):
        for target in release.MACS:
            error = subprocess.CalledProcessError(1, 'codesign')
            with self.subTest(target=target), patch.object(subprocess, 'run', side_effect=error) as check, \
                    patch.object(subprocess, 'check_output') as execute:
                with self.assertRaises(subprocess.CalledProcessError):
                    release.check_binary(Path('sawyer'), beta.TAG, target, None)
                check.assert_called_once()
                self.assertTrue(check.call_args.kwargs['check'])
                command, = check.call_args.args
                self.assertEqual(command[:4], ['/usr/bin/codesign', '--verify', '--strict', '--check-notarization'])
                self.assertIn('anchor apple generic', command[4])
                self.assertIn('certificate leaf[field.1.2.840.113635.100.6.1.13] exists and notarized', command[4])
                execute.assert_not_called()


class Fixtures(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix='Sawyer test ')
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        local = self.home / 'AppData' / 'Local'
        local.mkdir(parents=True)
        self.enterContext(patch.dict(os.environ, HOME=str(self.home), USERPROFILE=str(self.home),
                                     LOCALAPPDATA=str(local)))
        self.enterContext(patch.object(release, 'gh', side_effect=self.gh))
        self.binary = install.destination()
        self.receipt = self.binary.with_name('.sawyer-install.json')
        self.latest = 'v2.0.0'
        self.fault = None
        self.checked = []
        for tag in ('v1.0.0', self.latest):
            self.build(tag)
        if sys.platform != 'linux':
            self.enterContext(patch.object(release, 'check_binary', return_value='Fixture Publisher'))

    def build(self, tag):
        folder = self.home / tag
        folder.mkdir(exist_ok=True)
        manifest = dict(schema=1, protocol_version=1, assets=release.ASSETS, repository=release.REPO,
                        commit='a' * 40, runtime_commit='b' * 40, release=tag, version=tag[1:])
        (folder / 'manifest.json').write_text(json.dumps(manifest))
        sums = []
        content = f'#!/bin/sh\necho sawyer {tag[1:]}\n'.encode()
        for target, name in release.ASSETS.items():
            path = folder / name
            if target == release.WINDOWS:
                with zipfile.ZipFile(path, 'w') as z:
                    z.writestr('../sawyer.exe' if self.fault == 'layout' else 'sawyer.exe', content)
            else:
                with tarfile.open(path, 'w:gz') as tar:
                    item = tarfile.TarInfo('sawyer')
                    if self.fault == 'layout':
                        item.type = tarfile.SYMTYPE
                        item.linkname = '../outside'
                    else:
                        item.size = len(content)
                    tar.addfile(item, io.BytesIO(content))
            sums.append(f'{release.digest(path)}  {name}\n')
        (folder / 'SHA256SUMS.txt').write_text(''.join(sums), encoding='ascii')

    def gh(self, *args):
        if args[0] == 'api':
            self.assertEqual(args[1:3], ('--hostname', 'github.com'))
            self.assertTrue(args[3].startswith('repos/javiermuniz/sawyer/'))
            if '/commits/' in args[3]:
                return b'a' * 40
            tag = args[3].split('/')[-1]
            return json.dumps(dict(tag_name=self.latest if tag == 'latest' else tag,
                                   prerelease=tag == beta.TAG and self.fault != 'stable',
                                   draft=self.fault == 'draft', immutable=self.fault != 'mutable'))
        if args[0] == 'attestation':
            self.assertEqual(args[1], 'verify')
            self.assertEqual(Path(args[2]).name, release.ASSETS[install.target()])
            self.assertEqual(args[3:], ('--repo', 'javiermuniz/sawyer', '--source-ref',
                                        'refs/tags/' + beta.TAG, '--source-digest', 'a' * 40,
                                        '--signer-workflow', 'javiermuniz/sawyer/.github/workflows/release.yml'))
            if self.fault == 'provenance':
                raise ValueError('Untrusted workflow')
            self.checked.append('provenance')
            return b''
        self.assertEqual(args[0], 'release')
        self.assertIn('github.com/javiermuniz/sawyer', args)
        if args[1] == 'verify-asset':
            self.checked.append(Path(args[3]).name)
            if self.fault == 'untrusted':
                raise ValueError('No attestation')
            return b''
        self.assertEqual(args[1], 'download')
        name = args[6]
        dest = Path(args[-1]) / name
        dest.write_bytes((self.home / args[2] / name).read_bytes())
        if name.startswith('sawyer-'):
            if self.fault == 'interrupted':
                raise OSError('Interrupted')
            if self.fault == 'tamper':
                dest.write_bytes(b'bad')
        return b''

    def test_beta_is_separate_and_never_overwrites(self):
        self.build(beta.TAG)
        self.binary.write_bytes(b'other installation')
        path = beta.apply()
        self.assertEqual(path, self.binary.with_name('sawyer-beta' + self.binary.suffix))
        self.assertEqual(self.checked, ['manifest.json', 'SHA256SUMS.txt', release.ASSETS[install.target()],
                                        'provenance'])
        self.assertEqual(self.binary.read_bytes(), b'other installation')
        self.assertFalse(self.receipt.exists())
        with self.assertRaises(ValueError):
            beta.apply()
        with self.assertRaises(ValueError):
            release.metadata(self.home, beta.TAG)

    def test_beta_refuses_unsafe_downloads(self):
        for fault in ('stable', 'mutable', 'draft', 'provenance', 'untrusted', 'tamper', 'layout'):
            self.fault = fault
            self.build(beta.TAG)
            with self.subTest(fault=fault), self.assertRaises(ValueError):
                beta.apply()
            self.assertFalse(self.binary.with_name('sawyer-beta' + self.binary.suffix).exists())

    def test_lifecycle(self):
        session = self.home / 'session'
        session.write_text('history')
        install.apply('install', 'v1.0.0')
        self.assertEqual(self.checked, ['manifest.json', 'SHA256SUMS.txt', release.ASSETS[install.target()]])
        old = self.binary.read_bytes()
        install.apply('update')
        self.assertNotEqual(old, self.binary.read_bytes())
        install.apply('rollback')
        self.assertEqual(old, self.binary.read_bytes())
        install.apply('remove')
        self.assertFalse(self.binary.exists())
        self.assertFalse(self.receipt.exists())
        self.assertEqual(session.read_text(), 'history')

    def test_failure_preserves_owned_copy(self):
        install.apply('install', 'v1.0.0')
        old = self.binary.read_bytes()
        for fault in ('mutable', 'untrusted', 'interrupted', 'tamper', 'layout'):
            self.fault = fault
            self.build(self.latest)
            with self.subTest(fault=fault), self.assertRaises((ValueError, OSError)):
                install.apply('update')
            self.assertEqual(old, self.binary.read_bytes())
        with install.locked(self.binary.parent), self.assertRaises(ValueError):
            install.apply('remove')

    def test_locked_binary(self):
        install.apply('install', 'v1.0.0')
        replace = os.replace

        def locked(src, dest):
            if dest == self.binary:
                raise PermissionError('Busy')
            return replace(src, dest)

        with patch.object(os, 'replace', locked), self.assertRaises(PermissionError):
            install.apply('update')
        self.assertEqual(install.current(self.binary, self.receipt)[0]['tag'], 'v1.0.0')
        install.apply('update')

    def test_interrupted_receipt_commit(self):
        install.apply('install', 'v1.0.0')
        save = install.save

        def crash(tmp, receipt, binary, records, stamp):
            if len(records) == 1:
                raise OSError('Interrupted')
            return save(tmp, receipt, binary, records, stamp)

        with patch.object(install, 'save', crash), self.assertRaises(OSError):
            install.apply('update')
        install.apply('rollback')
        self.assertEqual(install.current(self.binary, self.receipt)[0]['tag'], 'v1.0.0')

    def test_foreign(self):
        self.binary.write_bytes(b'managed')
        for action in ('install', 'update', 'rollback', 'remove'):
            with self.assertRaises(ValueError):
                install.apply(action)
        self.assertEqual(self.binary.read_bytes(), b'managed')
        self.binary.unlink()
        install.apply('install')
        other = self.home / 'duplicate'
        other.write_bytes(self.binary.read_bytes())
        os.replace(other, self.binary)
        with self.assertRaises(ValueError):
            install.apply('remove')

    def test_links(self):
        install.apply('install')
        alias = self.home / 'alias'
        os.link(self.binary, alias)
        with self.assertRaises(ValueError):
            install.apply('remove')
        if os.name != 'nt':
            self.binary.unlink()
            self.binary.symlink_to(alias)
            with self.assertRaises(ValueError):
                install.apply('update')
            self.binary.parent.rename(self.home / 'original')
            self.binary.parent.symlink_to(self.home / 'original')
            with self.assertRaises(ValueError):
                install.apply('remove')

    def test_metadata(self):
        for name, text in [('manifest.json', '{"schema":1,"schema":1}'), ('SHA256SUMS.txt', 'bad')]:
            self.build(self.latest)
            (self.home / self.latest / name).write_text(text)
            with self.assertRaises(ValueError):
                install.apply('install')
        for tag in ('dev-test', 'v1.2.3-rc', '../v1.2.3', '--help'):
            with self.assertRaises(ValueError):
                install.apply('install', tag)

    def test_contract(self):
        # Compare against the packaging script, not just the installer fixture.
        import runpy
        script = HERE.parent / '.github' / 'scripts' / 'binaries.py'
        build = runpy.run_path(str(script))['manifest']
        cargo = {'workspace': {'package': {'version': '2.0.0'}}}
        source = 'git+https://github.com/javiermuniz/sawyer-runtime.git?rev=x#' + 'b' * 40
        lock = {'package': [{'name': 'sawyer-runtime', 'source': source}]}
        data = build('a' * 40, self.latest, cargo, lock)
        self.assertEqual(data['assets'], release.ASSETS)
        data['repository'] = release.REPO
        path = self.home / self.latest / 'manifest.json'
        self.assertEqual(data, json.loads(path.read_text()))
        for field, value in [('schema', True), ('protocol_version', 2), ('release', 'v1.0.0'),
                             ('repository', 'untrusted/sawyer'), ('version', '1.0.0'),
                             ('commit', 'c' * 40), ('runtime_commit', ''), ('assets', {})]:
            path.write_text(json.dumps({**data, field: value}))
            with self.subTest(field=field), self.assertRaises(ValueError):
                install.apply('install')
            self.assertFalse(self.binary.exists())

    def test_replace_during_download(self):
        install.apply('install', 'v1.0.0')
        foreign = self.home / 'foreign'
        foreign.write_bytes(b'package')
        with patch.object(release, 'check_binary', side_effect=lambda *_: os.replace(foreign, self.binary)):
            with self.assertRaises(ValueError):
                install.apply('update')
        self.assertEqual(self.binary.read_bytes(), b'package')

    def test_packages(self):
        with patch.object(release, 'check_binary', return_value='Test Publisher'):
            for channel, name, targets in [('homebrew', 'sawyer.rb', release.MACS),
                                           ('winget', 'JavierMuniz.Sawyer.yaml', [release.WINDOWS])]:
                out = self.home / channel
                packages.stage(channel, self.latest, out)
                text = (out / name).read_text()
                self.assertIn('License: AGPL-3.0-only' if channel == 'winget' else 'license "AGPL-3.0-only"', text)
                for target in targets:
                    self.assertIn(packages.url(self.latest, target), text)
                    archive = self.home / self.latest / release.ASSETS[target]
                    self.assertIn(release.digest(archive), text.lower())
                if channel == 'winget':
                    self.assertIn('PortableCommandAlias: sawyer', text)
                    self.assertIn('Test Publisher', text)
            self.fault = 'tamper'
            with self.assertRaises(ValueError):
                packages.stage('winget', self.latest, self.home / 'bad')

    def test_platforms(self):
        for system, cpu, libc, expected in [('Darwin', 'arm64', '', release.MACS[0]),
                                            ('Darwin', 'x86_64', '', release.MACS[1]),
                                            ('Windows', 'AMD64', '', release.WINDOWS),
                                            ('Linux', 'aarch64', '', release.TARGETS[5]),
                                            ('Linux', 'x86_64', 'glibc 2.35', release.TARGETS[3]),
                                            ('Linux', 'x86_64', 'glibc 2.31', release.TARGETS[4])]:
            with patch('platform.system', return_value=system), patch('platform.machine', return_value=cpu), \
                    patch.object(os, 'confstr', create=True, return_value=libc):
                self.assertEqual(install.target(), expected)
        with patch('platform.system', return_value='FreeBSD'), self.assertRaises(ValueError):
            install.apply('install')

    def test_wrapper_removal(self):
        install.apply('install')
        command = (['pwsh', '-NoProfile', '-File', str(HERE / 'install.ps1')] if os.name == 'nt'
                   else ['sh', str(HERE / 'install.sh')])
        subprocess.run([*command, 'remove'], check=True)
        self.assertFalse(self.binary.exists())


if __name__ == '__main__':
    unittest.main()
