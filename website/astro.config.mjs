import { defineConfig } from 'astro/config'
import starlight from '@astrojs/starlight'

const mode = process.env.SITE_MODE ?? 'public'
const internal = mode === 'preview'
const site = 'https://sawyer.build'
const socialImage = `${site}/sawyer.png`
const socialImageAlt =
  'Sawyer: A small, formally verified async harness. Terminal session fixing retry backoff overflow in crates/billing/src/retry.rs.'

export default defineConfig({
  site,
  trailingSlash: 'always',
  integrations: [
    starlight({
      title: mode === 'public' ? 'Sawyer beta' : 'Sawyer',
      description:
        'Sawyer is a Rust agent harness verified with Quint specifications and benchmarked for low memory usage.',
      favicon: '/mark.svg',
      customCss: ['./src/docs.css'],
      pagefind: true,
      head: [
        { tag: 'meta', attrs: { property: 'og:image', content: socialImage } },
        { tag: 'meta', attrs: { property: 'og:image:width', content: '1200' } },
        { tag: 'meta', attrs: { property: 'og:image:height', content: '630' } },
        { tag: 'meta', attrs: { property: 'og:image:alt', content: socialImageAlt } },
        { tag: 'meta', attrs: { name: 'twitter:image', content: socialImage } },
        { tag: 'meta', attrs: { name: 'twitter:image:alt', content: socialImageAlt } },
        ...(mode === 'stable'
          ? []
          : [{ tag: 'meta', attrs: { name: 'robots', content: 'noindex,nofollow' } }]),
      ],
      expressiveCode: { defaultProps: { wrap: true, preserveIndent: false } },
      sidebar: [
        ...(internal ? [{ label: 'Preview checklist', link: '/testing/' }] : []),
        {
          label: 'Start here',
          items: ['docs', 'docs/providers', 'docs/faq', { label: 'Installation', link: '/install/' }],
        },
        { label: 'Guides', items: [
          'docs/terminal', 'docs/integrations', 'docs/maintenance', ...(internal ? ['docs/rehearsal'] : []),
        ] },
        {
          label: 'Reference',
          items: ['docs/cli', 'docs/settings', 'docs/architecture', { label: 'Benchmarks', link: '/benchmarks/' }, { label: 'Changelog', link: '/changelog/' }],
        },
        { label: 'Distribution and trust', items: [
          'docs/project/distribution', 'docs/project/trust', 'docs/project/privacy', 'docs/project/security',
        ] },
        { label: 'Project', items: [
          'docs/project/roadmap', 'docs/project/contributing', 'docs/project/governance', 'docs/project/conduct', 'docs/project/license',
        ] },
        { label: 'Home', link: '/' },
      ],
    }),
  ],
})
