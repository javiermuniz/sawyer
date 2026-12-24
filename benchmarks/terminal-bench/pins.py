"""Frozen public clients. This module requires no benchmark packages."""

CLIENT_CUTOFF = '2026-12-24T20:21:00Z'
PI_VERSION = '1.11.0'
CODEX_VERSION = '0.180.0'
PI = '/opt/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js'
CODEX = '/opt/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex'

PINS = {
    '.local/sawyer': 'e68390950cc44e0401d5dfea266482f18e2d147a623c88662178e2d609a2e32a',
    'node_modules/node-linux-x64/bin/node': 'f3432a45b03b2da0d270095fdd8813dc34cbea73f5fc8b18c7a384b7cf9b333a',
    PI.removeprefix('/opt/'): 'e79626f2dd6f94aa45d30f3fa63cd84319a6eefcd150b353cfaf274366926774',
    CODEX.removeprefix('/opt/'): '046cfe6da4cb02263537141873d63f8a7b457062aabc4a47d99a08c37ccec51b',
}
