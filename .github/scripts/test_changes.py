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


class ChangesTest(unittest.TestCase):
    def test_non_pull_request_events_run_full_plan(self):
        for event in ('push', 'workflow_dispatch', ''):
            plan = changes.plan_for_event(event, 'a' * 40, 'b' * 40)
            self.assertEqual(plan, changes.full_plan())
            self.assertTrue(plan['fmt'])
            self.assertTrue(plan['scripts'])
            self.assertTrue(plan['lint'])
            self.assertTrue(plan['rust'])
            self.assertTrue(plan['replay'])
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

    def test_scripts_and_license_run_only_script_lint(self):
        for path in ('.github/scripts/binaries.py', '.github/scripts/audit.py', 'LICENSE'):
            plan = changes.classify([path])
            self.assertFalse(plan['fmt'])
            self.assertTrue(plan['scripts'])
            self.assertTrue(plan['lint'])
            self.assertFalse(plan['rust'])
            self.assertFalse(plan['replay'])
            self.assertEqual(plan['replay_shards'], [])

    def test_full_ci_triggers_run_everything(self):
        for path in (
            '.github/workflows/ci.yml',
            '.github/scripts/changes.py',
            '.github/scripts/test_changes.py',
            'Cargo.toml',
            'Cargo.lock',
            'rust-toolchain.toml',
            'clippy.toml',
            'unknown-top-level.txt',
        ):
            self.assertEqual(changes.classify([path]), changes.full_plan(), path)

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
        self.assertEqual([item['name'] for item in json.loads(values['replay_shards'])], ['cli-acp-tests'])

    def test_ci_workflow_security_and_required_check_constraints(self):
        root = Path(__file__).resolve().parents[2]
        ci_text = (root / '.github' / 'workflows' / 'ci.yml').read_text(encoding='utf-8')
        uses_matches = re.findall(r'^\s*-?\s*uses:\s*([^\s#]+)', ci_text, re.MULTILINE)
        self.assertTrue(uses_matches)
        for ref in uses_matches:
            self.assertRegex(ref, r'^[^@]+@[0-9a-f]{40}$', f'Action is not pinned to a 40-char SHA: {ref}')

        checkout_blocks = re.split(r'(?=^\s*-?\s*(?:name:.*\n\s*)?uses:\s*actions/checkout@)', ci_text, flags=re.MULTILINE)
        checkout_steps = [block for block in checkout_blocks if 'uses: actions/checkout@' in block]
        self.assertGreaterEqual(len(checkout_steps), 4)
        for block in checkout_steps:
            snippet = block.split('\n\n', 1)[0]
            self.assertIn('persist-credentials: false', snippet)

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

    def test_website_deploy_workflow_security_constraints(self):
        root = Path(__file__).resolve().parents[2]
        deploy_text = (root / '.github' / 'workflows' / 'website-deploy.yml').read_text(encoding='utf-8')
        website_text = (root / '.github' / 'workflows' / 'website.yml').read_text(encoding='utf-8')

        uses_matches = re.findall(r'^\s*-?\s*uses:\s*([^\s#]+)', deploy_text, re.MULTILINE)
        self.assertTrue(uses_matches)
        for ref in uses_matches:
            self.assertRegex(ref, r'^[^@]+@[0-9a-f]{40}$', f'Action is not pinned to a 40-char SHA: {ref}')

        checkout_blocks = re.split(
            r'(?=^\s*-?\s*(?:name:.*\n\s*)?uses:\s*actions/checkout@)',
            deploy_text,
            flags=re.MULTILINE,
        )
        checkout_steps = [block for block in checkout_blocks if 'uses: actions/checkout@' in block]
        self.assertEqual(len(checkout_steps), 2)
        for block in checkout_steps:
            snippet = block.split('\n\n', 1)[0]
            self.assertIn('persist-credentials: false', snippet)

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
