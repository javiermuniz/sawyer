"""Check installed clients without starting them or importing Harbor."""

import hashlib
import json
from pathlib import Path
import unittest

from pins import CODEX, CODEX_VERSION, PI, PI_VERSION, PINS

ROOT = Path(__file__).resolve().parent


class ClientPins(unittest.TestCase):
    def test_release_labels_match_packages(self):
        packages = json.loads((ROOT / 'package.json').read_text())['dependencies']
        lock = json.loads((ROOT / 'package-lock.json').read_text())['packages']
        self.assertEqual(packages, lock['']['dependencies'])
        for package, version in [('@earendil-works/pi-coding-agent', PI_VERSION), ('@openai/codex', CODEX_VERSION)]:
            self.assertRegex(version, r'^\d+\.\d+\.\d+$')
            self.assertEqual(version, packages[package])
            self.assertEqual(version, lock['node_modules/' + package]['version'])
        self.assertEqual(CODEX_VERSION + '-linux-x64', lock['node_modules/@openai/codex-linux-x64']['version'])

    def test_platform_installed_hashes(self):
        for client in (PI, CODEX, '/opt/node_modules/node-linux-x64/bin/node'):
            path = client.removeprefix('/opt/')
            with self.subTest(client=client), (ROOT / path).open('rb') as binary:
                self.assertEqual(hashlib.file_digest(binary, 'sha256').hexdigest(), PINS[path])
