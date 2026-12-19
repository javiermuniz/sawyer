"""Audit every locked dependency. Reject changes to the reviewed rmcp feature set."""
import json
import subprocess

from binaries import require


ADVISORY = 'RUSTSEC-2026-0462'
REGISTRY = 'registry+https://github.com/rust-lang/crates.io-index'


def check_transport(metadata):
    # With no platform filter, Cargo resolves the union of every target's features.
    packages = [pkg for pkg in metadata['packages'] if pkg['name'] == 'rmcp']
    require(len(packages) == 1, 'Expected exactly one reviewed rmcp dependency')
    package = packages[0]
    require(package['source'] == REGISTRY and package['version'] == '1.8.0',
            'Reassess the rmcp advisory before changing source or version')
    nodes = [node for node in metadata['resolve']['nodes'] if node['id'] == package['id']]
    require(len(nodes) == 1 and set(nodes[0]['features']) == {'client', 'transport-async-rw'},
            'Unreviewed rmcp features. Do not enable the affected Streamable HTTP transports.')


if __name__ == '__main__':
    graph = subprocess.check_output(['cargo', 'metadata', '--locked', '--format-version', '1'])
    check_transport(json.loads(graph))
    print(f'{ADVISORY}: rmcp 1.8.0, only client and transport-async-rw. Neither affected transport is compiled.', flush=True)
    subprocess.run(['cargo', 'audit', '--ignore', ADVISORY], check=True)
