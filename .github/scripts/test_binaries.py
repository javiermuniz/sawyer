import hashlib
import json
import tomllib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import audit
import binaries
import configure_beta
import evidence
import publish


SHA = 'a' * 40
RUNTIME = 'b' * 40
CARGO = {'workspace': {'package': {'version': '0.2.0'}}}
SOURCE = 'git+https://github.com/javiermuniz/sawyer-runtime.git?tag=v0.4.1#' + RUNTIME
LOCK = {'package': [{'name': 'sawyer-runtime', 'source': SOURCE}]}


class Release(unittest.TestCase):
    def test_release_identity(self):
        for tag in ['dev-' + SHA, 'v0.2.0']:
            data = binaries.manifest(SHA, tag, CARGO, LOCK)
            self.assertEqual(data['release'], tag)
            self.assertEqual(data['commit'], SHA)
            self.assertEqual(data['runtime_commit'], RUNTIME)
            self.assertEqual(data['assets']['x86_64-pc-windows-msvc'], 'sawyer-x86_64-pc-windows-msvc.zip')
            self.assertEqual(len(data['assets']), 6)
        for tag in ['latest', 'v0.2.1', 'dev-' + RUNTIME]:
            with self.assertRaises(ValueError):
                binaries.manifest(SHA, tag, CARGO, LOCK)

    def test_beta_source_and_identity(self):
        tag = 'v0.2.0-beta.1'
        cargo = {'workspace': {'package': {'version': tag[1:]}}}
        data = binaries.manifest(SHA, tag, cargo, LOCK)
        self.assertEqual(data['version'], tag[1:])
        for name, package in [('v0.2.0', cargo), (tag, CARGO), (tag + '0', cargo)]:
            with self.assertRaises(ValueError):
                binaries.manifest(SHA, name, package, LOCK)
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / 'manifest.json').write_text(json.dumps(data))
            for name in [*data['assets'].values(), *binaries.EVIDENCE, 'SHA256SUMS.txt']:
                (folder / name).write_bytes(b'asset')
            with self.assertRaises(ValueError):
                binaries.inventory(folder, public=True, final=True)
            (folder / 'source.tar.gz').write_bytes(b'source')
            binaries.inventory(folder, public=True, final=True)

    def test_missing_or_mixed_runtime(self):
        for packages in [[], [{'name': 'sawyer-runtime'}],
                         [{'name': 'sawyer-runtime', 'source': SOURCE.replace('javiermuniz', 'other')}],
                         [*LOCK['package'], {'name': 'sawyer-runtime-host', 'source': SOURCE.replace('javiermuniz', 'untrusted')}],
                         [*LOCK['package'], {'name': 'sawyer-runtime-host', 'source': SOURCE[:-1] + '1'}]]:
            with self.assertRaises(ValueError):
                binaries.manifest(SHA, 'v0.2.0', CARGO, {'package': packages})

    def test_inventory(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            data = binaries.manifest(SHA, 'v0.2.0', CARGO, LOCK)
            (directory / 'manifest.json').write_text(json.dumps(data))
            for name in data['assets'].values():
                (directory / name).write_bytes(b'archive')
            binaries.inventory(directory)
            guest = directory / data['assets']['aarch64-unknown-linux-musl']
            guest.write_bytes(b'')
            with self.assertRaises(ValueError):
                binaries.inventory(directory)
            guest.unlink()
            with self.assertRaises(ValueError):
                binaries.inventory(directory)

    def test_handshake(self):
        for protocol, version, accepted in [(1, '0.2.0', True), (2, '0.2.0', False), (1, '0.1.0', False)]:
            result = dict(protocolVersion=protocol, agentInfo=dict(name='sawyer', version=version))
            reply = json.dumps(dict(jsonrpc='2.0', id=1, result=result))
            with patch('subprocess.check_output', side_effect=['sawyer 0.2.0\n', reply]):
                if accepted:
                    binaries.smoke(Path('sawyer'), '0.2.0')
                else:
                    with self.assertRaises(ValueError):
                        binaries.smoke(Path('sawyer'), '0.2.0')


class PublicRelease(unittest.TestCase):
    @staticmethod
    def policy(name, tag, reviewer=None, bypass=False, kind='tag'):
        reviews = [] if reviewer is None else [dict(type='required_reviewers', reviewers=[
            dict(type='User', reviewer=dict(login=reviewer))])]
        env = dict(name=name, can_admins_bypass=bypass, protection_rules=reviews,
                   deployment_branch_policy=dict(protected_branches=False, custom_branch_policies=True))
        rules = dict(total_count=1, branch_policies=[dict(type=kind, name=tag)])
        return [json.dumps(env), json.dumps(rules)]

    def test_only_stable_publication_requires_approval(self):
        tag = 'v0.2.1'
        policies = self.policy('stable-release', tag, 'javiermuniz')
        for name in ('apple-signing', 'windows-signing', 'provenance'):
            policies.extend(self.policy(name, tag))
        with patch('subprocess.check_output', side_effect=policies) as read:
            configure_beta.check_stable(tag)
            self.assertEqual(read.call_count, 8)
        for invalid in ['v*', 'main', 'v0.2', 'v0.02.1', binaries.BETA_TAG]:
            with patch('subprocess.check_output') as read, self.assertRaises(SystemExit):
                configure_beta.check_stable(invalid)
            read.assert_not_called()

    def test_release_policy_refuses_wrong_reviewers_tags_and_bypass(self):
        tag = 'v0.2.1'
        for name, actual, reviewer, bypass, kind in [
            ('stable-release', tag, None, False, 'tag'),
            ('stable-release', tag, 'other', False, 'tag'),
            ('provenance', tag, 'javiermuniz', False, 'tag'),
            ('apple-signing', 'v0.2.0', None, False, 'tag'),
            ('apple-signing', 'v*', None, False, 'tag'),
            ('windows-signing', tag, None, True, 'tag'),
            ('windows-signing', tag, None, False, 'branch'),
        ]:
            policy = self.policy(name, actual, reviewer, bypass, kind)
            with patch('subprocess.check_output', side_effect=policy), self.assertRaises(SystemExit):
                configure_beta.check_environment(name, tag)
        beta = ('beta-apple-signing', binaries.BETA_TAG)
        with patch('subprocess.check_output', side_effect=self.policy(*beta, 'javiermuniz')):
            configure_beta.check_environment(*beta)
        with patch('subprocess.check_output', side_effect=self.policy(*beta)), self.assertRaises(SystemExit):
            configure_beta.check_environment(*beta)

    def test_owner_transition_and_evidence(self):
        data = binaries.manifest(SHA, 'v0.2.0', CARGO, LOCK, binaries.PUBLIC)
        private = binaries.manifest(SHA, 'v0.2.0', CARGO, LOCK)
        self.assertEqual(data, dict(private, repository=binaries.PUBLIC))
        with self.assertRaises(ValueError):
            binaries.manifest(SHA, 'v0.2.0', CARGO, LOCK, 'fork/sawyer')
        legacy = dict(package=[dict(name='sawyer-runtime', source=SOURCE.replace('javiermuniz', 'untrusted'))])
        with self.assertRaises(ValueError):
            binaries.manifest(SHA, 'v0.2.0', CARGO, legacy, binaries.PUBLIC)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'manifest.json').write_text(json.dumps(data))
            for name in data['assets'].values():
                (root / name).write_bytes(b'archive')
            with self.assertRaises(ValueError):
                binaries.inventory(root, public=True)
            for name in binaries.EVIDENCE:
                (root / name).write_bytes(b'evidence')
            with self.assertRaises(ValueError):
                binaries.inventory(root, public=True)
            (root / 'source.tar.gz').write_bytes(b'source')
            binaries.inventory(root, public=True)
            with self.assertRaises(ValueError):
                binaries.inventory(root)
            data['assets'][binaries.TARGETS[0]] = data['assets'][binaries.TARGETS[1]]
            (root / 'manifest.json').write_text(json.dumps(data))
            with self.assertRaises(ValueError):
                binaries.inventory(root, public=True)

    def test_mcp_requires_reviewed_transports(self):
        package = dict(name='rmcp', version='3.16.0', source=audit.REGISTRY, id='fixture')
        node = dict(id='fixture', features=['client', 'transport-async-rw'])
        graph = dict(packages=[package], resolve=dict(nodes=[node]))
        audit.check_transport(graph)
        for feature in ('transport-streamable-http-client-reqwest',
                        'transport-streamable-http-client-unix-socket', 'auth', 'unknown'):
            enabled = dict(node, features=node['features'] + [feature])
            with self.assertRaises(ValueError):
                audit.check_transport(dict(graph, resolve=dict(nodes=[enabled])))
        for packages in ([], [package, package], [dict(package, version='1.8.0')],
                         [dict(package, version='2.2.0')],
                         [dict(package, source='untrusted')]):
            with self.assertRaises(ValueError):
                audit.check_transport(dict(graph, packages=packages))
        with self.assertRaises(ValueError):
            audit.check_transport(dict(graph, resolve=dict(nodes=[])))

    def test_exact_trusted_ci(self):
        run = dict(head_sha=SHA, event='push', head_branch='main', status='completed', conclusion='success',
                   head_repository=dict(full_name=binaries.PUBLIC), path='.github/workflows/ci.yml',
                   id=123, run_attempt=2)
        jobs = [dict(name=n, conclusion='success') for n in
                ('ubuntu-latest', 'windows-latest', 'macos-latest', 'Replay the model traces on the real code')]
        with patch.object(publish, 'api', side_effect=[dict(workflow_runs=[run]), dict(jobs=jobs)]):
            publish.qualify(SHA, binaries.PUBLIC)
        for changes in [dict(head_sha=RUNTIME), dict(event='pull_request'), dict(head_branch='other'),
                        dict(conclusion='failure'), dict(status='queued'), dict(path='fake.yml'),
                        dict(head_repository=dict(full_name='fork/sawyer'))]:
            with patch.object(publish, 'api', return_value=dict(workflow_runs=[dict(run, **changes)])):
                with self.assertRaises(ValueError):
                    publish.qualify(SHA, binaries.PUBLIC)
        jobs[0]['conclusion'] = 'skipped'
        with patch.object(publish, 'api', side_effect=[dict(workflow_runs=[run]), dict(jobs=jobs)]):
            with self.assertRaises(ValueError):
                publish.qualify(SHA, binaries.PUBLIC)

    def test_draft_targets_the_checked_commit(self):
        tag = 'v0.2.0'
        with tempfile.TemporaryDirectory() as tmp, patch.dict('os.environ', GITHUB_REPOSITORY=binaries.PUBLIC):
            directory = Path(tmp)
            data = binaries.manifest(SHA, tag, CARGO, LOCK)
            (directory / 'manifest.json').write_text(json.dumps(data), encoding='utf-8')
            with patch.object(publish, 'api', side_effect=[{'sha': SHA}, {'id': 1}]), \
                    patch.object(publish, 'gh', side_effect=['[[]]', '', '{"apiUrl":"releases/1"}']) as gh, \
                    patch.object(publish, 'resume'):
                publish.publish(directory, tag, SHA)
            gh.assert_any_call('release', 'create', tag, '--draft', '--verify-tag', '--target', SHA,
                               '--title', 'Sawyer ' + tag, '--generate-notes')

    def test_interrupted_upload_and_retry(self):
        asset = dict(name='a', digest='sha256:a', state='uploaded')
        draft = dict(id=1, tag_name='v1.0.0', draft=True, assets=[asset])
        digests = {'a': 'sha256:a', 'b': 'sha256:b'}
        args = (draft, Path('dist'), 'v1.0.0', SHA, digests)
        with patch.object(publish, 'gh', side_effect=OSError) as gh:
            with self.assertRaises(OSError):
                publish.resume(*args)
            gh.assert_called_once_with('release', 'upload', 'v1.0.0', str(Path('dist/b')))
        with patch.object(publish, 'gh') as gh, patch.object(publish, 'api', return_value=draft):
            with self.assertRaises(ValueError):
                publish.resume(*args)
            self.assertEqual(gh.call_count, 1)
        draft['assets'].append(dict(asset, name='b', digest='sha256:b'))
        published = dict(draft, immutable=True, draft=False, prerelease=False)
        with patch.object(publish, 'gh') as gh, patch.object(
                publish, 'api', side_effect=[draft, dict(sha=SHA), published]):
            publish.resume(*args)
            self.assertEqual(gh.call_count, 1)
            self.assertIn('PATCH', gh.call_args.args)
            self.assertIn('prerelease=false', gh.call_args.args)
            self.assertIn('make_latest=true', gh.call_args.args)
        for change in [dict(immutable=False), dict(prerelease=True), dict(assets=[]), dict(tag_name='v1.0.1')]:
            with patch.object(publish, 'gh'), patch.object(
                    publish, 'api', side_effect=[draft, dict(sha=SHA), dict(published, **change)]):
                with self.assertRaises(ValueError):
                    publish.resume(*args)
        for changed in [dict(draft, draft=False), dict(draft, tag_name='v1.0.1'),
                        dict(draft, assets=[dict(asset, digest='sha256:altered')])]:
            with patch.object(publish, 'gh') as gh, self.assertRaises(ValueError):
                publish.resume(changed, *args[1:])
            gh.assert_not_called()
        with self.assertRaises(ValueError):
            binaries.manifest(SHA, 'v0.2.1', CARGO, LOCK)
        corrected = {'workspace': {'package': {'version': '0.2.1'}}}
        binaries.manifest(RUNTIME, 'v0.2.1', corrected, LOCK)

    def test_beta_cannot_become_latest(self):
        asset = dict(name='a', digest='sha256:a', state='uploaded')
        draft = dict(id=1, tag_name=binaries.BETA_TAG, draft=True, assets=[asset])
        published = dict(draft, draft=False, immutable=True, prerelease=True)
        args = (draft, Path('dist'), binaries.BETA_TAG, SHA, {'a': 'sha256:a'})
        with patch.object(publish, 'gh') as gh, patch.object(
                publish, 'api', side_effect=[draft, dict(sha=SHA), published]):
            publish.resume(*args)
            self.assertEqual(gh.call_count, 1)
            self.assertIn('prerelease=true', gh.call_args.args)
            self.assertIn('make_latest=false', gh.call_args.args)
        for failure in [dict(immutable=False), dict(prerelease=False), dict(assets=[])]:
            with patch.object(publish, 'gh'), patch.object(
                    publish, 'api', side_effect=[draft, dict(sha=SHA), dict(published, **failure)]):
                with self.assertRaises(ValueError):
                    publish.resume(*args)

    def test_sawyer_license_is_version_three_only(self):
        root = Path(__file__).resolve().parents[2]
        workspace = tomllib.loads((root / 'Cargo.toml').read_text())['workspace']
        self.assertEqual(evidence.license_expression(workspace['package']['license'], workspace=True),
                         'AGPL-3.0-only')
        self.assertEqual(hashlib.sha256((root / 'LICENSE').read_bytes()).hexdigest(),
                         '0d96a4ff68ad6d4b6f1f30f713b18d5184912ba8dd389f86aa7710db079abcb0')
        for member in workspace['members']:
            package = tomllib.loads((root / member / 'Cargo.toml').read_text())['package']
            self.assertEqual(package['license'], {'workspace': True})
        for other in ['MIT', 'AGPL-3.0-or-later', None]:
            with self.assertRaises(ValueError):
                evidence.license_expression(other, workspace=True)
        with self.assertRaises(ValueError):
            evidence.license_expression('AGPL-3.0-only')

    def test_runtime_license_stops_at_nearest_checkout(self):
        with tempfile.TemporaryDirectory() as tmp:
            outer = Path(tmp)
            checkout = outer / 'cache' / 'runtime'
            package = checkout / 'crates' / 'host'
            package.mkdir(parents=True)
            (outer / '.git').mkdir()
            (outer / 'LICENSE').write_text('Unrelated notice')
            (checkout / '.git').mkdir()
            runtime = dict(id='fixture', name='sawyer-runtime-host', version='1', license='MIT',
                           manifest_path=str(package / 'Cargo.toml'), source=SOURCE)
            lock = dict(package=[runtime])
            dist = outer / 'dist'
            with self.assertRaisesRegex(ValueError, 'Missing runtime license'):
                evidence.evidence([runtime], lock, dist)
            (checkout / 'LICENSE').write_text('Runtime notice')
            evidence.evidence([runtime], lock, dist)
            text = (dist / 'NOTICES.txt').read_text()
            self.assertEqual(text.count('Runtime notice'), 1)
            self.assertNotIn('Unrelated notice', text)

    def test_evidence_requires_licenses_and_notices(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = root / 'dist'
            root = root / 'package'
            root.mkdir()
            package = dict(id='fixture', name='fixture', version='1', license='MIT/Apache-2.0',
                           manifest_path=str(root / 'Cargo.toml'), source='registry+https://github.com/rust-lang/crates.io-index')
            lock = dict(package=[dict(package, checksum=SHA)])
            nested = root / 'vendor' / 'LICENSE'
            nested.parent.mkdir()
            nested.write_text('Nested copyright')
            with self.assertRaises(ValueError):
                evidence.evidence([package], lock, dist)
            (root / 'LICENSE').write_text('Fixture copyright')
            evidence.evidence([package], lock, dist)
            component = json.loads((dist / 'sawyer.cdx.json').read_text())['components'][0]
            self.assertEqual(component['hashes'][0]['content'], SHA)
            self.assertEqual(component['licenses'][0]['expression'], 'MIT OR Apache-2.0')
            self.assertIn('Fixture copyright', (dist / 'NOTICES.txt').read_text())
            self.assertIn('vendor/LICENSE\n\nNested copyright', (dist / 'NOTICES.txt').read_text())
            for license in [None, 'MIT AND UNKNOWN', 'Proprietary', 'MIT OR (UNKNOWN AND ISC)', 'MIT OR UNKNOWN']:
                with self.assertRaises(ValueError):
                    evidence.evidence([dict(package, license=license)], lock, dist)


if __name__ == '__main__':
    unittest.main()
