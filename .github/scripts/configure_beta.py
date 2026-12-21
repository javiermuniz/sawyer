"""Configure one protected signing environment from a trusted local terminal."""

import argparse
import base64
import json
import os
from pathlib import Path
import re
import subprocess
import sys

REPO = 'javiermuniz/sawyer'
TAG = 'v0.2.0-beta.1'
AUTOMATIC = ('apple-signing', 'windows-signing', 'provenance')


def check_environment(name, tag=TAG):
    def read(suffix):
        return json.loads(subprocess.check_output([
            'gh', 'api', '--hostname', 'github.com', f'repos/{REPO}/environments/{name}{suffix}']))

    env = read('')
    rules = read('/deployment-branch-policies')
    reviewers = [[(r['type'], r['reviewer']['login']) for r in rule['reviewers']]
                 for rule in env['protection_rules'] if rule['type'] == 'required_reviewers']
    expected = [] if name in AUTOMATIC else [[('User', 'javiermuniz')]]
    if (env['name'] != name or env['can_admins_bypass'] is not False
            or env['deployment_branch_policy'] != {'protected_branches': False, 'custom_branch_policies': True}
            or reviewers != expected
            or rules['total_count'] != 1
            or [(r['type'], r['name']) for r in rules['branch_policies']] != [('tag', tag)]):
        sys.exit(f'Unexpected release policy for {name}. No credentials sent.')


def check_stable(tag):
    if not re.fullmatch(r'v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}', tag):
        sys.exit('Expected an exact stable version tag.')
    for name in ('stable-release', *AUTOMATIC):
        check_environment(name, tag)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('platform', choices=['apple', 'windows', 'check'])
    parser.add_argument('--stable', metavar='vX.Y.Z', help='Use the separate stable environments')
    args = parser.parse_args()
    if args.platform == 'check':
        if not args.stable:
            parser.error('check requires --stable vX.Y.Z')
        check_stable(args.stable)
        print(f'{args.stable}: only stable-release requires approval.')
        return
    if not sys.stdin.isatty() or os.environ.get('GH_DEBUG'):
        sys.exit('Use a trusted interactive terminal with GitHub CLI debugging disabled.')
    name = ('' if args.stable else 'beta-') + f'{args.platform}-signing'
    if args.stable is not None:
        check_stable(args.stable)
    else:
        check_environment(name)
    print(f'Destination: github.com/{REPO} / {name}')
    if args.platform == 'apple':
        variables = ['DEVELOPER_ID', 'APPLE_TEAM_ID', 'NOTARY_KEY_ID', 'NOTARY_ISSUER']
    else:
        variables = ['AZURE_CLIENT_ID', 'AZURE_TENANT_ID', 'AZURE_SUBSCRIPTION_ID',
                     'SIGNING_ENDPOINT', 'SIGNING_ACCOUNT', 'SIGNING_PROFILE', 'WINDOWS_PUBLISHER']
    values = {key: input(key + ': ').strip() for key in variables}
    if not all(values.values()):
        sys.exit('Missing configuration value.')
    if args.platform == 'apple':
        identity = values['DEVELOPER_ID']
        if not (identity.startswith('Developer ID Application: ')
                and identity.endswith('(' + values['APPLE_TEAM_ID'] + ')')):
            sys.exit('Expected a Developer ID Application identity for the selected team.')
    if input(f'Write these settings to {name}? Type yes: ') != 'yes':
        sys.exit('Canceled.')
    options = ['--env', name, '--repo', 'github.com/' + REPO]
    for key, value in values.items():
        subprocess.run(['gh', 'variable', 'set', key, *options], input=value.encode(), check=True)
    if args.platform == 'apple':
        for key, extension in [('DEVELOPER_ID_P12', '.p12'), ('NOTARY_P8', '.p8')]:
            path = Path(input(f'Path to {extension} file: ').strip()).expanduser()
            if path.suffix.lower() != extension or not path.is_file() or not 0 < path.stat().st_size <= 36864:
                sys.exit('Unexpected file type or size.')
            subprocess.run(['gh', 'secret', 'set', key, *options],
                           input=base64.b64encode(path.read_bytes()), check=True)
        print('Enter the certificate password at the GitHub CLI prompt.')
        subprocess.run(['gh', 'secret', 'set', 'P12_PASSWORD', *options], check=True)
    print('Settings saved. No release was started.')


if __name__ == '__main__':
    main()
