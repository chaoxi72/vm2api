import type { ReactNode } from 'react'
import {
  QueryClient,
  QueryClientProvider,
  type UseMutationOptions,
  type useMutation as UseMutationFn,
} from '@tanstack/react-query'
import type { ApiKeyItem } from '@/types/panel-keys'
import type { SchedulerPool } from '@/types/panel-pools'
import type { PanelUser } from '@/types/panel-users'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import * as apiModule from '@/lib/api'
import type { PolicyPayload } from '@/features/models/policy'
import { CONCURRENCY_DEFAULT } from './user-concurrency'

function textOf(node: unknown): string {
  if (typeof node === 'string' || typeof node === 'number') return String(node)
  if (Array.isArray(node)) return node.map(textOf).join('')
  if (node && typeof node === 'object' && 'props' in node) {
    return textOf((node as { props?: { children?: unknown } }).props?.children)
  }
  return ''
}

const harness = vi.hoisted(() => ({
  hooks: null as null | {
    values: unknown[]
    cursor: number
    refs: Array<{ current: unknown }>
    refCursor: number
    effectDeps: Array<readonly unknown[] | undefined>
    effectCursor: number
  },
  runEffects: false,
  pendingEffects: [] as Array<() => void | (() => void)>,
  queryCalls: [] as Array<{ queryKey: readonly unknown[]; enabled?: boolean }>,
  policyResponse: {
    data: undefined as PolicyPayload | undefined,
    isError: false,
    isLoading: false,
  },
  usersData: { items: [] as PanelUser[] },
  keysData: { keys: [] as ApiKeyItem[] },
  poolsData: [] as SchedulerPool[],
  buttons: [] as Array<{
    label: string
    onClick?: () => void
    disabled?: boolean
    type?: string
  }>,
  rawButtons: [] as Array<{
    label: string
    onClick?: () => void
    ariaPressed?: boolean
    title?: string
  }>,
  inputs: [] as Array<{
    id?: string
    value?: unknown
    onChange?: (e: { target: { value: string } }) => void
    onBlur?: () => void
  }>,
  checkboxes: [] as Array<{
    checked?: boolean
    onCheckedChange?: (checked: boolean) => void
  }>,
  selects: [] as Array<{
    value?: string
    onValueChange?: (value: string) => void
  }>,
  forms: [] as Array<{
    onSubmit?: (e: { preventDefault: () => void }) => void
  }>,
  mutations: [] as Array<{
    options: UseMutationOptions<unknown, Error, unknown, unknown>
    mutateSpy: ReturnType<typeof vi.fn>
  }>,
  toastError: vi.fn(),
  toastSuccess: vi.fn(),
  toastInfo: vi.fn(),
}))

function collectDomHandlers(node: unknown): void {
  if (!node || typeof node !== 'object') return
  if (Array.isArray(node)) {
    for (const item of node) collectDomHandlers(item)
    return
  }
  if ('type' in node && 'props' in node) {
    const el = node as {
      type: unknown
      props?: Record<string, unknown> & { children?: unknown }
    }
    const props = el.props ?? {}
    if (el.type === 'button') {
      harness.rawButtons.push({
        label: textOf(props.children).trim(),
        onClick: props.onClick as (() => void) | undefined,
        ariaPressed: props['aria-pressed'] as boolean | undefined,
        title: props.title as string | undefined,
      })
    } else if (el.type === 'form') {
      harness.forms.push({
        onSubmit: props.onSubmit as
          | ((e: { preventDefault: () => void }) => void)
          | undefined,
      })
    }
    collectDomHandlers(props.children)
  }
}

vi.mock('sonner', () => ({
  toast: {
    error: harness.toastError,
    success: harness.toastSuccess,
    info: harness.toastInfo,
  },
}))

vi.mock('react', async (importOriginal) => {
  const actual = await importOriginal<typeof import('react')>()
  return {
    ...actual,
    useState: (initial: unknown) => {
      if (!harness.hooks) return actual.useState(initial as never)
      const idx = harness.hooks.cursor++
      if (idx >= harness.hooks.values.length) {
        harness.hooks.values[idx] =
          typeof initial === 'function' ? (initial as () => unknown)() : initial
      }
      return [
        harness.hooks.values[idx],
        (next: unknown) => {
          harness.hooks!.values[idx] =
            typeof next === 'function'
              ? (next as (prev: unknown) => unknown)(harness.hooks!.values[idx])
              : next
        },
      ]
    },
    useRef: (initial: unknown) => {
      if (!harness.hooks) return actual.useRef(initial)
      const idx = harness.hooks.refCursor++
      if (!(idx in harness.hooks.refs)) {
        harness.hooks.refs[idx] = { current: initial }
      }
      return harness.hooks.refs[idx]
    },
    useEffect: (
      effect: () => void | (() => void),
      deps?: readonly unknown[]
    ) => {
      if (!harness.hooks) return actual.useEffect(effect, deps)
      if (!harness.runEffects) return
      const idx = harness.hooks.effectCursor++
      const prev = harness.hooks.effectDeps[idx]
      const changed =
        prev === undefined ||
        !deps ||
        deps.length !== prev.length ||
        deps.some((d, i) => !Object.is(d, prev[i]))
      if (changed) {
        harness.hooks.effectDeps[idx] = deps
        harness.pendingEffects.push(effect)
      }
    },
  }
})

vi.mock('@tanstack/react-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@tanstack/react-query')>()
  return {
    ...actual,
    useQuery: (opts: { queryKey: readonly unknown[]; enabled?: boolean }) => {
      harness.queryCalls.push({
        queryKey: opts.queryKey,
        enabled: opts.enabled,
      })
      const key = opts.queryKey
      if (key[0] === 'panel' && key[1] === 'model-policy') {
        if (opts.enabled === false) {
          return { data: undefined, isError: false, isLoading: false }
        }
        return harness.policyResponse
      }
      if (key[0] === 'panel' && key[1] === 'users') {
        return { data: harness.usersData, isLoading: false, error: null }
      }
      if (key[0] === 'panel' && key[1] === 'api-keys') {
        return { data: harness.keysData, isLoading: false, error: null }
      }
      if (key[0] === 'panel' && key[1] === 'scheduler-pools') {
        return { data: harness.poolsData, isLoading: false, error: null }
      }
      return { data: undefined, isLoading: false, error: null }
    },
    useMutation: ((
      options: UseMutationOptions<unknown, Error, unknown, unknown>,
      qc?: QueryClient
    ) => {
      const result = (actual.useMutation as typeof UseMutationFn)(options, qc)
      const mutateSpy = vi.fn((vars: unknown) =>
        options.mutationFn ? options.mutationFn(vars, {} as never) : undefined
      )
      harness.mutations.push({ options, mutateSpy })
      if (!harness.hooks) return result
      return {
        ...result,
        isPending: false,
        mutate: mutateSpy,
      }
    }) as typeof UseMutationFn,
  }
})

vi.mock('@/components/ui/button', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/components/ui/button')>()
  return {
    ...actual,
    Button: (props: React.ComponentProps<typeof actual.Button>) => {
      harness.buttons.push({
        label: textOf(props.children).trim(),
        onClick: props.onClick as (() => void) | undefined,
        disabled: props.disabled,
        type: props.type,
      })
      return actual.Button(props)
    },
  }
})

vi.mock('@/components/ui/input', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/components/ui/input')>()
  return {
    ...actual,
    Input: (props: React.ComponentProps<typeof actual.Input>) => {
      harness.inputs.push({
        id: props.id,
        value: props.value,
        onChange: props.onChange as unknown as (e: {
          target: { value: string }
        }) => void,
        onBlur: props.onBlur as unknown as (() => void) | undefined,
      })
      return actual.Input(props)
    },
  }
})

vi.mock('@/components/password-input', () => ({
  PasswordInput: (props: {
    id?: string
    value?: string
    onChange?: (e: { target: { value: string } }) => void
    onBlur?: () => void
  }) => {
    harness.inputs.push({
      id: props.id,
      value: props.value,
      onChange: props.onChange,
      onBlur: props.onBlur,
    })
    return <input id={props.id} value={props.value ?? ''} readOnly />
  },
}))

vi.mock('@/components/ui/checkbox', () => ({
  Checkbox: (props: {
    checked?: boolean
    onCheckedChange?: (checked: boolean) => void
  }) => {
    harness.checkboxes.push({
      checked: props.checked,
      onCheckedChange: props.onCheckedChange,
    })
    return (
      <input
        type='checkbox'
        checked={Boolean(props.checked)}
        readOnly
        data-slot='checkbox'
      />
    )
  },
}))

vi.mock('@/components/ui/select', () => ({
  Select: ({
    value,
    onValueChange,
    children,
  }: {
    value?: string
    onValueChange?: (value: string) => void
    children?: ReactNode
  }) => {
    harness.selects.push({ value, onValueChange })
    return <div data-slot='select'>{children}</div>
  },
  SelectTrigger: ({
    id,
    children,
  }: {
    id?: string
    children?: ReactNode
  }) => (
    <button type='button' id={id} data-slot='select-trigger'>
      {children}
    </button>
  ),
  SelectValue: () => <span data-slot='select-value' />,
  SelectContent: ({ children }: { children?: ReactNode }) => (
    <div>{children}</div>
  ),
  SelectItem: ({ value, children }: { value: string; children?: ReactNode }) => (
    <div data-value={value}>{children}</div>
  ),
}))

function SpyFunctionChild({
  comp,
  props,
}: {
  comp: (p: Record<string, unknown>) => ReactNode
  props: Record<string, unknown>
}) {
  const rendered = comp(props)
  collectDomHandlers(rendered)
  return <>{rendered}</>
}

vi.mock('@/components/ui/dialog', () => ({
  Dialog: ({
    open,
    children,
  }: {
    open?: boolean
    onOpenChange?: (open: boolean) => void
    children?: ReactNode
  }) => (open ? <div data-slot='dialog'>{children}</div> : null),
  DialogContent: ({ children }: { children?: ReactNode }) => {
    collectDomHandlers(children)
    if (
      children &&
      typeof children === 'object' &&
      'type' in children &&
      typeof (children as { type: unknown }).type === 'function'
    ) {
      const el = children as {
        type: (p: Record<string, unknown>) => ReactNode
        props: Record<string, unknown>
      }
      return (
        <div data-slot='dialog-content'>
          <SpyFunctionChild comp={el.type} props={el.props} />
        </div>
      )
    }
    return <div data-slot='dialog-content'>{children}</div>
  },
  DialogHeader: ({ children }: { children?: ReactNode }) => (
    <div>{children}</div>
  ),
  DialogFooter: ({ children }: { children?: ReactNode }) => (
    <div>{children}</div>
  ),
  DialogTitle: ({ children }: { children?: ReactNode }) => <h2>{children}</h2>,
  DialogDescription: ({
    id,
    children,
  }: {
    id?: string
    children?: ReactNode
  }) => <p id={id}>{children}</p>,
}))

function makePool(overrides: Partial<SchedulerPool>): SchedulerPool {
  return {
    id: 'pool-1',
    slug: 'pool-1',
    name: '高优池',
    description: '',
    enabled: true,
    exclusive_members: false,
    provider_scope: 'openai',
    plan_tags: [],
    pool_role: 'primary',
    sort_order: 0,
    fallback_pool_id: null,
    allow_cross_prompt_fallback: false,
    intra_tier_strategy: 'inherit',
    session_queue_max: 16,
    session_queue_timeout_ms: 60000,
    queue_wait_ms: 15000,
    queue_max: 50,
    machine_sticky_enabled: true,
    machine_ttl_seconds: 604800,
    session_sticky_enabled: true,
    session_ttl_seconds: 86400,
    session_busy_wait_ms: 0,
    session_overflow_policy: 'spill_immediately',
    system_prompt_mode: 'passthrough',
    system_prompt_preset: 'official_full',
    system_prompt_text: '',
    client_system_policy: 'prepend_pool',
    jev_profile: 'inherit_global',
    ...overrides,
  }
}

const LIVE_POLICY: PolicyPayload = {
  policy: {
    models: {
      'gpt-6.3-astra': {
        enabled: true,
        sort: 20,
        display_name: 'GPT-6.3 Astra',
        family: 'codex',
      },
      'gpt-7-nova': {
        enabled: true,
        sort: 5,
        display_name: 'GPT-7 Nova',
        family: 'codex',
      },
      'gpt-5.3-codex': {
        enabled: true,
        sort: 20,
        display_name: 'GPT-5.3 Codex',
      },
      'gpt-5.1-off': {
        enabled: false,
        sort: 1,
        display_name: 'Disabled GPT',
      },
      'gpt-image-2.6-flare': {
        enabled: true,
        sort: 2,
        display_name: 'Image Model',
        family: 'openai',
      },
      'claude-opus-5': {
        enabled: true,
        sort: 3,
        display_name: 'Claude Opus 5',
      },
      auto: {
        enabled: true,
        sort: 0,
      },
    },
  },
}

const ALICE: PanelUser = {
  id: 'u1',
  username: 'alice',
  role: 'user',
  enabled: true,
  concurrency: 0,
}

const BOB: PanelUser = {
  id: 'u2',
  username: 'bob',
  role: 'user',
  enabled: true,
  concurrency: 0,
}

const POOLS: SchedulerPool[] = [
  makePool({ id: 'pool-a', name: '高优池 A', pool_role: 'primary' }),
  makePool({ id: 'pool-b', name: '专享池 B', pool_role: 'dedicated' }),
  makePool({
    id: 'pool-claude',
    name: 'Claude 池',
    provider_scope: 'anthropic',
  }),
  makePool({
    id: 'pool-disabled',
    name: '停用池',
    enabled: false,
  }),
]

function resetHarness(enableHooks = true) {
  harness.hooks = enableHooks
    ? {
        values: [],
        cursor: 0,
        refs: [],
        refCursor: 0,
        effectDeps: [],
        effectCursor: 0,
      }
    : null
  harness.runEffects = false
  harness.pendingEffects = []
  harness.queryCalls = []
  harness.policyResponse = {
    data: undefined,
    isError: false,
    isLoading: false,
  }
  harness.usersData = { items: [] }
  harness.keysData = { keys: [] }
  harness.poolsData = []
  harness.buttons = []
  harness.rawButtons = []
  harness.inputs = []
  harness.checkboxes = []
  harness.selects = []
  harness.forms = []
  harness.mutations = []
  harness.toastError.mockReset()
  harness.toastSuccess.mockReset()
  harness.toastInfo.mockReset()
}

function renderWithClient(client: QueryClient, node: ReactNode): string {
  if (harness.hooks) {
    harness.hooks.cursor = 0
    harness.hooks.refCursor = 0
    harness.hooks.effectCursor = 0
  }
  harness.pendingEffects = []
  harness.queryCalls = []
  harness.buttons = []
  harness.rawButtons = []
  harness.inputs = []
  harness.checkboxes = []
  harness.selects = []
  harness.forms = []
  harness.mutations = []
  const html = renderToStaticMarkup(
    <QueryClientProvider client={client}>{node}</QueryClientProvider>
  )
  while (harness.pendingEffects.length > 0) {
    const fn = harness.pendingEffects.shift()
    fn?.()
  }
  return html
}

beforeEach(() => {
  vi.stubGlobal('localStorage', { getItem: () => '', setItem: () => {} })
})

afterEach(() => {
  harness.hooks = null
  harness.runEffects = false
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('model chip resolution helpers', () => {
  it('extracts enabled GPT/Codex models sorted by sort then ID, falls back when absent, and preserves assigned models', async () => {
    const {
      FALLBACK_CODEX_MODELS,
      extractCodexPolicyModels,
      resolveModelChips,
    } = await import('./user-access-dialog')

    expect(extractCodexPolicyModels(LIVE_POLICY)).toEqual([
      'gpt-7-nova',
      'gpt-5.3-codex',
      'gpt-6.3-astra',
    ])

    expect(resolveModelChips(undefined, [])).toEqual([...FALLBACK_CODEX_MODELS])

    expect(
      resolveModelChips(LIVE_POLICY, ['GPT-6.3-Astra', 'gpt-6*', 'gpt-5.1-off'])
    ).toEqual([
      'gpt-7-nova',
      'gpt-5.3-codex',
      'gpt-6.3-astra',
      'gpt-6*',
      'gpt-5.1-off',
    ])
  })
})

describe('UserAccessDialog', () => {
  it('renders live models from /api/panel/model-policy?platform=openai and falls back gracefully when unavailable', async () => {
    const { FALLBACK_CODEX_MODELS, UserAccessDialog } = await import(
      './user-access-dialog'
    )
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    // 1. Live policy loaded + already-assigned custom wildcard kept visible
    resetHarness(true)
    harness.policyResponse = {
      data: LIVE_POLICY,
      isError: false,
      isLoading: false,
    }
    const existingKey: ApiKeyItem = {
      id: 'key-1',
      user_id: ALICE.id,
      key_prefix: 'sk-alice',
      allowed_models: ['gpt-6.3-astra', 'gpt-6*'],
    }
    const liveHtml = renderWithClient(
      client,
      <UserAccessDialog
        open={true}
        onOpenChange={() => {}}
        user={ALICE}
        userKey={existingKey}
        pools={POOLS}
      />
    )

    expect(
      harness.queryCalls.some(
        (c) =>
          c.queryKey[0] === 'panel' &&
          c.queryKey[1] === 'model-policy' &&
          c.queryKey[2] === 'openai' &&
          c.enabled === true
      )
    ).toBe(true)

    const chipLabels = harness.rawButtons
      .filter((b) => typeof b.ariaPressed === 'boolean')
      .map((b) => b.label)
    expect(chipLabels).toEqual([
      'gpt-7-nova',
      'gpt-5.3-codex',
      'gpt-6.3-astra',
      'gpt-6*',
    ])
    expect(liveHtml).not.toContain('gpt-5.1-off')
    expect(liveHtml).not.toContain('claude-opus-5')
    expect(liveHtml).not.toContain('gpt-image-2.6-flare')
    expect(liveHtml).toContain(
      '普通用户无法自行修改密钥或模型。设置白名单后，该用户仅可看到并调用名单内的模型（调用名单外模型会被网关直接拦截），客户端下载也会自动采用分配的默认模型。'
    )

    // 2. Fallback preset list when policy API errors or has not returned yet
    resetHarness(true)
    harness.policyResponse = {
      data: undefined,
      isError: true,
      isLoading: false,
    }
    const fallbackHtml = renderWithClient(
      client,
      <UserAccessDialog
        open={true}
        onOpenChange={() => {}}
        user={ALICE}
        userKey={{
          id: 'key-1',
          user_id: ALICE.id,
          key_prefix: 'sk-alice',
          allowed_models: ['gpt-custom-preview'],
        }}
        pools={POOLS}
      />
    )
    const fallbackChips = harness.rawButtons
      .filter((b) => typeof b.ariaPressed === 'boolean')
      .map((b) => b.label)
    expect(fallbackChips).toEqual([
      ...FALLBACK_CODEX_MODELS,
      'gpt-custom-preview',
    ])
    expect(fallbackHtml).toContain('gpt-5.3-codex')
    expect(fallbackHtml).toContain('gpt-custom-preview')

    // 3. Disabled query when open is false
    resetHarness(true)
    renderWithClient(
      client,
      <UserAccessDialog
        open={false}
        onOpenChange={() => {}}
        user={ALICE}
        userKey={null}
        pools={POOLS}
      />
    )
    expect(
      harness.queryCalls.some(
        (c) =>
          c.queryKey[1] === 'model-policy' &&
          c.queryKey[2] === 'openai' &&
          c.enabled === false
      )
    ).toBe(true)
  })

  it('toggles model chips and submits PATCH /api/panel/api-keys/:id with full access payload', async () => {
    const apiSpy = vi
      .spyOn(apiModule, 'api')
      .mockResolvedValue({ ok: true } as never)
    const { UserAccessDialog } = await import('./user-access-dialog')
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    resetHarness(true)
    harness.policyResponse = {
      data: LIVE_POLICY,
      isError: false,
      isLoading: false,
    }
    const userKey: ApiKeyItem = {
      id: 'key-1',
      user_id: ALICE.id,
      key_prefix: 'sk-alice',
      allowed_models: ['gpt-6.3-astra'],
      pool_binding_mode: 'legacy_scope',
      allowed_pool_ids: [],
      default_pool_id: null,
      max_concurrency: 2,
      rpm: 60,
      tpm: 100000,
    }

    const renderDlg = () =>
      renderWithClient(
        client,
        <UserAccessDialog
          open={true}
          onOpenChange={() => {}}
          user={ALICE}
          userKey={userKey}
          pools={POOLS}
        />
      )

    renderDlg()
    // Toggle gpt-7-nova ON, toggle gpt-6.3-astra OFF
    harness.rawButtons.find((b) => b.label === 'gpt-7-nova')?.onClick?.()
    renderDlg()
    expect(
      harness.inputs.find((i) => i.id === 'user-allowed-models')?.value
    ).toBe('gpt-6.3-astra, gpt-7-nova')

    harness.rawButtons.find((b) => b.label === 'gpt-6.3-astra')?.onClick?.()
    renderDlg()
    expect(
      harness.inputs.find((i) => i.id === 'user-allowed-models')?.value
    ).toBe('gpt-7-nova')

    // Switch to strict_pool and select two eligible OpenAI pools + default pool-b
    harness.rawButtons
      .find((b) => b.label.includes('指定分组池'))
      ?.onClick?.()
    renderDlg()
    expect(harness.checkboxes).toHaveLength(2) // Only enabled OpenAI/mixed pools
    harness.checkboxes[0]?.onCheckedChange?.(true)
    renderDlg()
    harness.checkboxes[1]?.onCheckedChange?.(true)
    renderDlg()
    harness.selects[0]?.onValueChange?.('pool-b')

    // Update concurrency / rpm / tpm
    harness.inputs
      .find((i) => i.id === 'user-key-conc')
      ?.onChange?.({ target: { value: '4' } })
    harness.inputs
      .find((i) => i.id === 'user-key-rpm')
      ?.onChange?.({ target: { value: '120' } })
    harness.inputs
      .find((i) => i.id === 'user-key-tpm')
      ?.onChange?.({ target: { value: '500000' } })

    renderDlg()
    const saveBtn = harness.buttons.find((b) => b.label === '保存权限配置')
    expect(saveBtn).toBeDefined()
    await saveBtn?.onClick?.()

    expect(apiSpy).toHaveBeenCalledTimes(1)
    const [url, init] = apiSpy.mock.calls[0]
    expect(url).toBe('/api/panel/api-keys/key-1')
    expect(init?.method).toBe('PATCH')
    expect(JSON.parse(String(init?.body))).toEqual({
      user_id: 'u1',
      pool_binding_mode: 'strict_pool',
      default_pool_id: 'pool-b',
      allowed_pool_ids: ['pool-a', 'pool-b'],
      allowed_models: ['gpt-7-nova'],
      max_concurrency: 4,
      rpm: 120,
      tpm: 500000,
    })

    // Clearing models restores unrestricted state
    harness.buttons.find((b) => b.label === '清空（恢复不限）')?.onClick?.()
    const clearedHtml = renderDlg()
    expect(clearedHtml).toContain('当前：全部模型可用')
    expect(
      harness.inputs.find((i) => i.id === 'user-allowed-models')?.value
    ).toBe('')
  })

  it('sends POST /api/panel/api-keys with platform oauth defaults when userKey is null', async () => {
    const apiSpy = vi
      .spyOn(apiModule, 'api')
      .mockResolvedValue({ ok: true, key: 'sk-issued-xyz' } as never)
    const { UserAccessDialog } = await import('./user-access-dialog')
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    resetHarness(true)
    harness.policyResponse = {
      data: LIVE_POLICY,
      isError: false,
      isLoading: false,
    }

    const renderDlg = () =>
      renderWithClient(
        client,
        <UserAccessDialog
          open={true}
          onOpenChange={() => {}}
          user={ALICE}
          userKey={null}
          pools={POOLS}
        />
      )

    renderDlg()
    harness.rawButtons.find((b) => b.label === 'gpt-6.3-astra')?.onClick?.()
    renderDlg()
    harness.rawButtons.find((b) => b.label === 'gpt-5.3-codex')?.onClick?.()
    renderDlg()

    const issueBtn = harness.buttons.find((b) => b.label === '签发 Key 并保存')
    expect(issueBtn).toBeDefined()
    await issueBtn?.onClick?.()

    expect(apiSpy).toHaveBeenCalledTimes(1)
    const [url, init] = apiSpy.mock.calls[0]
    expect(url).toBe('/api/panel/api-keys')
    expect(init?.method).toBe('POST')
    expect(JSON.parse(String(init?.body))).toEqual({
      name: 'alice-key',
      category: 'oauth',
      permission_tier: 'platform',
      group_type: 'all',
      user_id: 'u1',
      pool_binding_mode: 'legacy_scope',
      default_pool_id: null,
      allowed_pool_ids: [],
      allowed_models: ['gpt-6.3-astra', 'gpt-5.3-codex'],
      max_concurrency: 0,
      rpm: 0,
      tpm: 0,
    })
  })

  it('cleanly resets all form fields when closed and reopened for a different user', async () => {
    const { UserAccessDialog } = await import('./user-access-dialog')
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    resetHarness(true)
    harness.runEffects = true
    harness.policyResponse = {
      data: LIVE_POLICY,
      isError: false,
      isLoading: false,
    }

    const aliceKey: ApiKeyItem = {
      id: 'key-alice',
      user_id: ALICE.id,
      key_prefix: 'sk-alice',
      allowed_models: ['gpt-6.3-astra'],
      pool_binding_mode: 'strict_pool',
      allowed_pool_ids: ['pool-a'],
      default_pool_id: 'pool-a',
      max_concurrency: 5,
      rpm: 90,
      tpm: 200000,
    }

    // Open for Alice and make unsaved edits
    renderWithClient(
      client,
      <UserAccessDialog
        open={true}
        onOpenChange={() => {}}
        user={ALICE}
        userKey={aliceKey}
        pools={POOLS}
      />
    )
    harness.inputs
      .find((i) => i.id === 'user-allowed-models')
      ?.onChange?.({ target: { value: 'gpt-6.3-astra, gpt-7-nova' } })
    harness.inputs
      .find((i) => i.id === 'user-key-conc')
      ?.onChange?.({ target: { value: '9' } })
    renderWithClient(
      client,
      <UserAccessDialog
        open={true}
        onOpenChange={() => {}}
        user={ALICE}
        userKey={aliceKey}
        pools={POOLS}
      />
    )
    expect(
      harness.inputs.find((i) => i.id === 'user-allowed-models')?.value
    ).toBe('gpt-6.3-astra, gpt-7-nova')

    // Close dialog
    renderWithClient(
      client,
      <UserAccessDialog
        open={false}
        onOpenChange={() => {}}
        user={ALICE}
        userKey={aliceKey}
        pools={POOLS}
      />
    )

    // Reopen for Bob (no key yet) -> first render triggers effect to hydrate Bob's state, next render reflects reset
    renderWithClient(
      client,
      <UserAccessDialog
        open={true}
        onOpenChange={() => {}}
        user={BOB}
        userKey={null}
        pools={POOLS}
      />
    )
    const bobHtml = renderWithClient(
      client,
      <UserAccessDialog
        open={true}
        onOpenChange={() => {}}
        user={BOB}
        userKey={null}
        pools={POOLS}
      />
    )

    expect(bobHtml).toContain('bob')
    expect(bobHtml).toContain('当前：全部模型可用')
    expect(
      harness.inputs.find((i) => i.id === 'user-allowed-models')?.value
    ).toBe('')
    expect(harness.inputs.find((i) => i.id === 'user-key-conc')?.value).toBe(
      '0'
    )
    expect(harness.inputs.find((i) => i.id === 'user-key-rpm')?.value).toBe('0')
    expect(harness.inputs.find((i) => i.id === 'user-key-tpm')?.value).toBe('0')
  })
})

describe('CreateUserDialog & UsersPage model assignment', () => {
  it('lets admin pick live allowed models and pool binding, validates empty strict_pool, and sends fields in POST /api/panel/users', async () => {
    const apiSpy = vi
      .spyOn(apiModule, 'api')
      .mockResolvedValue({ ok: true } as never)
    const { CreateUserDialog } = await import('./index')
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    resetHarness(true)
    harness.policyResponse = {
      data: LIVE_POLICY,
      isError: false,
      isLoading: false,
    }

    const renderCreate = () =>
      renderWithClient(
        client,
        <CreateUserDialog
          open={true}
          onOpenChange={() => {}}
          onDone={async () => {}}
          pools={POOLS}
        />
      )

    const initialHtml = renderCreate()
    expect(initialHtml).toContain('允许使用的模型')
    expect(initialHtml).toContain('可用分组池')
    expect(initialHtml).toContain('gpt-7-nova')
    expect(initialHtml).toContain('gpt-6.3-astra')
    expect(initialHtml).not.toContain('gpt-5.1-off')

    // Fill required user fields: username, password, confirm
    const usernameInput = harness.inputs.find((i) => i.id?.endsWith('-u'))
    const pwInput = harness.inputs.find((i) => i.id?.endsWith('-pn'))
    const confirmInput = harness.inputs.find((i) => i.id?.endsWith('-pc'))
    usernameInput?.onChange?.({ target: { value: 'carol' } })
    pwInput?.onChange?.({ target: { value: 'password123' } })
    confirmInput?.onChange?.({ target: { value: 'password123' } })

    // Pick live model chips
    harness.rawButtons.find((b) => b.label === 'gpt-7-nova')?.onClick?.()
    renderCreate()
    harness.rawButtons.find((b) => b.label === 'gpt-6.3-astra')?.onClick?.()
    renderCreate()

    // Select strict_pool without picking any pool -> must show validation error and block submit
    harness.rawButtons
      .find((b) => b.label.includes('指定分组池'))
      ?.onClick?.()
    renderCreate()
    harness.forms[0]?.onSubmit?.({ preventDefault: vi.fn() })
    const errHtml = renderCreate()
    expect(errHtml).toContain('选择「指定分组池」时至少勾选一个分组池')
    expect(apiSpy).not.toHaveBeenCalled()

    // Check both eligible OpenAI pools and pick pool-b as default
    expect(harness.checkboxes).toHaveLength(2)
    harness.checkboxes[0]?.onCheckedChange?.(true)
    renderCreate()
    harness.checkboxes[1]?.onCheckedChange?.(true)
    renderCreate()
    // Selects: [0] is RoleFields role select, [1] is default pool select
    harness.selects[1]?.onValueChange?.('pool-b')
    renderCreate()

    harness.forms[0]?.onSubmit?.({ preventDefault: vi.fn() })
    expect(apiSpy).toHaveBeenCalledTimes(1)
    const [url, init] = apiSpy.mock.calls[0]
    expect(url).toBe('/api/panel/users')
    expect(init?.method).toBe('POST')
    expect(JSON.parse(String(init?.body))).toEqual({
      username: 'carol',
      password: 'password123',
      role: 'user',
      enabled: true,
      vm_create_quota: 0,
      concurrency: CONCURRENCY_DEFAULT,
      allowed_models: ['gpt-7-nova', 'gpt-6.3-astra'],
      pool_binding_mode: 'strict_pool',
      allowed_pool_ids: ['pool-a', 'pool-b'],
      default_pool_id: 'pool-b',
    })
  })

  it('sends legacy_scope and selected allowed_models in POST /api/panel/users when using default pool scope', async () => {
    const apiSpy = vi
      .spyOn(apiModule, 'api')
      .mockResolvedValue({ ok: true } as never)
    const { CreateUserDialog } = await import('./index')
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    resetHarness(true)
    harness.policyResponse = {
      data: LIVE_POLICY,
      isError: false,
      isLoading: false,
    }

    const renderCreate = () =>
      renderWithClient(
        client,
        <CreateUserDialog
          open={true}
          onOpenChange={() => {}}
          onDone={async () => {}}
          pools={POOLS}
        />
      )

    renderCreate()
    harness.inputs
      .find((i) => i.id?.endsWith('-u'))
      ?.onChange?.({ target: { value: 'dave' } })
    harness.inputs
      .find((i) => i.id?.endsWith('-pn'))
      ?.onChange?.({ target: { value: 'password123' } })
    harness.inputs
      .find((i) => i.id?.endsWith('-pc'))
      ?.onChange?.({ target: { value: 'password123' } })
    harness.rawButtons.find((b) => b.label === 'gpt-5.3-codex')?.onClick?.()
    renderCreate()

    harness.forms[0]?.onSubmit?.({ preventDefault: vi.fn() })
    expect(apiSpy).toHaveBeenCalledTimes(1)
    const [url, init] = apiSpy.mock.calls[0]
    expect(url).toBe('/api/panel/users')
    expect(init?.method).toBe('POST')
    expect(JSON.parse(String(init?.body))).toEqual({
      username: 'dave',
      password: 'password123',
      role: 'user',
      enabled: true,
      vm_create_quota: 0,
      concurrency: CONCURRENCY_DEFAULT,
      allowed_models: ['gpt-5.3-codex'],
      pool_binding_mode: 'legacy_scope',
      allowed_pool_ids: [],
      default_pool_id: null,
    })
  })

  it('hides model/pool assignment and omits key fields when creating an admin user', async () => {
    const apiSpy = vi
      .spyOn(apiModule, 'api')
      .mockResolvedValue({ ok: true } as never)
    const { CreateUserDialog } = await import('./index')
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    resetHarness(true)
    harness.policyResponse = {
      data: LIVE_POLICY,
      isError: false,
      isLoading: false,
    }

    const renderCreate = () =>
      renderWithClient(
        client,
        <CreateUserDialog
          open={true}
          onOpenChange={() => {}}
          onDone={async () => {}}
          pools={POOLS}
        />
      )

    renderCreate()
    harness.inputs
      .find((i) => i.id?.endsWith('-u'))
      ?.onChange?.({ target: { value: 'opsadmin' } })
    harness.inputs
      .find((i) => i.id?.endsWith('-pn'))
      ?.onChange?.({ target: { value: 'password123' } })
    harness.inputs
      .find((i) => i.id?.endsWith('-pc'))
      ?.onChange?.({ target: { value: 'password123' } })
    // Switch role to admin
    harness.selects[0]?.onValueChange?.('admin')

    const adminHtml = renderCreate()
    expect(adminHtml).not.toContain('允许使用的模型')
    expect(adminHtml).not.toContain('可用分组池')

    harness.forms[0]?.onSubmit?.({ preventDefault: vi.fn() })
    expect(apiSpy).toHaveBeenCalledTimes(1)
    const [, init] = apiSpy.mock.calls[0]
    expect(JSON.parse(String(init?.body))).toEqual({
      username: 'opsadmin',
      password: 'password123',
      role: 'admin',
      enabled: true,
      vm_create_quota: 0,
      concurrency: CONCURRENCY_DEFAULT,
    })
  })

  it('shows full allowed models tooltip on the Users table cell when >3 models are assigned', async () => {
    const { UsersPage } = await import('./index')
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })

    resetHarness(false)
    harness.usersData = { items: [ALICE] }
    harness.keysData = {
      keys: [
        {
          id: 'key-alice',
          user_id: ALICE.id,
          status: 'active',
          allowed_models: [
            'gpt-6.3-astra',
            'gpt-6.2-sol',
            'gpt-6.1-sol',
            'gpt-5.3-codex',
          ],
        },
      ],
    }
    harness.poolsData = POOLS

    const html = renderWithClient(client, <UsersPage />)
    expect(html).toContain(
      'title="gpt-6.3-astra, gpt-6.2-sol, gpt-6.1-sol, gpt-5.3-codex"'
    )
    expect(html).toContain('+1')
  })
})
