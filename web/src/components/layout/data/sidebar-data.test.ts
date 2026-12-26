import { describe, expect, it } from 'vitest'
import { homePathFor, navGroupsFor, visibleNavGroups } from './sidebar-data'

describe('sidebar permissions', () => {
  it('does not treat an explicit empty view list as unrestricted', () => {
    expect(navGroupsFor([])).toEqual([])
  })

  it('shows only routes named by the panel capability list', () => {
    const groups = navGroupsFor(['overview', 'logs'])
    const urls = groups.flatMap((group) => group.items.map((item) => item.url))

    expect(urls).toEqual(['/overview', '/logs'])
  })

  it('keeps the monitoring pages together in hub order', () => {
    // A stale `usage` capability from an older server must not resurrect the removed page.
    const groups = navGroupsFor([
      'usage',
      'logs',
      'statistics',
      'overview',
      'vm',
    ])

    expect(groups[0].title).toBe('监控')
    expect(groups[0].items.map((item) => item.url)).toEqual([
      '/overview',
      '/statistics',
      '/logs',
    ])
    // 精简侧栏按 Codex 资源分组，仅展示当前能力表内的页面。
    expect(groups[1].title).toBe('Codex 资源')
    expect(groups[1].items.map((item) => item.url)).toEqual(['/vm'])
    expect(
      navGroupsFor(['vm', 'pools'])[0].items.map((item) => item.url)
    ).toEqual(['/vm', '/pools'])
  })

  it('lands each role on 总览, else 接入与密钥, else Codex 账号, else its first page', () => {
    expect(homePathFor(null)).toBe('/overview')
    expect(homePathFor(['overview', 'logs', 'vm'])).toBe('/overview')
    expect(homePathFor(['keys', 'logs', 'statistics'])).toBe('/keys')
    expect(homePathFor(['vm', 'proxies', 'logs'])).toBe('/vm')
    expect(homePathFor(['logs'])).toBe('/logs')
    expect(homePathFor(['billing'])).toBe('/login')
    expect(homePathFor([])).toBe('/login')
  })

  it('lands a phone on 待办 when the account can see it', () => {
    expect(homePathFor(['overview', 'vm'], true)).toBe('/todo')
    expect(homePathFor(['vm', 'keys'], true)).toBe('/todo')
    expect(homePathFor(['overview', 'logs'], true)).toBe('/overview')
    expect(homePathFor(['keys', 'logs'], true)).toBe('/keys')
    expect(homePathFor([], true)).toBe('/login')
  })

  it('shows nothing until /me arrives and nothing for an unknown role', () => {
    expect(visibleNavGroups(null)).toEqual([])
    expect(visibleNavGroups(undefined)).toEqual([])
    expect(visibleNavGroups({ role: 'guest', views: ['overview'] })).toEqual([])
    expect(visibleNavGroups({ views: null })).toEqual([])
  })

  it('normalises /me before filtering the sidebar', () => {
    const urls = visibleNavGroups({
      role: 'user',
      views: ['/vm', 'keys'],
    }).flatMap((group) => group.items.map((item) => item.url))
    expect(urls).toEqual(['/vm', '/keys', '/downloads'])
    const adminUrls = visibleNavGroups({ role: 'admin', views: null }).flatMap(
      (group) => group.items.map((item) => item.url)
    )
    expect(adminUrls).toContain('/users')
    expect(adminUrls).toContain('/downloads')
    expect(adminUrls).not.toContain('/keys')
  })
})
