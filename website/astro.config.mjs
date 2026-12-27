import { defineConfig } from 'astro/config'
import starlight from '@astrojs/starlight'

const mode = process.env.SITE_MODE ?? 'public'
const internal = mode === 'preview'

export default defineConfig({
  site: 'https://sawyer.build',
  trailingSlash: 'always',
  integrations: [
    starlight({
      title: mode === 'public' ? 'Sawyer beta' : 'Sawyer',
      favicon: '/mark.svg',
      customCss: ['./src/docs.css'],
      pagefind: true,
      head: mode === 'stable' ? [] : [
        { tag: 'meta', attrs: { name: 'robots', content: 'noindex,nofollow' } },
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
