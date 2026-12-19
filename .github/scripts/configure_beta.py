"""Configure one protected signing environment from a trusted local terminal."""

import argparse
import base64
import json
import os
from pathlib import Path
import subprocess
import sys

REPO = 'javiermuniz/sawyer'
TAG = 'v0.2.0-beta.1'


def check_environment(name, tag=TAG):
    def read(suffix):
        return json.loads(subprocess.check_output([
            'gh', 'api', '--hostname', 'github.com', f'repos/{REPO}/environments/{name}{suffix}']))

    env = read('')
    rules = read('/deployment-branch-policies')
    reviewers = [r for rule in env['protection_rules'] if rule['type'] == 'required_reviewers'
                 for r in rule['reviewers']]
    if (env['name'] != name or env['can_admins_bypass'] is not False
            or env['deployment_branch_policy'] != {'protected_branches': False, 'custom_branch_policies': True}
            or [(r['type'], r['reviewer']['login']) for r in reviewers] != [('User', 'javiermuniz')]
            or rules['total_count'] != 1
            or [(r['type'], r['name']) for r in rules['branch_policies']] != [('tag', tag)]):
        sys.exit('Unexpected signing environment. No credentials sent.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('platform', choices=['apple', 'windows'])
    parser.add_argument('--stable', choices=['v0.2.0'], help='Use the separate stable signing environment')
    args = parser.parse_args()
    if not sys.stdin.isatty() or os.environ.get('GH_DEBUG'):
        sys.exit('Use a trusted interactive terminal with GitHub CLI debugging disabled.')
    name = ('' if args.stable else 'beta-') + f'{args.platform}-signing'
    check_environment(name, args.stable or TAG)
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
