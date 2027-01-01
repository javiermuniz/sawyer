"""Select CI, installer, and website jobs from changed repository paths."""

import json
import os
from pathlib import Path
import subprocess


REPLAY_SHARDS = (
    {
        'name': 'agent-lib',
        'package': 'sawyer-agent',
        'targets': '--lib',
        'filter': '',
    },
    {
        'name': 'agent-tests',
        'package': 'sawyer-agent',
        'targets': (
            '--test quint_session_store --test quint_archive_store '
            '--test quint_archive_edits --test quint_session_composition '
            '--test quint_lane'
        ),
        'filter': '',
    },
    {
        'name': 'codemode-native',
        'package': 'sawyer-codemode',
        'targets': '--test quint_code_mode_calls',
        'filter': '',
    },
    {
        'name': 'cli-code-mode-host',
        'package': 'sawyer-cli',
        'targets': '--bin sawyer',
        'filter': 'test(quint_code_mode_display_acp)',
    },
    {
        'name': 'cli-plan-and-acp-bin',
        'package': 'sawyer-cli',
        'targets': '--bin sawyer',
        'filter': 'not test(quint_code_mode_display_acp) & not test(calls_trace::)',
    },
    {
        'name': 'cli-acp-tests',
        'package': 'sawyer-cli',
        'targets': (
            '--test quint_acp_admission --test quint_acp_runs '
            '--test quint_acp_settings --test quint_acp_history'
        ),
        'filter': '',
    },
)

ALL_SHARD_NAMES = tuple(shard['name'] for shard in REPLAY_SHARDS)
CLI_SHARDS = ('cli-code-mode-host', 'cli-plan-and-acp-bin', 'cli-acp-tests')
CODEMODE_SHARDS = ('codemode-native', *CLI_SHARDS)

ROUTING_FILES = frozenset({
    '.github/scripts/changes.py',
    '.github/scripts/test_changes.py',
})

FULL_ALL_FILES = ROUTING_FILES | {'Cargo.toml'}
BENCHMARK_FILES = ROUTING_FILES | {'.github/workflows/benchmarks.yml', '.github/workflows/ci.yml'}

FULL_CI_FILES = frozenset({
    '.github/workflows/ci.yml',
    'Cargo.lock',
    'rust-toolchain.toml',
    'clippy.toml',
})

INSTALLER_FILES = frozenset({
    '.github/workflows/installers.yml',
    '.github/scripts/app_link.py',
    '.github/scripts/windows-quick.ps1',
    # Keep the scripts that generate installers or check release assets here.
    # The website workflow still checks every website change.
    'website/scripts/beta.mjs',
    'website/scripts/check-downloads.mjs',
    'website/scripts/installers.mjs',
    'website/scripts/prepare.mjs',
    'website/scripts/release.mjs',
})

WEBSITE_FILES = frozenset({
    '.github/workflows/website.yml',
    'crates/cli/src/args.rs',
    'crates/cli/src/config/settings.rs',
    'README.md',
    'ROADMAP.md',
    'Cargo.toml',
    'docs/installation.md',
    'docs/privacy.md',
    'docs/tool-trust.md',
    'SECURITY.md',
    'CONTRIBUTING.md',
    'GOVERNANCE.md',
    'CODE_OF_CONDUCT.md',
    'LICENSE',
})

WEBSITE_PREFIXES = (
    'website/',
    'installers/',
)

NON_CI_FILES = frozenset({
    '.gitattributes',
    '.gitignore',
    '.github/CODEOWNERS',
    '.github/dependabot.yml',
    '.github/pull_request_template.md',
    '.github/workflows/benchmarks.yml',
    '.github/workflows/installers.yml',
    '.github/workflows/release.yml',
    '.github/workflows/website-deploy.yml',
    '.github/workflows/website.yml',
    'CHANGELOG.md',
    'CODE_OF_CONDUCT.md',
    'CONTRIBUTING.md',
    'GOVERNANCE.md',
    'README.md',
    'ROADMAP.md',
    'SECURITY.md',
})

NON_CI_PREFIXES = (
    'docs/',
    'installers/',
    'scripts/',
    'website/',
    '.github/ISSUE_TEMPLATE/',
)

SPEC_SHARDS = {
    'specs/agent-runtime/acp_admission.qnt': ('cli-acp-tests',),
    'specs/agent-runtime/acp_runs.qnt': ('cli-acp-tests',),
    'specs/agent-runtime/acp_settings.qnt': ('cli-acp-tests',),
    'specs/agent-runtime/acp_history.qnt': ('cli-acp-tests',),
    'specs/agent-runtime/acp_callbacks.qnt': ('cli-plan-and-acp-bin',),
    'specs/agent-runtime/acp_workers.qnt': ('cli-plan-and-acp-bin',),
    'specs/agent-runtime/async_ask.qnt': ('cli-plan-and-acp-bin',),
    'specs/agent-runtime/self_update.qnt': ('cli-plan-and-acp-bin',),
    'specs/agent-runtime/plan_mode_api_trace.qnt': ('cli-plan-and-acp-bin',),
    'specs/agent-runtime/plan_mode_api.qnt': (
        'cli-plan-and-acp-bin',
        'codemode-native',
        'cli-code-mode-host',
    ),
    'specs/agent-runtime/code_mode_calls.qnt': ('codemode-native', 'cli-code-mode-host'),
    'specs/agent-runtime/code_mode_display.qnt': ('codemode-native', 'cli-code-mode-host'),
    'specs/agent-runtime/code_mode_calls_trace.qnt': ('codemode-native', 'cli-code-mode-host'),
    'specs/agent-runtime/branch_binding.qnt': ('agent-lib',),
    'specs/agent-runtime/acp_controls.qnt': ('agent-lib',),
    'specs/agent-runtime/interactive_queue.qnt': ('agent-lib',),
    'specs/agent-runtime/child_delivery.qnt': ('agent-lib',),
    'specs/agent-runtime/child_resume.qnt': ('agent-lib',),
    'specs/agent-runtime/steering.qnt': ('agent-lib',),
    'specs/agent-runtime/session_composition.qnt': ('agent-lib', 'agent-tests'),
    'specs/agent-runtime/session_composition_trace.qnt': ('agent-lib', 'agent-tests'),
    'specs/agent-runtime/sawyer_store.qnt': ('agent-tests',),
    'specs/agent-runtime/sawyer_repository.qnt': ('agent-tests',),
    'specs/agent-runtime/sawyer_lane.qnt': ('agent-tests',),
}

NON_REPLAYED_SPEC_FILES = frozenset({
    'specs/agent-runtime/background_jobs.qnt',
    'specs/agent-runtime/manual_compaction.qnt',
})

NON_REPLAYED_SPEC_SUFFIXES = (
    '_faults.qnt',
    '_cases.tsv',
    '.json',
    '.md',
    '.py',
    '.sh',
)

ALL_SHARD_CRATES = frozenset({'agent', 'ai', 'gitdir', 'tools'})
CLI_SHARD_CRATES = frozenset({'cli', 'skills', 'subagents'})
NO_REPLAY_CRATES = frozenset({'codebench', 'membench'})


def _normalize(path):
    text = path.replace('\\', '/').strip()
    while text.startswith('./'):
        text = text[2:]
    return text


def _build_plan(fmt, scripts, rust, shard_names, installers, website, benchmarks):
    selected = [shard for shard in REPLAY_SHARDS if shard['name'] in shard_names]
    return {
        'fmt': fmt,
        'scripts': scripts,
        'lint': fmt or scripts,
        'rust': rust,
        'replay': bool(selected),
        'replay_shards': selected,
        'installers': installers,
        'website': website,
        'benchmarks': benchmarks,
    }


def full_plan(benchmarks=True):
    """Run all product checks. Include benchmarks on fallback."""
    return _build_plan(True, True, True, set(ALL_SHARD_NAMES), True, True, benchmarks)


def _crate_shards(path):
    parts = path.split('/')
    if len(parts) < 3:
        return ALL_SHARD_NAMES
    crate = parts[1]
    if crate == 'agent':
        if path.startswith('crates/agent/tests/quint_') and path.endswith('.rs'):
            return ('agent-tests',)
        return ALL_SHARD_NAMES
    if crate == 'codemode':
        if path == 'crates/codemode/tests/quint_code_mode_calls.rs':
            return ('codemode-native', 'cli-code-mode-host')
        return CODEMODE_SHARDS
    if crate == 'cli':
        if path == 'crates/cli/src/modes/acp/display_trace.rs':
            return ('cli-code-mode-host',)
        if path in (
            'crates/cli/src/tools_plan_trace.rs',
            'crates/cli/src/modes/acp/callback_trace.rs',
            'crates/cli/src/modes/acp/workers_trace.rs',
            'crates/cli/src/modes/interactive/ask_trace.rs',
            'crates/cli/src/update/trace.rs',
        ):
            return ('cli-plan-and-acp-bin',)
        if path.startswith('crates/cli/tests/quint_acp_') and path.endswith('.rs'):
            return ('cli-acp-tests',)
        return CLI_SHARDS
    if crate in ALL_SHARD_CRATES:
        return ALL_SHARD_NAMES
    if crate in CLI_SHARD_CRATES:
        return CLI_SHARDS
    if crate in NO_REPLAY_CRATES:
        return ()
    return ALL_SHARD_NAMES


def _spec_shards(path):
    if path in SPEC_SHARDS:
        return SPEC_SHARDS[path]
    if path in NON_REPLAYED_SPEC_FILES or path.endswith(NON_REPLAYED_SPEC_SUFFIXES):
        return ()
    return ALL_SHARD_NAMES


def classify(paths):
    """Classify changed repository paths into workflow flags and replay shards."""
    fmt = False
    scripts = False
    rust = False
    shards = set()
    installers = False
    website = False
    # Find benchmark changes before a full product trigger can return early.
    paths = tuple(paths)
    benchmarks = any(p.startswith('benchmarks/') or p in BENCHMARK_FILES for p in paths)

    for raw in paths:
        if raw.startswith('benchmarks/'):
            continue
        path = _normalize(raw)
        if not path or path in FULL_ALL_FILES:
            return full_plan(benchmarks)
        if path in INSTALLER_FILES or path.startswith('installers/'):
            installers = True
        if path in WEBSITE_FILES or path.startswith(WEBSITE_PREFIXES):
            website = True
        if path in FULL_CI_FILES:
            fmt = True
            scripts = True
            rust = True
            shards.update(ALL_SHARD_NAMES)
            continue
        if path == 'LICENSE' or path.startswith('.github/scripts/'):
            scripts = True
            continue
        if path in NON_CI_FILES or path.startswith(NON_CI_PREFIXES):
            continue
        if '/' not in path and path.endswith('.md'):
            continue
        if path.startswith('specs/'):
            shards.update(_spec_shards(path))
            continue
        if path.startswith('crates/'):
            fmt = True
            rust = True
            if path.count('/') == 2 and path.endswith('/Cargo.toml'):
                scripts = True
            shards.update(_crate_shards(path))
            continue
        return full_plan(benchmarks)

    return _build_plan(fmt, scripts, rust, shards, installers, website, benchmarks)


def changed_files(base_sha, head_sha, *, push=False):
    """Compare push endpoints directly. Use the merge base for pull requests."""
    if push:
        subprocess.run(['git', 'merge-base', '--is-ancestor', base_sha, head_sha], check=True)
    revisions = [base_sha, head_sha] if push else [f'{base_sha}...{head_sha}']
    output = subprocess.check_output(
        ['git', 'diff', '--name-only', '--no-renames', '-z', *revisions, '--'],
        stderr=subprocess.PIPE,
    )
    return [entry.decode('utf-8', 'surrogateescape') for entry in output.split(b'\0') if entry]


def plan_for_event(event_name, base_sha='', head_sha=''):
    """Return the workflow plan for a GitHub Actions event."""
    if event_name not in ('pull_request', 'push'):
        return full_plan()
    if not base_sha or not head_sha:
        return full_plan()
    try:
        paths = changed_files(base_sha, head_sha, push=event_name == 'push')
    except (OSError, subprocess.CalledProcessError):
        return full_plan()
    if not paths:
        return full_plan()
    plan = classify(paths)
    if event_name == 'push' and not all(path.startswith('benchmarks/') for path in paths):
        return full_plan(benchmarks=plan['benchmarks'])
    return plan


def format_outputs(plan):
    """Format a workflow plan as GitHub Actions step output lines."""
    lines = [
        f"fmt={'true' if plan['fmt'] else 'false'}",
        f"scripts={'true' if plan['scripts'] else 'false'}",
        f"lint={'true' if plan['lint'] else 'false'}",
        f"rust={'true' if plan['rust'] else 'false'}",
        f"replay={'true' if plan['replay'] else 'false'}",
        f"replay_shards={json.dumps(plan['replay_shards'], separators=(',', ':'))}",
        f"installers={'true' if plan['installers'] else 'false'}",
        f"website={'true' if plan['website'] else 'false'}",
        f"benchmarks={'true' if plan['benchmarks'] else 'false'}",
    ]
    return '\n'.join(lines) + '\n'


def main():
    plan = plan_for_event(
        os.environ.get('EVENT_NAME', ''),
        os.environ.get('BASE_SHA', ''),
        os.environ.get('HEAD_SHA', ''),
    )
    output_path = os.environ.get('GITHUB_OUTPUT')
    if output_path:
        with Path(output_path).open('a', encoding='utf-8') as handle:
            handle.write(format_outputs(plan))
    print(json.dumps(plan, indent=2), flush=True)


if __name__ == '__main__':
    main()
