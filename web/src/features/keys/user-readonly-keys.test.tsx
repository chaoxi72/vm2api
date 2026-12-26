import type { ReactNode } from 'react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import type { ApiKeyItem } from '@/types/panel-keys'
import { renderToStaticMarkup } from 'react-dom/server'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { MobileKeys } from '@/features/mobile/keys-page'
import { CodexConnectCard } from './codex-connect-card'
import { KeysPage, type KeyActions, type KeysView } from './index'

const state = vi.hoisted(() => ({
  role: 'user' as 'admin' | 'user',
  keys: [] as ApiKeyItem[],
  hooks: null as null | { values: unknown[]; cursor: number },
}))

vi.mock('react', async (importOriginal) => {
  const actual = await importOriginal<typeof import('react')>()
  return {
    ...actual,
    useState: (initial: unknown) => {
      if (!state.hooks) return actual.useState(initial as never)
      const idx = state.hooks.cursor++
      if (idx >= state.hooks.values.length) {
        state.hooks.values[idx] =
          typeof initial === 'function' ? (initial as () => unknown)() : initial
      }
      return [
        state.hooks.values[idx],
        (next: unknown) => {
          state.hooks!.values[idx] =
            typeof next === 'function'
              ? (next as (prev: unknown) => unknown)(state.hooks!.values[idx])
              : next
        },
      ]
    },
    useEffect: (
      effect: () => void | (() => void),
      deps?: readonly unknown[]
    ) => {
      if (state.hooks) return
      return actual.useEffect(effect, deps)
    },
  }
})

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children }: { children?: ReactNode }) => <a>{children}</a>,
}))

vi.mock('@/components/ui/dropdown-menu', () => ({
  DropdownMenu: ({ children }: { children?: ReactNode }) => <>{children}</>,
  DropdownMenuTrigger: ({ children }: { children?: ReactNode }) => (
    <>{children}</>
  ),
  DropdownMenuContent: ({ children }: { children?: ReactNode }) => (
    <div data-slot='dropdown-menu-content'>{children}</div>
  ),
  DropdownMenuSeparator: () => <hr />,
  DropdownMenuItem: ({
    children,
    'aria-label': ariaLabel,
  }: {
    children?: ReactNode
    'aria-label'?: string
  }) => (
    <button type='button' aria-label={ariaLabel}>
      {children}
    </button>
  ),
}))

vi.mock('@/features/mobile/header-slot', () => ({
  HeaderActions: ({ children }: { children?: ReactNode }) => (
    <div data-slot='header-actions'>{children}</div>
  ),
}))

vi.mock('@/features/mobile/bottom-sheet', () => ({
  BottomSheet: ({
    open,
    title,
    footer,
    children,
  }: {
    open: boolean
    title: ReactNode
    footer?: ReactNode
    children: ReactNode
  }) =>
    open ? (
      <div data-slot='bottom-sheet'>
        <header>{title}</header>
        {children}
        {footer ? <footer>{footer}</footer> : null}
      </div>
    ) : null,
}))

vi.mock('@tanstack/react-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@tanstack/react-query')>()
  return {
    ...actual,
    useQuery: (opts: { queryKey: readonly unknown[]; enabled?: boolean }) => {
      const key = opts.queryKey
      if (key[0] === 'panel' && key[1] === 'me') {
        return {
          data: { role: state.role, user: 'alice', views: ['keys'] },
          isLoading: false,
          error: null,
        }
      }
      if (key[0] === 'panel' && key[1] === 'api-keys') {
        return {
          data: {
            keys: state.keys,
            default_key_concurrency: 4,
          },
          isLoading: false,
          error: null,
          refetch: vi.fn(),
        }
      }
      if (key[0] === 'panel' && key[1] === 'vms') {
        return {
          data: opts.enabled ? { items: [] } : undefined,
          isPending: !opts.enabled,
          isLoading: false,
          error: null,
        }
      }
      return {
        data: undefined,
        isLoading: false,
        isPending: false,
        error: null,
      }
    },
  }
})

function makeKey(over: Partial<ApiKeyItem> = {}): ApiKeyItem {
  return {
    id: 'k-default',
    name: 'Default User Key',
    key_prefix: 'sk-vm-user',
    key_suffix: '9999',
    status: 'active',
    revealable: true,
    max_concurrency: 6,
    rpm: 120,
    tpm: 200000,
    requests: 18,
    allowed_models: ['gpt-5.4', 'gpt-5.3-codex'],
    scope_summary: {
      kind: 'new',
      access_mode: 'scoped',
      platforms: ['openai'],
      owner_id: null,
      pool_ids: [],
      pools: [],
      account_count: 2,
      channel_count: 0,
      conversion: null,
    },
    ...over,
  }
}

function noopActions(): KeyActions {
  return {
    busy: false,
    copying: false,
    rotating: false,
    onView: vi.fn(),
    onCopy: vi.fn(),
    onRotate: vi.fn(),
    onEdit: vi.fn(),
    onStats: vi.fn(),
    onToggle: vi.fn(),
    onReset: vi.fn(),
    onDelete: vi.fn(),
  }
}

function renderDesktop() {
  const qc = new QueryClient()
  return renderToStaticMarkup(
    <QueryClientProvider client={qc}>
      <KeysPage />
    </QueryClientProvider>
  )
}

function renderMobileDirect(
  overrides: Partial<KeysView> = {},
  openedKeyId: string | null = null
) {
  state.hooks = { values: openedKeyId ? [openedKeyId] : [], cursor: 0 }
  const items = overrides.shown ?? state.keys
  const props: KeysView = {
    loading: false,
    error: null,
    onRetry: vi.fn(),
    isAdmin: state.role === 'admin',
    total: overrides.total ?? items.length,
    shown: items,
    search: '',
    onSearch: vi.fn(),
    filter: 'any',
    onFilter: vi.fn(),
    onCreate: vi.fn(),
    actionsFor: () => noopActions(),
    ...overrides,
  }
  const html = renderToStaticMarkup(<MobileKeys {...props} />)
  state.hooks = null
  return html
}

beforeEach(() => {
  state.role = 'user'
  state.keys = [makeKey()]
  state.hooks = null
})

describe('normal user read-only keys (desktop KeysPage)', () => {
  it('hides all create/edit/rotate/toggle/reset/delete controls and shows default key, read-only actions, and assigned models', () => {
    const html = renderDesktop()

    // Read-only header description
    expect(html).toContain(
      '由管理员默认分配的专属 API Key 与可用模型配额（仅支持查看与复制，如需调整权限或模型请联系管理员）。'
    )

    // Default key & read-only actions rendered
    expect(html).toContain('Default User Key')
    expect(html).toContain('sk-vm-user…9999')
    expect(html).toContain('aria-label="复制密钥 Default User Key"')
    expect(html).toContain('aria-label="查看密钥 Default User Key"')
    expect(html).toContain('aria-label="查看统计 Default User Key"')

    // Admin-assigned allowed_models displayed clearly as badges
    expect(html).toContain('允许使用的模型：')
    expect(html).toContain('可用模型：')
    expect(html).toContain('gpt-5.4')
    expect(html).toContain('gpt-5.3-codex')
    expect(html).not.toContain('限 2 个模型')

    // Intranet Codex guidance without public npm install instruction
    expect(html).toContain('客户端下载')
    expect(html).toContain('PowerShell / CMD')
    expect(html).not.toContain('npm i -g @openai/codex')

    // Strictly NO mutation controls
    expect(html).not.toContain('创建密钥')
    expect(html).not.toContain('创建生图密钥')
    expect(html).not.toContain('编辑密钥')
    expect(html).not.toContain('>编辑<')
    expect(html).not.toContain('换新密钥')
    expect(html).not.toContain('>换新<')
    expect(html).not.toContain('停用')
    expect(html).not.toContain('清零配额')
    expect(html).not.toContain('删除密钥')
  })

  it('hides inline rotate button for non-revealable keys when role is user', () => {
    state.keys = [makeKey({ id: 'k-legacy', name: 'Legacy Key', revealable: false })]
    const html = renderDesktop()

    expect(html).toContain('Legacy Key')
    expect(html).toContain('aria-label="查看统计 Legacy Key"')
    expect(html).not.toContain('aria-label="复制密钥 Legacy Key"')
    expect(html).not.toContain('aria-label="查看密钥 Legacy Key"')
    expect(html).not.toContain('换新密钥')
    expect(html).not.toContain('>换新<')
    expect(html).not.toContain('编辑')
  })

  it('shows admin-contact empty state with no create button when user has no keys', () => {
    state.keys = []
    const html = renderDesktop()

    expect(html).toContain('管理员尚未为你分配默认密钥，请联系管理员处理。')
    expect(html).not.toContain('创建密钥')
    expect(html).not.toContain('创建生图密钥')
  })

  it('blocks programmatic openEditor and mutation handlers when role is user', () => {
    let captured: KeysView | null = null
    const View = (props: KeysView) => {
      captured = props
      return <div>captured</div>
    }
    state.hooks = { values: [], cursor: 0 }
    const qc = new QueryClient()
    renderToStaticMarkup(
      <QueryClientProvider client={qc}>
        <KeysPage view={View} />
      </QueryClientProvider>
    )
    const view = captured as unknown as KeysView
    expect(view.isAdmin).toBe(false)
    const actions = view.actionsFor(view.shown[0])
    view.onCreate(false)
    actions.onEdit()
    actions.onRotate(null)
    actions.onToggle(null)
    actions.onReset(null)
    actions.onDelete(null)

    // editor (index 0) and confirm dialog ids remain null/empty
    expect(state.hooks.values[0]).toBeNull()
    expect(state.hooks.values).not.toContain('k-default')
  })
})

describe('CodexConnectCard allowed models and intranet copy', () => {
  it('shows 模型：全部可用 when active key has no allowed_models restriction', () => {
    const html = renderToStaticMarkup(
      <CodexConnectCard keys={[makeKey({ allowed_models: [] })]} />
    )
    expect(html).toContain('模型：全部可用')
    expect(html).toContain('客户端下载')
    expect(html).not.toContain('npm i -g @openai/codex')
  })

  it('shows each assigned model badge when active key restricts allowed_models', () => {
    const html = renderToStaticMarkup(
      <CodexConnectCard
        keys={[makeKey({ allowed_models: ['gpt-5.4', 'o3-pro'] })]}
      />
    )
    expect(html).toContain('可用模型：')
    expect(html).toContain('gpt-5.4')
    expect(html).toContain('o3-pro')
    expect(html).not.toContain('模型：全部可用')
  })
})

describe('normal user read-only keys (MobileKeys)', () => {
  it('hides create header actions and all mutation actions in opened KeySheet for role user', () => {
    const html = renderMobileDirect({}, 'k-default')

    // Key row & models
    expect(html).toContain('Default User Key')
    expect(html).toContain('gpt-5.4')
    expect(html).toContain('gpt-5.3-codex')

    // Read-only sheet footer & actions
    expect(html).toContain('复制密钥')
    expect(html).toContain('查看统计')
    expect(html).toContain('查看密钥')

    // Strictly NO mutation actions in header or sheet
    expect(html).not.toContain('创建密钥')
    expect(html).not.toContain('创建生图密钥')
    expect(html).not.toContain('编辑密钥')
    expect(html).not.toContain('换新密钥')
    expect(html).not.toContain('停用密钥')
    expect(html).not.toContain('启用密钥')
    expect(html).not.toContain('清零配额')
    expect(html).not.toContain('删除密钥')
  })

  it('omits rotate footer button for non-revealable keys in MobileKeys KeySheet when role is user', () => {
    state.keys = [makeKey({ id: 'k-nr', name: 'Hidden Key', revealable: false })]
    const html = renderMobileDirect({}, 'k-nr')

    expect(html).toContain('查看统计')
    expect(html).not.toContain('复制密钥')
    expect(html).not.toContain('查看密钥')
    expect(html).not.toContain('换新密钥')
    expect(html).not.toContain('编辑密钥')
    expect(html).not.toContain('删除密钥')
  })

  it('shows admin-contact empty state without create button in MobileKeys when user has no keys', () => {
    state.keys = []
    const html = renderMobileDirect({ total: 0, shown: [] })

    expect(html).toContain('管理员尚未为你分配默认密钥，请联系管理员处理。')
    expect(html).not.toContain('创建密钥')
  })
})

describe('admin full key management controls preserved', () => {
  it('renders create, edit, rotate, toggle, reset, and delete controls on desktop KeysPage for admin', () => {
    state.role = 'admin'
    state.keys = [
      makeKey({ id: 'k-a', name: 'Admin Key', revealable: true }),
      makeKey({ id: 'k-b', name: 'Old Key', revealable: false }),
    ]
    const html = renderDesktop()

    expect(html).toContain('创建密钥')
    expect(html).toContain('创建生图密钥')
    expect(html).toContain('aria-label="复制密钥 Admin Key"')
    expect(html).toContain('aria-label="编辑密钥 Admin Key"')
    expect(html).toContain('aria-label="换新密钥 Admin Key"')
    expect(html).toContain('aria-label="换新密钥 Old Key"')
    expect(html).toContain('aria-label="查看密钥 Admin Key"')
    expect(html).toContain('aria-label="查看统计 Admin Key"')
    expect(html).toContain('aria-label="停用密钥 Admin Key"')
    expect(html).toContain('aria-label="清零密钥 Admin Key 配额"')
    expect(html).toContain('aria-label="删除密钥 Admin Key"')
  })

  it('renders create header actions and full KeySheet mutation controls on MobileKeys for admin', () => {
    state.role = 'admin'
    state.keys = [makeKey({ id: 'k-a', name: 'Admin Key', revealable: true })]
    const html = renderMobileDirect({}, 'k-a')

    expect(html).toContain('创建密钥')
    expect(html).toContain('创建生图密钥')
    expect(html).toContain('复制密钥')
    expect(html).toContain('查看统计')
    expect(html).toContain('查看密钥')
    expect(html).toContain('编辑密钥')
    expect(html).toContain('换新密钥')
    expect(html).toContain('停用密钥')
    expect(html).toContain('清零配额')
    expect(html).toContain('删除密钥')

    // Non-revealable key shows rotate button in footer for admin
    state.keys = [makeKey({ id: 'k-b', name: 'Old Key', revealable: false })]
    const nonRevealableHtml = renderMobileDirect({}, 'k-b')
    expect(nonRevealableHtml).toContain('<footer>')
    expect(nonRevealableHtml).toContain('换新密钥')

    // Empty state for admin still has create button
    const emptyHtml = renderMobileDirect({ total: 0, shown: [] })
    expect(emptyHtml).toContain('创建密钥')
  })
})
