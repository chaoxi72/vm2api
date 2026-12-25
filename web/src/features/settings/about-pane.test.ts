import { createElement } from 'react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { AboutPane } from './about-pane'
import {
  geminiHostUpgradeHint,
  type MaintenanceSnapshot,
} from './gemini-maintenance'

function renderAbout() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  })
  try {
    return renderToStaticMarkup(
      createElement(QueryClientProvider, { client }, createElement(AboutPane))
    )
  } finally {
    client.clear()
  }
}

const hostSnapshot = (
  version: string,
  extra: Partial<MaintenanceSnapshot> = {}
): MaintenanceSnapshot => ({
  available: true,
  install_dir: '/srv/vm2api',
  service: { installed: true, active: true },
  payload: {
    state: 'installed',
    version: '0.6.49',
    cli_version: '1.6.0',
    activation_required: false,
    issue: null,
  },
  checks: [],
  host_bundle_version: version,
  control_plane_version: '2.0.262',
  releases: [],
  rollback: { available: false, version: null },
  job: null,
  ...extra,
})

describe('local-only AboutPane', () => {
  it('renders CLIProxyApi local product info without remote release checks', () => {
    const html = renderAbout()
    expect(html).toContain('关于 CLIProxyApi')
    expect(html).toContain('本地控制面')
    expect(html).toContain('远程版本检查已关闭')
    expect(html).toContain('docker compose up -d --build')
    expect(html).not.toContain('github.com/dofastted/vm2api')
    expect(html).not.toContain('从面板发起')
  })
})

describe('geminiHostUpgradeHint helper', () => {
  it('reports outdated when host version lags control plane and stays quiet when aligned', () => {
    const outdated = geminiHostUpgradeHint(hostSnapshot('2.0.261'), false)
    expect(outdated?.kind).toBe('outdated')
    if (outdated?.kind === 'outdated') {
      expect(outdated.command).toContain('/srv/vm2api')
    }

    const current = geminiHostUpgradeHint(hostSnapshot('2.0.262'), false)
    expect(current).toBeNull()
  })

  it('returns unknown when query failed and null when older control plane omits field', () => {
    expect(geminiHostUpgradeHint(undefined, true)?.kind).toBe('unknown')
    expect(geminiHostUpgradeHint(undefined, false)).toBeNull()
  })
})
