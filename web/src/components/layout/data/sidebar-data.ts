import { canOpenPath, normalizeMeViews } from '@/config/nav'
import { extensions } from '@/extensions/registry'
import type { WebExtension } from '@/extensions/types'
import {
  Cable,
  ChartColumn,
  Download,
  KeyRound,
  LayoutDashboard,
  MonitorDown,
  Network,
  ScrollText,
  Server,
  Settings,
  Users,
} from 'lucide-react'
import { isMobileViewport } from '@/lib/mobile-viewport'
import type { NavGroup, SidebarData } from '../types'

// 精简后的 Codex 优先侧栏：
// 管理员聚焦总览/统计/日志、Codex 账号与池/代理、用户与密钥及设置；
// 普通用户按 /me 视图仅看到「接入与密钥」「统计」「日志」。
const ALL_GROUPS: NavGroup[] = [
  {
    title: '监控',
    items: [
      { title: '总览', url: '/overview', icon: LayoutDashboard },
      { title: '统计', url: '/statistics', icon: ChartColumn },
      { title: '日志', url: '/logs', icon: ScrollText },
    ],
  },
  {
    title: 'Codex 资源',
    items: [
      { title: 'Codex 账号', url: '/vm', icon: Server },
      { title: '导入账号', url: '/import', icon: Download },
      { title: '分组池', url: '/pools', icon: Network },
      { title: '代理池', url: '/proxies', icon: Cable },
    ],
  },
  {
    title: '权限与系统',
    items: [
      { title: '接入与密钥', url: '/keys', icon: KeyRound },
      { title: '用户与权限', url: '/users', icon: Users },
      { title: '设置', url: '/settings', icon: Settings },
    ],
  },
]

/** 主干分组加上扩展的侧栏条目：同名分组追加到末尾，没有时新建分组。 */
export function allNavGroups(
  exts: readonly WebExtension[] = extensions
): NavGroup[] {
  const extra = exts.flatMap((ext) => ext.nav ?? [])
  if (!extra.length) return ALL_GROUPS
  const groups = ALL_GROUPS.map((group) => ({
    ...group,
    items: [...group.items],
  }))
  for (const { group, item } of extra) {
    const target = groups.find((g) => g.title === group)
    if (target) target.items.push(item)
    else groups.push({ title: group, items: [item] })
  }
  return groups
}

export function navGroupsFor(
  views?: readonly string[] | null,
  exts: readonly WebExtension[] = extensions
): NavGroup[] {
  const groups = allNavGroups(exts)
  if (views == null) return groups
  return groups
    .map((group) => ({
      ...group,
      items: group.items.filter(
        (item) => item.url != null && canOpenPath(views, String(item.url), exts)
      ),
    }))
    .filter((group) => group.items.length > 0)
}

/**
 * 当前账号的侧栏 / 命令菜单。`me` 为空表示 `/api/panel/me` 还没返回：什么都不显示，
 * 而不是先闪出全部分组；角色不明时同样是空表（见 `normalizeMeViews`）。
 */
export function visibleNavGroups(
  me:
    | { role?: string | null; views?: readonly string[] | null }
    | null
    | undefined
): NavGroup[] {
  if (!me) return []
  const groups = navGroupsFor(normalizeMeViews(me.role, me.views))
  if (!groups.length) return []
  const filtered =
    me.role === 'admin'
      ? groups
          .map((group) => ({
            ...group,
            items: group.items.filter((item) => item.url !== '/keys'),
          }))
          .filter((group) => group.items.length > 0)
      : groups.map((group) => ({ ...group, items: [...group.items] }))

  // 所有已登录角色（管理员 + 内网普通用户）都展示「客户端下载」入口，便于断网电脑直接获取 Windows Codex 离线包。
  const downloadItem = {
    title: '客户端下载',
    url: '/downloads',
    icon: MonitorDown,
  }
  const sysGroup = filtered.find((g) => g.title === '权限与系统')
  if (sysGroup) {
    sysGroup.items.push(downloadItem)
  } else {
    filtered.push({ title: '客户端', items: [downloadItem] })
  }
  return filtered
}

/**
 * Landing page for a role: 总览, else 接入与密钥, else Codex 账号, else its first sidebar page.
 * On a phone 待办 comes first when the account has `vm` access.
 */
export function homePathFor(
  views?: readonly string[] | null,
  mobile = isMobileViewport()
): string {
  const preferred = [
    ...(mobile ? ['/todo'] : []),
    '/overview',
    '/keys',
    '/vm',
  ].find((path) => canOpenPath(views, path))
  if (preferred) return preferred
  const first = navGroupsFor(views)[0]?.items[0]?.url
  return first ? String(first) : '/login'
}

export const sidebarData: SidebarData = {
  user: {
    name: 'admin',
    email: 'admin',
    avatar: '',
  },
  teams: [
    {
      name: 'CLIProxyApi',
      logo: LayoutDashboard,
      plan: 'Console API',
    },
  ],
  navGroups: ALL_GROUPS,
}
