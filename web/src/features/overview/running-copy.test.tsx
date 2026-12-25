import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { OverviewPage } from './index'

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children }: { children?: React.ReactNode }) => <a>{children}</a>,
}))

vi.mock('@tanstack/react-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@tanstack/react-query')>()
  return {
    ...actual,
    useQuery: () => ({
      data: {
        vms: [{ id: 'a', status: '' }],
        summary: {},
        totals: {},
        ops: {},
      },
      isLoading: false,
      error: null,
    }),
  }
})

describe('overview codex account wording', () => {
  it('describes the imported Codex account count without legacy VM jargon', () => {
    const html = renderToStaticMarkup(<OverviewPage />)
    expect(html).toContain('已导入 Codex 账号')
    expect(html).not.toContain('判定为运行的虚拟机')
    expect(html).not.toContain('>在线<')
  })
})
