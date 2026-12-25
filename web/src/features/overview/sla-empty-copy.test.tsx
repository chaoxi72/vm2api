import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { TrafficOps } from './traffic-ops'

describe('overview SLA empty wording', () => {
  it('does not present a default perfect SLA when there are no requests', () => {
    const html = renderToStaticMarkup(
      <TrafficOps
        ops={{ requests: 0, success: 0, errors: 0, sla: 1, error_rate: 0 }}
      />
    )
    expect(html).toContain('所选时段无请求')
    expect(html).not.toContain('100.0%')
    expect(html).not.toContain('0.0%')
  })

  it('does not claim an unknown window has no requests', () => {
    const html = renderToStaticMarkup(<TrafficOps ops={undefined} />)
    expect(html).not.toContain('所选时段无请求')
  })

  it('keeps the measured rates when every request succeeded', () => {
    const html = renderToStaticMarkup(
      <TrafficOps
        ops={{ requests: 2, success: 2, errors: 0, sla: 1, error_rate: 0 }}
      />
    )
    expect(html).toContain('100.0%')
    expect(html).toContain('0.0%')
    expect(html).not.toContain('所选时段无请求')
  })

  it('renders GPT / Codex model family table with semantic table, scope=col headers, and keyboard-scrollable region', () => {
    const html = renderToStaticMarkup(
      <TrafficOps
        showModels
        ops={{
          requests: 4,
          success: 4,
          errors: 0,
          by_model: [
            { model: 'gpt-6.2-sol', requests: 3, errors: 0 },
            { model: 'o4-mini', requests: 1, errors: 0 },
          ],
        }}
      />
    )
    expect(html).toContain('<table')
    expect(html).toContain('<th scope="col"')
    expect(html).toContain('role="region"')
    expect(html).toContain('tabindex="0"')
    expect(html).toContain('GPT-6.3 Astra')
    expect(html).toContain('GPT-6.2 Sol')
    expect(html).toContain('GPT-6 Luna')
    expect(html).toContain('GPT-5 / Codex')
    expect(html).toContain('o4-mini')
    expect(html).not.toContain('Opus')
    expect(html).not.toContain('Sonnet')
    expect(html).not.toContain('Haiku')
  })
})
