import assert from 'node:assert/strict'
import { mkdir, readFile, writeFile, rm } from 'node:fs/promises'
import { bootstrap, fromRelease, windowsSetup } from './installers.mjs'
import { beta } from './beta.mjs'
import { releaseMetadata, stable, stableFromMetadata } from './release.mjs'
import { generateGuides } from './guides.mjs'
import { cliHelp } from './cli-help.mjs'

const mode = process.env.SITE_MODE ?? 'public'
assert(['public', 'stable'].includes(mode))
async function stableRelease() {
  const file = process.env.SAWYER_RELEASE_METADATA
  if (!file) return stable()
  return stableFromMetadata(JSON.parse(await readFile(file, 'utf8')))
}
const release = mode === 'stable' ? await stableRelease() : beta
const installers = mode === 'stable' ? fromRelease(release) : {}
await writeFile('public/install.sh', bootstrap(release))
await writeFile('public/setup.ps1', windowsSetup(release))
if (mode === 'stable') {
  await writeFile('public/release.json', JSON.stringify(releaseMetadata(release), null, 2) + '\n')
} else {
  await rm('public/release.json', { force: true })
}
for (const name of ['manage.sh', 'install.ps1']) {
  if (mode === 'stable') await writeFile(`public/${name}`, installers[name === 'manage.sh' ? 'install.sh' : name])
  else await rm(`public/${name}`, { force: true })
}
await mkdir('.generated', { recursive: true })
const workspace = await readFile('../Cargo.toml', 'utf8')
const version = workspace.match(/^version\s*=\s*"([^"]+)"/m)?.[1]
assert(version, 'Missing workspace version')
await generateGuides(release)
await writeFile('.generated/site.json', JSON.stringify({ release, version, checklist: false }))

const settings = await readFile('../crates/cli/src/config/settings.rs', 'utf8')
const schema = settings.match(/pub struct Settings \{([\s\S]+?)\n\}/)?.[1]
assert(schema, 'Settings schema changed')
const kinds = new Map([
  ['String', 'string'], ['u64', 'unsigned integer'], ['f64', 'number'], ['Vec<String>', 'array of strings'],
  ['bool', 'boolean'], ['Value', 'object'],
])
const fields = Array.from(schema.matchAll(/^    pub (\w+): Option<(.+)>,/gm), ([, name, type]) => {
  assert(kinds.has(type), `Unknown type: ${type}`)
  const key = name.replace(/_([a-z])/g, (_, letter) => letter.toUpperCase())
  return `| \`${key}\` | ${kinds.get(type)} |`
})
assert(fields.length > 0 && fields.length === schema.match(/^    pub /gm)?.length)
await writeFile('src/content/docs/docs/settings.md', `---
title: Settings reference
description: Supported fields from the current Sawyer settings schema.
---

Use JSON in \`~/.sawyer/settings.json\` or \`$SAWYER_CONFIG_DIR/settings.json\`. A project can override these settings in \`.sawyer/settings.json\`. Review project settings before startup.

| Key | JSON value |
| --- | --- |
${fields.join('\n')}

The global-only [provider profile](/docs/providers/) is separate. Never store tokens in settings.
See [model selection](/docs/providers/#catalog-precedence) and [session storage](/docs/project/privacy/#local-history).
`)

await writeFile(
  'src/content/docs/docs/cli.md',
  `---
title: CLI reference
description: Commands and options for Sawyer ${release.tag}.
---

These options apply to [Sawyer ${release.tag}](/download/). Run \`sawyer --version\` to check your copy.
If your version differs, use \`sawyer --help\` for its options.

\`\`\`text
${cliHelp(release)}
\`\`\`
`,
)
