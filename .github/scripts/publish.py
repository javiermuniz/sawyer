"""Qualify tag pushes and publish a complete draft without replacing assets."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

from binaries import BETA_TAG, require


REPO = 'repos/{owner}/{repo}/'


def gh(*args):
    return subprocess.check_output(['gh', *args], text=True)


def api(endpoint):
    return json.loads(gh('api', REPO + endpoint))


def qualify(commit, repo):
    runs = api(f'actions/workflows/ci.yml/runs?branch=main&event=push&head_sha={commit}&per_page=1')
    run = runs['workflow_runs'][0]
    require(run['head_sha'] == commit and run['head_branch'] == 'main'
            and run['event'] == 'push' and run['path'] == '.github/workflows/ci.yml'
            and run['head_repository']['full_name'] == repo
            and run['status'] == 'completed' and run['conclusion'] == 'success',
            'Expected successful main push CI for the exact source')
    jobs = api(f"actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs?per_page=100")['jobs']
    passed = {job['name'] for job in jobs if job['conclusion'] == 'success'}
    require({'ubuntu-latest', 'windows-latest', 'macos-latest', 'Replay the model traces on the real code'}
            <= passed, 'Incomplete CI attempt. Run all CI jobs again.')


def check_assets(release, tag, digests):
    require(release['draft'] and release['tag_name'] == tag, 'Never modify a published or unrelated release')
    present = set()
    for asset in release['assets']:
        name = asset['name']
        require(name not in present and name in digests and asset['state'] == 'uploaded'
                and asset['digest'] == digests[name], f'Unexpected or changed draft asset: {name}')
        present.add(name)
    return digests.keys() - present


def publish(directory, tag, commit):
    dev = tag.startswith('dev-')
    data = json.loads((directory / 'manifest.json').read_text())
    require((data['commit'], data['release'], data['repository']) == (commit, tag, os.environ['GITHUB_REPOSITORY']),
            'Unexpected release identity')
    digests = {p.name: 'sha256:' + hashlib.sha256(p.read_bytes()).hexdigest() for p in directory.iterdir()}
    if dev and not api('git/matching-refs/tags/' + tag):
        gh('api', '--method', 'POST', REPO + 'git/refs', '-f', f'ref=refs/tags/{tag}', '-f', f'sha={commit}')
    require(api('commits/' + tag)['sha'] == commit, 'Unexpected tag source')
    pages = json.loads(gh('api', '--paginate', '--slurp', REPO + 'releases?per_page=100'))
    matches = [r for page in pages for r in page if r['tag_name'] == tag]
    require(len(matches) <= 1, 'Ambiguous release')
    if not matches:
        options = ['--prerelease'] if dev else ['--generate-notes']
        if tag == BETA_TAG:
            options = ['--prerelease', '--notes-file', str(Path(__file__).with_name('beta.md'))]
        gh('release', 'create', tag, '--draft', '--verify-tag', '--target', commit,
           '--title', 'Sawyer ' + tag, *options)
        draft = json.loads(gh('release', 'view', tag, '--json', 'apiUrl'))
        release_id = int(draft['apiUrl'].rsplit('/', 1)[1])
        matches = [api(f'releases/{release_id}')]
    resume(matches[0], directory, tag, commit, digests)


def resume(draft, directory, tag, commit, digests):
    endpoint = f"releases/{draft['id']}"
    missing = check_assets(draft, tag, digests)
    if missing:
        gh('release', 'upload', tag, *(str(directory / name) for name in sorted(missing)))
    current = api(endpoint)
    require(not check_assets(current, tag, digests), 'Incomplete draft')
    require(api('commits/' + tag)['sha'] == commit, 'Tag moved during upload')
    preview = tag.startswith('dev-') or tag == BETA_TAG
    gh('api', '--method', 'PATCH', REPO + endpoint, '-F', 'draft=false',
       '-F', f'prerelease={str(preview).lower()}', '-f', f'make_latest={str(not preview).lower()}')
    if not tag.startswith('dev-'):
        published = api(endpoint)
        require(published['immutable'] is True and published['prerelease'] is preview
                and published['draft'] is False and published['tag_name'] == tag,
                'Expected an immutable release on the approved channel')
        require(len(published['assets']) == len(digests) and
                {a['name']: a['digest'] for a in published['assets']} == digests,
                'Published assets differ from the checked draft')


if __name__ == '__main__':
    if sys.argv[1] == 'qualify':
        qualify(os.environ['COMMIT'], os.environ['GITHUB_REPOSITORY'])
    elif sys.argv[1] == 'publish':
        publish(Path('dist'), os.environ['TAG'], os.environ['COMMIT'])
