"""Audit every locked dependency. Reject changes to the reviewed rmcp feature set."""
import json
import subprocess

from binaries import require


REGISTRY = 'registry+https://github.com/rust-lang/crates.io-index'


def check_transport(metadata):
    # With no platform filter, Cargo resolves the union of every target's features.
    packages = [pkg for pkg in metadata['packages'] if pkg['name'] == 'rmcp']
    require(len(packages) == 1, 'Expected exactly one reviewed rmcp dependency')
    package = packages[0]
    require(package['source'] == REGISTRY and package['version'] == '3.16.0',
            'Review the rmcp source and version before changing the dependency')
    nodes = [node for node in metadata['resolve']['nodes'] if node['id'] == package['id']]
    require(len(nodes) == 1 and set(nodes[0]['features']) == {'client', 'transport-async-rw'},
            'Unreviewed rmcp features. Only client and transport-async-rw are allowed.')


if __name__ == '__main__':
    graph = subprocess.check_output(['cargo', 'metadata', '--locked', '--format-version', '1'])
    check_transport(json.loads(graph))
    print('Checked rmcp 3.16.0 with only client and transport-async-rw.', flush=True)
    subprocess.run(['cargo', 'audit'], check=True)
