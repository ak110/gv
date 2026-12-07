import { defineConfig } from 'vitepress'

// 見出しIDの生成。VitePress 1.6.4の既定のslugify（@mdit-vue/sharedを同梱したもので、直接importできない）と
// 同じ変換の後に合成形（NFC）へ正規化する。既定の変換はNFKDで分解した後にラテン文字の結合記号（U+0300〜U+036F）
// だけを除くため、仮名の濁点・半濁点（U+3099・U+309A）が分解形のまま残り、合成形で書いた見出しへのリンクと一致しない。
// VitePressを更新したら、既定のslugifyとの差がNFCの正規化だけであることを確かめる。
const rControl = /[\u0000-\u001f]/g
const rSpecial = /[\s~`!@#$%^&*()\-_+=[\]{}|\\;:"'“”‘’<>,.?/]+/g
const rCombining = /[̀-ͯ]/g
const slugify = (str: string): string =>
  str
    .normalize('NFKD')
    .replace(rCombining, '')
    .replace(rControl, '')
    .replace(rSpecial, '-')
    .replace(/-{2,}/g, '-')
    .replace(/^-+|-+$/g, '')
    .replace(/^(\d)/, '_$1')
    .toLowerCase()
    .normalize('NFC')

const siteUrl = 'https://ak110.github.io/gv/'

// cleanUrlsを使わないため、index.md以外は拡張子を.htmlに置き換えたパスで公開される。 (pyfltr: allow-comment)
const pageUrl = (relativePath: string): string =>
  siteUrl + relativePath.replace(/(^|\/)index\.md$/, '$1').replace(/\.md$/, '.html')

const pageDescriptions = new Map<string, unknown>()

const checkPageDescriptions = (): void => {
  const missing: string[] = []
  const pagesByDescription = new Map<string, string[]>()
  for (const [page, description] of pageDescriptions) {
    if (typeof description !== 'string' || description.trim() === '') {
      missing.push(page)
      continue
    }
    pagesByDescription.set(description, [...(pagesByDescription.get(description) ?? []), page])
  }
  const duplicated = [...pagesByDescription.values()].filter((pages) => pages.length > 1)
  if (missing.length > 0 || duplicated.length > 0) {
    throw new Error(
      [
        'ページのfrontmatterのdescriptionを、各ページの内容に合う他のページと異なる文にしてください。',
        ...missing.map((page) => `descriptionが無いページ: ${page}`),
        ...duplicated.map((pages) => `descriptionが同じページ: ${pages.join(', ')}`),
      ].join('\n'),
    )
  }
}

export default defineConfig({
  lang: 'ja',
  title: 'ぐらびゅ',
  description: 'Windows用画像ビューアー',
  base: '/gv/',

  // favicon.icoはresources/icon1.icoの複製、og-image.pngはそれを最近傍補間で512×512へ拡大し白地へ合成したもの。 (pyfltr: allow-comment)
  head: [['link', { rel: 'icon', href: '/gv/favicon.ico' }]],

  transformPageData: (pageData) => {
    pageDescriptions.set(pageData.relativePath, pageData.frontmatter.description)
  },

  buildEnd: checkPageDescriptions,

  transformHead: ({ pageData, title, description }) => [
    ['meta', { property: 'og:type', content: 'website' }],
    ['meta', { property: 'og:site_name', content: 'ぐらびゅ' }],
    ['meta', { property: 'og:locale', content: 'ja_JP' }],
    ['meta', { property: 'og:title', content: title }],
    ['meta', { property: 'og:description', content: description }],
    ['meta', { property: 'og:url', content: pageUrl(pageData.relativePath) }],
    ['meta', { property: 'og:image', content: `${siteUrl}og-image.png` }],
  ],

  markdown: {
    anchor: { slugify },
  },

  themeConfig: {
    nav: [
      { text: 'ホーム', link: '/' },
      { text: 'はじめに', link: '/guide/getting-started' },
    ],

    sidebar: [
      {
        text: 'ユーザーガイド',
        items: [
          { text: 'はじめに', link: '/guide/getting-started' },
          { text: '画像の表示', link: '/guide/viewing' },
          { text: 'ナビゲーション', link: '/guide/navigation' },
          { text: 'ファイル操作', link: '/guide/file-operations' },
          { text: '画像編集', link: '/guide/editing' },
          { text: '対応フォーマット', link: '/guide/formats' },
          { text: 'カスタマイズ', link: '/guide/customization' },
        ],
      },
      {
        text: '開発者向け',
        items: [
          { text: 'コンセプト', link: '/development/concept' },
          { text: 'アーキテクチャ', link: '/development/architecture' },
          { text: '開発ガイド', link: '/development/development' },
        ],
      },
    ],

    socialLinks: [
      { icon: 'github', link: 'https://github.com/ak110/gv' },
    ],

    search: {
      provider: 'local',
    },

    docFooter: {
      prev: '前のページ',
      next: '次のページ',
    },
    darkModeSwitchLabel: '外観',
    returnToTopLabel: 'トップに戻る',
    outline: {
      label: '目次',
    },
  },
})
