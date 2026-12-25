import { describe, expect, it } from 'vitest'
import { parseBatchCodexInput } from './codex-quick-import'

function fakeJwt(payload: Record<string, unknown>) {
  const head = Buffer.from(JSON.stringify({ alg: 'none' })).toString(
    'base64url'
  )
  const body = Buffer.from(JSON.stringify(payload)).toString('base64url')
  return `${head}.${body}.sig`
}

describe('parseBatchCodexInput', () => {
  it('parses JSON array and extracts email from JWT tokens', () => {
    const raw = JSON.stringify([
      {
        tokens: {
          access_token: fakeJwt({ email: 'alpha@example.com' }),
          refresh_token: 'rt_1',
        },
      },
      {
        name: 'Team-B',
        email: 'beta@example.com',
        access_token: 'at_2',
      },
    ])
    const parsed = parseBatchCodexInput(raw)
    expect(parsed).toHaveLength(2)
    expect(parsed[0]?.email).toBe('alpha@example.com')
    expect(parsed[0]?.label).toBe('alpha@example.com')
    expect(parsed[1]?.label).toBe('Team-B')
    expect(parsed[1]?.email).toBe('beta@example.com')
  })

  it('parses multi-line JSONL input cleanly', () => {
    const raw = [
      JSON.stringify({ email: 'one@example.com', refresh_token: 'rt_1' }),
      JSON.stringify({ email: 'two@example.com', refresh_token: 'rt_2' }),
    ].join('\n')
    const parsed = parseBatchCodexInput(raw)
    expect(parsed).toHaveLength(2)
    expect(parsed.map((p) => p.email)).toEqual([
      'one@example.com',
      'two@example.com',
    ])
  })
})
