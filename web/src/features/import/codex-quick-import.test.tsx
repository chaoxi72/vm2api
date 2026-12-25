import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { CodexQuickImport, parseBatchCodexInput } from './codex-quick-import'

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children, to }: { children: React.ReactNode; to: string }) => (
    <a href={to}>{children}</a>
  ),
}))

describe('CodexQuickImport', () => {
  it('renders headless-server browser OAuth tab by default alongside auth.json and batch modes', () => {
    const html = renderToStaticMarkup(
      <QueryClientProvider client={new QueryClient()}>
        <CodexQuickImport />
      </QueryClientProvider>
    )
    expect(html).toContain('浏览器登录')
    expect(html).toContain('导入 auth.json')
    expect(html).toContain('批量导入')
    expect(html).toContain('服务器无需图形界面')
    expect(html).toContain('生成 OAuth 登录链接')
    expect(html).toContain('localhost:1455')
  })

  it('parses batch JSON arrays, wrapped accounts, and JSONL inputs', () => {
    const arr = parseBatchCodexInput(
      JSON.stringify([
        { email: 'a@example.com', tokens: { access_token: 't1' } },
        { name: 'acct-b', tokens: { access_token: 't2' } },
      ])
    )
    expect(arr).toHaveLength(2)
    expect(arr[0].email).toBe('a@example.com')
    expect(arr[1].label).toBe('acct-b')

    const jsonl = parseBatchCodexInput(
      '{"email":"u1@test.com","access_token":"x"}\n{"email":"u2@test.com","access_token":"y"}'
    )
    expect(jsonl).toHaveLength(2)
    expect(jsonl[1].email).toBe('u2@test.com')
  })
})
