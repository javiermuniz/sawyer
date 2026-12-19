"""Create an all-target Cargo inventory and collect redistribution notices."""

import json
from pathlib import Path
import re
import subprocess
import tomllib

from binaries import require


ALLOWED = {'MIT', 'Apache-2.0', 'ISC', 'Unicode-3.0', 'Unlicense', 'BSL-1.0', 'MPL-2.0',
           'Zlib', 'BSD-2-Clause', 'BSD-3-Clause', '0BSD', 'CDLA-Permissive-2.0'}


def license_expression(expression, *, workspace=False):
    if workspace:
        require(expression == 'AGPL-3.0-only', 'Expected AGPL-3.0-only for Sawyer')
        return expression
    expression = re.sub(r'\s*/\s*', ' OR ', expression or '')
    # Accept simple alternatives or exact reviewed expressions. Never flatten parentheses.
    reviewed = {
        'Apache-2.0 AND ISC',
        '(MIT OR Apache-2.0) AND Unicode-3.0',
        'Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT',
        'MIT OR Apache-2.0 OR LGPL-2.1-or-later',
    }
    require(expression in reviewed or set(expression.split(' OR ')) <= ALLOWED,
            f'License review required: {expression}')
    return expression


# These packages omit a standalone license file. Use unchanged standard terms
# or the license from the same source tree. Review each new version.
APACHE = {'dashu-base@0.4.3', 'dashu-int@0.4.3', 'quint-connect-macros@0.1.2', 'quint-connect@0.1.2',
          'r-efi@5.3.0', 'r-efi@6.0.0', 'rmcp@1.8.0', 'winapi-i686-pc-windows-gnu@0.4.0',
          'winapi-x86_64-pc-windows-gnu@0.4.0'}


def evidence(packages, lock, directory):
    roots = {(p['name'], p['version']): Path(p['manifest_path']).parent for p in packages}
    hashes = {(p['name'], p['version'], p.get('source')): p.get('checksum') for p in lock['package']}
    components, notices, missing = [], [], []
    for package in sorted(packages, key=lambda p: p['id']):
        name, version, source = package['name'], package['version'], package['source']
        license = license_expression(package['license'], workspace=source is None)
        checksum = hashes[name, version, source]
        ref = f'{name}@{version}'
        component = {'type': 'library', 'name': name, 'version': version, 'bom-ref': ref,
                     'licenses': [{'expression': license}]}
        if source:
            component['properties'] = [{'name': 'cargo:source', 'value': source}]
        if checksum:
            component['hashes'] = [{'alg': 'SHA-256', 'content': checksum}]
        components.append(component)
        root = Path(package['manifest_path']).parent
        registry = source == 'registry+https://github.com/rust-lang/crates.io-index'
        # Cargo registry packages are self-contained. Do not traverse a workspace or Git checkout.
        paths = root.rglob('*') if registry else root.iterdir()
        files = [p for p in paths if p.name.upper().startswith(('LICENSE', 'LICENCE', 'COPYING', 'NOTICE', 'UNLICENSE'))
                 and p.is_file() and not p.is_symlink()]
        if not source:
            files.append(Path('LICENSE'))
            notices.append('\nCopyright (c) 2026 Sawyer Contributors.\n')
        elif source.startswith('git+'):
            require(source.startswith('git+https://github.com/javiermuniz/sawyer-runtime.git?'),
                    'Unreviewed git dependency')
            # Cargo can put its checkout inside another repository. Stop at the first Git root.
            checkout = next((p for p in (root, *root.parents) if (p / '.git').exists()), None)
            require(checkout is not None, 'Missing runtime checkout')
            runtime_license = checkout / 'LICENSE'
            require(runtime_license.is_file() and not runtime_license.is_symlink(), 'Missing runtime license')
            files.append(runtime_license)
        else:
            require(registry and checksum, 'Unreviewed registry or missing checksum')
        # A nested notice does not establish the license of the parent crate.
        primary = [p for p in files if p.parent == root or not registry]
        if ref in APACHE:
            require('Apache-2.0' in license, 'Expected the Apache license')
            primary.append(roots['winapi', '0.3.9'] / 'LICENSE-APACHE')
        elif ref == 'clipboard-win@5.4.3':
            primary.append(roots['error-code', '3.3.2'] / 'LICENSE')
        elif ref in {'rquickjs-core@0.15.0', 'rquickjs-sys@0.15.0'}:
            primary.append(roots['rquickjs', version] / 'LICENSE')
            if name == 'rquickjs-sys':
                require(root / 'quickjs' / 'LICENSE' in files, 'Missing QuickJS license')
        supplement = Path(__file__).with_name('notices') / (ref + '.txt')
        if supplement.is_file():
            primary.append(supplement)
        if not any(not path.name.upper().startswith('NOTICE') for path in primary):
            missing.append(ref)
        notices.append(f'\n=== {ref}: {license} ===\n')
        if checksum:
            notices.append(f'Unmodified source: https://crates.io/api/v1/crates/{name}/{version}/download\n')
        for path in sorted(set(files + primary), key=lambda p: (not p.is_relative_to(root), p)):
            if path.is_relative_to(root) and path.parent != root:
                notices.append(path.relative_to(root).as_posix() + '\n')
            text = path.read_text(encoding='utf-8').strip()
            require(text, f'Empty notice for {ref}')
            notices.append(text + '\n')
    require(len({c['bom-ref'] for c in components}) == len(components), 'Duplicate component')
    bom = dict(bomFormat='CycloneDX', specVersion='1.5', version=1, components=components)
    directory.mkdir(exist_ok=True)
    (directory / 'sawyer.cdx.json').write_text(json.dumps(bom, indent=2) + '\n')
    (directory / 'NOTICES.txt').write_text('\n'.join(notices), encoding='utf-8')
    require(not missing, f'Supply reviewed redistribution notices for {missing}')


if __name__ == '__main__':
    metadata = subprocess.check_output(['cargo', 'metadata', '--locked', '--format-version', '1'])
    evidence(json.loads(metadata)['packages'], tomllib.loads(Path('Cargo.lock').read_text()), Path('dist'))
