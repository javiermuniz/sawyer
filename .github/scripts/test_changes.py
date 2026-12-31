"""Unit tests for .github/scripts/changes.py."""

import json
from pathlib import Path
import re
import subprocess
import unittest
from unittest.mock import patch

import changes


def shard_names(plan):
    return [shard['name'] for shard in plan['replay_shards']]


def check_workflow_pins_and_checkouts(test, workflow_text, min_checkouts):
    uses_matches = re.findall(r'^\s*-?\s*uses:\s*([^\s#]+)', workflow_text, re.MULTILINE)
    test.assertTrue(uses_matches)
    for ref in uses_matches:
        if ref == './.github/workflows/benchmarks.yml':
            continue
        test.assertRegex(ref, r'^[^@]+@[0-9a-f]{40}$', f'Action is not pinned to a 40-char SHA: {ref}')

    checkout_blocks = re.split(
        r'(?=^\s*-?\s*(?:name:.*\n\s*)?uses:\s*actions/checkout@)',
        workflow_text,
        flags=re.MULTILINE,
    )
    checkout_steps = [block for block in checkout_blocks if 'uses: actions/checkout@' in block]
    test.assertGreaterEqual(len(checkout_steps), min_checkouts)
    for block in checkout_steps:
        snippet = block.split('\n\n', 1)[0]
        test.assertIn('persist-credentials: false', snippet)


class ChangesTest(unittest.TestCase):
    def test_other_events_run_full_plan(self):
        for event in ('workflow_dispatch', ''):
            plan = changes.plan_for_event(event, 'a' * 40, 'b' * 40)
            self.assertEqual(plan, changes.full_plan())
            self.assertTrue(plan['fmt'])
            self.assertTrue(plan['scripts'])
            self.assertTrue(plan['lint'])
            self.assertTrue(plan['rust'])
            self.assertTrue(plan['replay'])
            self.assertTrue(plan['installers'])
            self.assertTrue(plan['website'])
            self.assertEqual(shard_names(plan), list(changes.ALL_SHARD_NAMES))

    def test_docs_website_and_installers_skip_all_ci_work(self):
        plan = changes.classify([
            'docs/privacy.md',
            'website/src/pages/index.astro',
            'installers/install.sh',
            'scripts/launch/check.py',
            'README.md',
            '.github/workflows/website-deploy.yml',
            '.github/workflows/website.yml',
            '.github/workflows/installers.yml',
            '.github/workflows/release.yml',
            '.github/ISSUE_TEMPLATE/bug.yml',
        ])
        self.assertFalse(plan['fmt'])
        self.assertFalse(plan['scripts'])
        self.assertFalse(plan['lint'])
        self.assertFalse(plan['rust'])
        self.assertFalse(plan['replay'])
        self.assertEqual(plan['replay_shards'], [])
        self.assertTrue(plan['installers'])
        self.assertTrue(plan['website'])

    def test_scripts_and_license_run_only_script_lint(self):
        for path in ('.github/scripts/binaries.py', '.github/scripts/audit.py'):
            plan = changes.classify([path])
            self.assertFalse(plan['fmt'])
            self.assertTrue(plan['scripts'])
            self.assertTrue(plan['lint'])
            self.assertFalse(plan['rust'])
            self.assertFalse(plan['replay'])
            self.assertFalse(plan['installers'])
            self.assertFalse(plan['website'])

        license_plan = changes.classify(['LICENSE'])
        self.assertTrue(license_plan['scripts'])
        self.assertTrue(license_plan['website'])
        self.assertFalse(license_plan['rust'])
        self.assertFalse(license_plan['installers'])

    def test_benchmarks_do_not_replace_other_work(self):
        bench = 'benchmarks/terminal-bench/run.py'
        plan = changes.classify([bench, 'benchmarks/.gitattributes'])
        self.assertTrue(plan.pop('benchmarks'))
        self.assertFalse(any(plan.values()))
        for path in ('crates/cli/src/args.rs', 'specs/agent-runtime/acp_runs.qnt',
                     'installers/install.sh', 'website/index.html', 'docs/ACP.md', 'Cargo.lock', 'Cargo.toml',
                     '.github/workflows/website.yml', '.github/workflows/installers.yml', '.github/workflows/release.yml'):
            expected = changes.classify([path])
            self.assertFalse(expected['benchmarks'])
            expected['benchmarks'] = True
            self.assertEqual(changes.classify([path, bench]), expected)
            self.assertEqual(changes.classify([bench, path]), expected)
        self.assertEqual(changes.classify(['.github/workflows/benchmarks.yml']), changes.classify([bench]))
        for path in ('benchmarks-old/run.py', ' benchmarks/run.py', 'benchmarks', 'unknown'):
            self.assertEqual(changes.classify([bench, path]), changes.full_plan())

    def test_only_pure_benchmark_pushes_skip_product_checks(self):
        bench = 'benchmarks/test.py'
        with patch.object(changes, 'changed_files') as diff:
            for event in ('pull_request', 'push'):
                diff.return_value = [bench]
                plan = changes.plan_for_event(event, 'base', 'head')
                diff.assert_called_with('base', 'head', push=event == 'push')
                self.assertEqual(plan, changes.classify([bench]))
                self.assertIn('benchmarks=true\n', changes.format_outputs(plan))
            for paths in ([], [bench, 'docs/example.md'], [bench, 'unknown'], ['.github/workflows/ci.yml']):
                diff.return_value = paths
                self.assertEqual(changes.plan_for_event('push', 'base', 'head'), changes.full_plan())
            diff.return_value = ['docs/example.md']
            self.assertEqual(changes.plan_for_event('push', 'base', 'head'), changes.full_plan(False))
            diff.side_effect = subprocess.CalledProcessError(1, ['git'])
            self.assertEqual(changes.plan_for_event('push', 'base', 'head'), changes.full_plan())
            self.assertEqual(changes.plan_for_event('push', '', 'head'), changes.full_plan())

    def test_full_triggers_run_expected_workflows(self):
        for path in (
            '.github/scripts/changes.py',
            '.github/scripts/test_changes.py',
            'Cargo.toml',
            'unknown-top-level.txt',
        ):
            self.assertEqual(changes.classify([path]), changes.full_plan(path in changes.ROUTING_FILES), path)
            self.assertEqual(changes.classify(['benchmarks/test.py', path]), changes.full_plan(), path)

        for path in (
            '.github/workflows/ci.yml',
            'Cargo.lock',
            'rust-toolchain.toml',
            'clippy.toml',
        ):
            plan = changes.classify([path])
            self.assertTrue(plan['fmt'], path)
            self.assertTrue(plan['scripts'], path)
            self.assertTrue(plan['rust'], path)
            self.assertEqual(shard_names(plan), list(changes.ALL_SHARD_NAMES), path)
            self.assertFalse(plan['installers'], path)
            self.assertFalse(plan['website'], path)

    def test_website_only_pull_request_skips_native_installers(self):
        paths = [
            'website/astro.config.mjs',
            'website/scripts/links.mjs',
            'website/src/Layout.astro',
            'website/src/pages/index.astro',
            'website/src/pages/benchmarks.astro',
            'website/src/site.css',
            'website/tests/site.spec.mjs',
        ]
        with patch.object(changes, 'changed_files', return_value=paths):
            plan = changes.plan_for_event('pull_request', 'base', 'head')
            self.assertEqual(plan, changes.classify(['website/src/pages/index.astro']))
            self.assertTrue(plan['website'])
            self.assertFalse(plan['installers'])
            self.assertEqual(changes.plan_for_event('push', 'base', 'head'), changes.full_plan(False))

    def test_website_script_routing(self):
        for script in ('links.mjs', 'cli-help.mjs', 'guides.mjs', 'demo.mjs', 'social.py', 'beta-help.txt'):
            plan = changes.classify([f'website/scripts/{script}'])
            self.assertTrue(plan['website'], script)
            self.assertFalse(plan['installers'], script)

        for script in ('prepare.mjs', 'installers.mjs', 'beta.mjs', 'release.mjs', 'check-downloads.mjs'):
            path = f'website/scripts/{script}'
            plan = changes.classify([path])
            self.assertTrue(plan['website'], script)
            self.assertTrue(plan['installers'], script)
            self.assertFalse(plan['rust'], script)
            self.assertEqual(changes.classify(['website/scripts/links.mjs', path]), plan)
            self.assertEqual(changes.classify([path, 'website/scripts/links.mjs']), plan)
            self.assertEqual(changes.classify(['./' + path.replace('/', '\\')]), plan)

    def test_installer_and_website_routing(self):
        rust_only = changes.classify(['crates/cli/src/accounts/mod.rs'])
        self.assertTrue(rust_only['rust'])
        self.assertFalse(rust_only['installers'])
        self.assertFalse(rust_only['website'])

        cli_args = changes.classify(['crates/cli/src/args.rs'])
        self.assertTrue(cli_args['rust'])
        self.assertFalse(cli_args['installers'])
        self.assertTrue(cli_args['website'])

        cli_settings = changes.classify(['crates/cli/src/config/settings.rs'])
        self.assertTrue(cli_settings['rust'])
        self.assertFalse(cli_settings['installers'])
        self.assertTrue(cli_settings['website'])

        site_page = changes.classify(['website/src/pages/index.astro'])
        self.assertFalse(site_page['rust'])
        self.assertFalse(site_page['installers'])
        self.assertTrue(site_page['website'])

        installer_file = changes.classify(['installers/bootstrap.sh'])
        self.assertFalse(installer_file['rust'])
        self.assertTrue(installer_file['installers'])
        self.assertTrue(installer_file['website'])

        installer_helper = changes.classify(['.github/scripts/windows-quick.ps1'])
        self.assertTrue(installer_helper['scripts'])
        self.assertTrue(installer_helper['installers'])
        self.assertFalse(installer_helper['website'])

        private_doc = changes.classify(['docs/ACP.md'])
        self.assertFalse(private_doc['lint'])
        self.assertFalse(private_doc['rust'])
        self.assertFalse(private_doc['replay'])
        self.assertFalse(private_doc['installers'])
        self.assertFalse(private_doc['website'])

    def test_crate_changes_select_only_affected_replay_shards(self):
        cli_plan = changes.classify(['crates/cli/src/args.rs'])
        self.assertTrue(cli_plan['fmt'])
        self.assertFalse(cli_plan['scripts'])
        self.assertTrue(cli_plan['rust'])
        self.assertEqual(shard_names(cli_plan), list(changes.CLI_SHARDS))

        codemode_plan = changes.classify(['crates/codemode/src/tool.rs'])
        self.assertEqual(shard_names(codemode_plan), list(changes.CODEMODE_SHARDS))

        codemode_trace_plan = changes.classify(['crates/codemode/tests/quint_code_mode_calls.rs'])
        self.assertEqual(
            shard_names(codemode_trace_plan),
            ['codemode-native', 'cli-code-mode-host'],
        )

        display_trace_plan = changes.classify(['crates/cli/src/modes/acp/display_trace.rs'])
        self.assertEqual(shard_names(display_trace_plan), ['cli-code-mode-host'])

        plan_trace_plan = changes.classify(['crates/cli/src/tools_plan_trace.rs'])
        self.assertEqual(shard_names(plan_trace_plan), ['cli-plan-and-acp-bin'])

        ask_trace_plan = changes.classify(['crates/cli/src/modes/interactive/ask_trace.rs'])
        self.assertEqual(shard_names(ask_trace_plan), ['cli-plan-and-acp-bin'])

        acp_test_plan = changes.classify(['crates/cli/tests/quint_acp_runs.rs'])
        self.assertEqual(shard_names(acp_test_plan), ['cli-acp-tests'])

        agent_test_plan = changes.classify(['crates/agent/tests/quint_session_store.rs'])
        self.assertEqual(shard_names(agent_test_plan), ['agent-tests'])

        agent_src_plan = changes.classify(['crates/agent/src/native_configuration.rs'])
        self.assertEqual(shard_names(agent_src_plan), list(changes.ALL_SHARD_NAMES))

        bench_plan = changes.classify(['crates/membench/src/lib.rs', 'crates/codebench/src/lib.rs'])
        self.assertTrue(bench_plan['fmt'])
        self.assertTrue(bench_plan['rust'])
        self.assertFalse(bench_plan['replay'])

    def test_crate_manifest_change_also_runs_script_checks(self):
        plan = changes.classify(['crates/cli/Cargo.toml'])
        self.assertTrue(plan['fmt'])
        self.assertTrue(plan['scripts'])
        self.assertTrue(plan['rust'])
        self.assertEqual(shard_names(plan), list(changes.CLI_SHARDS))

    def test_spec_changes_skip_rust_and_select_matching_shards(self):
        steering = changes.classify(['specs/agent-runtime/steering.qnt'])
        self.assertFalse(steering['lint'])
        self.assertFalse(steering['rust'])
        self.assertFalse(steering['installers'])
        self.assertFalse(steering['website'])
        self.assertEqual(shard_names(steering), ['agent-lib'])

        plan_api = changes.classify(['specs/agent-runtime/plan_mode_api.qnt'])
        self.assertFalse(plan_api['rust'])
        self.assertEqual(
            shard_names(plan_api),
            ['codemode-native', 'cli-code-mode-host', 'cli-plan-and-acp-bin'],
        )

        fault_only = changes.classify([
            'specs/agent-runtime/code_mode_calls_faults.qnt',
            'specs/agent-runtime/README.md',
            'specs/agent-runtime/check.sh',
        ])
        self.assertFalse(fault_only['lint'])
        self.assertFalse(fault_only['rust'])
        self.assertFalse(fault_only['replay'])

        unknown_spec = changes.classify(['specs/agent-runtime/new_model.qnt'])
        self.assertFalse(unknown_spec['rust'])
        self.assertEqual(shard_names(unknown_spec), list(changes.ALL_SHARD_NAMES))

    def test_pull_request_diff_failure_falls_back_to_full_plan(self):
        self.assertEqual(changes.plan_for_event('pull_request', '', 'b' * 40), changes.full_plan())
        with patch.object(
            changes,
            'changed_files',
            side_effect=subprocess.CalledProcessError(1, ['git']),
        ):
            self.assertEqual(
                changes.plan_for_event('pull_request', 'a' * 40, 'b' * 40),
                changes.full_plan(),
            )

    def test_pull_request_uses_changed_files_and_formats_outputs(self):
        with patch.object(changes, 'changed_files', return_value=['specs/agent-runtime/acp_runs.qnt']):
            plan = changes.plan_for_event('pull_request', 'a' * 40, 'b' * 40)
        self.assertEqual(shard_names(plan), ['cli-acp-tests'])
        rendered = changes.format_outputs(plan)
        values = dict(line.split('=', 1) for line in rendered.strip().splitlines())
        self.assertEqual(values['fmt'], 'false')
        self.assertEqual(values['scripts'], 'false')
        self.assertEqual(values['lint'], 'false')
        self.assertEqual(values['rust'], 'false')
        self.assertEqual(values['replay'], 'true')
        self.assertEqual(values['installers'], 'false')
        self.assertEqual(values['website'], 'false')
        self.assertEqual([item['name'] for item in json.loads(values['replay_shards'])], ['cli-acp-tests'])

    def test_ci_workflow_security_and_required_check_constraints(self):
        root = Path(__file__).resolve().parents[2]
        ci_text = (root / '.github' / 'workflows' / 'ci.yml').read_text(encoding='utf-8')
        check_workflow_pins_and_checkouts(self, ci_text, 5)
        self.assertNotIn('upload-artifact', ci_text)
        self.assertNotIn('secrets.', ci_text)
        self.assertNotIn('write', re.findall(r'^\s*permissions:\s*\n(?:\s+\S+:\s*\S+\n)+', ci_text, re.MULTILINE)[0])
        self.assertIsNone(re.search(r'^\s*pull_request:\s*\n\s+paths:', ci_text, re.MULTILINE))
        for required_name in (
            'ubuntu-latest',
            'macos-latest',
            'windows-latest',
            'Replay the model traces on the real code',
        ):
            self.assertIn(required_name, ci_text)

    def test_benchmark_workflow_and_protected_gates(self):
        workflows = Path(__file__).resolve().parents[1] / 'workflows'
        bench = (workflows / 'benchmarks.yml').read_text(encoding='utf-8')
        check_workflow_pins_and_checkouts(self, bench, 1)
        self.assertIn('workflow_call:', bench)
        self.assertIn('contents: read', bench)
        self.assertIn('npm ci --ignore-scripts --no-audit --no-fund', bench)
        self.assertIn('test_pins', bench)
        for forbidden in ('secrets', 'write', 'pull_request_target', 'github.token'):
            self.assertNotIn(forbidden, bench)
        ci = (workflows / 'ci.yml').read_text(encoding='utf-8')
        self.assertIn('uses: ./.github/workflows/benchmarks.yml', ci)
        self.assertIn('needs: [changes, lint, rust-check, benchmarks]', ci)
        self.assertIn('BENCHMARKS_RESULT: ${{ needs.benchmarks.result }}', ci)
        self.assertIn('test "$BENCHMARKS_RESULT" = "success"', ci)
        for output in ('rust', 'replay'):
            self.assertIn(f"always() && (github.event_name != 'push' || needs.changes.outputs.{output} == 'true')", ci)

    def test_installers_workflow_security_and_required_check_constraints(self):
        root = Path(__file__).resolve().parents[2]
        text = (root / '.github' / 'workflows' / 'installers.yml').read_text(encoding='utf-8')
        check_workflow_pins_and_checkouts(self, text, 4)
        self.assertNotIn('upload-artifact', text)
        self.assertNotIn('secrets.', text)
        self.assertIsNone(re.search(r'^\s*pull_request:\s*\n\s+paths:', text, re.MULTILINE))
        self.assertIn('\n  offline:\n', text)
        for os_name in ('ubuntu-24.04', 'macos-15', 'macos-15-intel', 'windows-latest'):
            self.assertIn(os_name, text)

    def test_website_workflow_security_and_paths_alignment(self):
        root = Path(__file__).resolve().parents[2]
        website_text = (root / '.github' / 'workflows' / 'website.yml').read_text(encoding='utf-8')
        check_workflow_pins_and_checkouts(self, website_text, 2)
        self.assertNotIn('upload-artifact', website_text)
        self.assertNotIn('secrets.', website_text)
        self.assertIsNone(re.search(r'^\s*pull_request:\s*\n\s+paths:', website_text, re.MULTILINE))
        self.assertIn('\n  preview:\n', website_text)

        push_paths = re.findall(r"^      - '([^']+)'$", website_text, re.MULTILINE)
        self.assertTrue(push_paths)
        for entry in push_paths:
            sample = entry[:-2] + 'example.txt' if entry.endswith('/**') else entry
            self.assertTrue(changes.classify([sample])['website'], f'Unmapped website push path: {entry}')

    def test_website_deploy_workflow_security_constraints(self):
        root = Path(__file__).resolve().parents[2]
        deploy_text = (root / '.github' / 'workflows' / 'website-deploy.yml').read_text(encoding='utf-8')
        website_text = (root / '.github' / 'workflows' / 'website.yml').read_text(encoding='utf-8')
        check_workflow_pins_and_checkouts(self, deploy_text, 2)

        top_permissions = re.search(r'^permissions:\s*\n((?:  \S+:\s*\S+\n)+)', deploy_text, re.MULTILINE)
        self.assertIsNotNone(top_permissions)
        self.assertEqual(top_permissions.group(1).strip(), 'contents: read')
        self.assertIsNone(re.search(r'^\s*pull_request\s*:', deploy_text, re.MULTILINE))
        self.assertIn('group: website-production', deploy_text)
        self.assertIn('cancel-in-progress: false', deploy_text)
        self.assertIn('name: website-production', deploy_text)
        self.assertEqual(deploy_text.count("!github.event.repository.fork &&"), 2)
        self.assertEqual(deploy_text.count("github.repository == 'javiermuniz/sawyer' &&"), 2)
        self.assertEqual(deploy_text.count("github.ref == 'refs/heads/main'"), 2)
        self.assertNotIn('secrets.', website_text)


if __name__ == '__main__':
    unittest.main()
