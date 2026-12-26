import { useCallback, useId, useMemo, useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { getRouteApi } from '@tanstack/react-router'
import { VIEW_TITLES } from '@/config/nav'
import type { PanelRole } from '@/types/panel-auth'
import type { ApiKeyItem } from '@/types/panel-keys'
import type { SchedulerPool } from '@/types/panel-pools'
import type { PanelUser } from '@/types/panel-users'
import {
  Copy,
  KeyRound,
  Layers,
  Pencil,
  Plus,
  ShieldOff,
  SlidersHorizontal,
  Sparkles,
  Trash2,
} from 'lucide-react'
import { toast } from 'sonner'
import { useAuthStore } from '@/stores/auth-store'
import { api, resetUserTwoFactorRequest } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { fmtAgo } from '@/lib/format'
import { consumeSubmitEnter } from '@/lib/submit-enter'
import { cn } from '@/lib/utils'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from '@/components/ui/tooltip'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { PageHeader } from '@/components/page-header'
import { TableSkeleton } from '@/components/page-skeletons'
import { PasswordInput } from '@/components/password-input'
import { QueryGate } from '@/components/query-gate'
import { parseModelList } from '@/features/keys/key-payload'
import { apiKeysQueryOptions } from '@/features/keys/queries'
import { modelPolicyQueryOptions } from '@/features/models/queries'
import { POOL_ROLE_LABELS } from '@/features/pools/pool-rules'
import { schedulerPoolsQueryOptions } from '@/features/pools/queries'
import { usersQueryOptions } from '@/features/users/queries'
import {
  eligibleOpenAiPools,
  extractModelDisplayNames,
  resolveModelChips,
  UserAccessDialog,
} from '@/features/users/user-access-dialog'
import { roleLabel, selectableRoles } from '@/features/users/role-options'
import {
  CONCURRENCY_DEFAULT,
  CONCURRENCY_MAX,
  CONCURRENCY_MIN,
  concurrencyLabel,
  parseConcurrency,
} from '@/features/users/user-concurrency'
import { UserVmDirectory } from '@/features/users/user-vm-directory'
import { userVmPageOf, type UsersSearch } from '@/features/users/user-vm-search'

// Mirrors assert_password() in vm2-panel/src/handlers/users.rs.
const PASSWORD_MIN = 8
const PASSWORD_MAX = 128
const USERNAME_PATTERN_SRC = '[A-Za-z][A-Za-z0-9._\\-]{1,31}'
const USERNAME_PATTERN = new RegExp(`^${USERNAME_PATTERN_SRC}$`, 'v')

function parseQuota(raw: string): number | null {
  const trimmed = raw.trim()
  if (!/^\d+$/.test(trimmed)) return null
  const n = Number(trimmed)
  return Number.isSafeInteger(n) && n >= 0 && n <= 100 ? n : null
}

function userErrText(raw: string): string {
  const v = raw.trim()
  if (!v) return '请输入用户名'
  return USERNAME_PATTERN.test(v)
    ? ''
    : '用户名需为 2–32 位，字母开头，仅字母数字 . _ -'
}

function pwErrText(pass: string): string {
  if (!pass) return '请输入密码'
  if (pass.length < PASSWORD_MIN) return `密码至少 ${PASSWORD_MIN} 位`
  return pass.length > PASSWORD_MAX ? `密码最多 ${PASSWORD_MAX} 位` : ''
}

function confirmErrText(pass: string, confirm: string): string {
  if (!confirm) return '请再次输入密码'
  return pass === confirm ? '' : '两次输入的密码不一致'
}

function firstPwBadId(uid: string, pass: string, confirm: string): string {
  return pwErrText(pass)
    ? `${uid}-pn`
    : confirmErrText(pass, confirm)
      ? `${uid}-pc`
      : ''
}

const route = getRouteApi('/_authenticated/users')

type VmSearchPatch = { page?: number; size?: number; q?: string }

/** Route binding: keeps the tab, page, size and search in the URL. */
export function UsersRoutePage() {
  const navigate = route.useNavigate()
  const search = route.useSearch()
  const onVmSearch = useCallback(
    (next: VmSearchPatch) =>
      void navigate({
        search: (prev) => ({
          ...prev,
          ...next,
          view: 'vms' as const,
          q: next.q === undefined ? prev.q : next.q || undefined,
        }),
      }),
    [navigate]
  )
  const onViewChange = useCallback(
    (next: string) =>
      void navigate({ search: next === 'vms' ? { view: 'vms' } : {} }),
    [navigate]
  )
  return (
    <UsersPage
      search={search}
      onVmSearch={onVmSearch}
      onViewChange={onViewChange}
    />
  )
}

export function UsersPage({
  search = {},
  onVmSearch = () => {},
  onViewChange = () => {},
}: {
  search?: UsersSearch
  onVmSearch?: (next: VmSearchPatch) => void
  onViewChange?: (next: string) => void
} = {}) {
  const qc = useQueryClient()
  const view = search.view === 'vms' ? 'vms' : 'users'
  const vmPage = userVmPageOf(search)
  const me = useAuthStore((s) => s.me)
  const q = useQuery(usersQueryOptions())
  const keysQ = useQuery(apiKeysQueryOptions())
  const poolsQ = useQuery(schedulerPoolsQueryOptions())
  const items = q.data?.items || []
  const pools = useMemo(
    () => (Array.isArray(poolsQ.data) ? poolsQ.data : []),
    [poolsQ.data]
  )
  const poolNameById = useMemo(
    () => new Map(pools.map((p) => [p.id, p.name])),
    [pools]
  )
  const keyByUserId = useMemo(() => {
    const map = new Map<string, ApiKeyItem>()
    const keyList = Array.isArray(keysQ.data?.keys) ? keysQ.data.keys : []
    for (const k of keyList) {
      if (!k.user_id) continue
      const prev = map.get(k.user_id)
      if (!prev || (prev.status !== 'active' && k.status === 'active')) {
        map.set(k.user_id, k)
      }
    }
    return map
  }, [keysQ.data])
  const [createOpen, setCreateOpen] = useState(false)
  const [edit, setEdit] = useState<PanelUser | null>(null)
  const [accessTarget, setAccessTarget] = useState<PanelUser | null>(null)
  const [copyingKeyFor, setCopyingKeyFor] = useState<string | null>(null)
  const [pwTarget, setPwTarget] = useState<PanelUser | null>(null)
  const [del, setDel] = useState<PanelUser | null>(null)
  const [delInput, setDelInput] = useState('')
  const delInputId = useId()
  const [twoFaReset, setTwoFaReset] = useState<PanelUser | null>(null)
  const moreTriggerRefs = useRef<Record<string, HTMLButtonElement | null>>({})
  const confirmReturnFocusRef = useRef<HTMLElement | null>(null)
  const refresh = () =>
    Promise.all([
      qc.invalidateQueries({ queryKey: usersQueryOptions().queryKey }),
      qc.invalidateQueries({ queryKey: apiKeysQueryOptions().queryKey }),
    ])

  async function handleCopyUserKey(user: PanelUser, keyItem: ApiKeyItem | null) {
    if (!keyItem) {
      setAccessTarget(user)
      toast.info('该用户尚未签发密钥，请在弹窗中配置权限后自动生成')
      return
    }
    setCopyingKeyFor(user.id)
    try {
      const res = await api<{ key?: string; data?: { key?: string } }>(
        `/api/panel/api-keys/${encodeURIComponent(keyItem.id)}/reveal`,
        { method: 'POST', body: JSON.stringify({}) }
      )
      const plain = res.key || res.data?.key || ''
      if (!plain) throw new Error('未能获取明文密钥，请在权限弹窗中轮换新 Key')
      const ok = await copyText(plain)
      if (ok) toast.success(`已复制 ${user.username} 的 API Key`)
      else toast.error('复制失败，请手动复制')
    } catch (error) {
      toast.error(error instanceof Error ? error.message : '读取密钥失败')
    } finally {
      setCopyingKeyFor(null)
    }
  }

  const resetTwoFa = useMutation({
    mutationFn: (id: string) => resetUserTwoFactorRequest(id),
    onSuccess: async () => {
      toast.success('两步验证已重置')
      setTwoFaReset(null)
      await refresh()
    },
    onError: (error: Error) => toast.error(error.message),
  })

  const deleteUser = useMutation({
    mutationFn: (id: string) =>
      api(`/api/panel/users/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      }),
    onSuccess: async () => {
      toast.success('已删除')
      setDel(null)
      setDelInput('')
      await refresh()
    },
    onError: (error: Error) => toast.error(error.message),
  })

  return (
    <PageHeader
      title={VIEW_TITLES.users}
      extra={
        <Button onClick={() => setCreateOpen(true)}>
          <Plus aria-hidden='true' />
          新建用户
        </Button>
      }
    >
      <Tabs value={view} onValueChange={onViewChange} className='space-y-4'>
        <TabsList>
          <TabsTrigger value='users'>用户</TabsTrigger>
          <TabsTrigger value='vms'>用户与虚拟机</TabsTrigger>
        </TabsList>
        <TabsContent value='vms'>
          <UserVmDirectory
            page={vmPage.page}
            size={vmPage.size}
            q={vmPage.q}
            onChange={onVmSearch}
          />
        </TabsContent>
        <TabsContent value='users'>
          <QueryGate
            loading={q.isLoading}
            error={q.error}
            onRetry={() => void q.refetch()}
            skeleton={<TableSkeleton rows={8} columns={8} />}
          >
            <div className='rounded-md border'>
              <Table aria-label='用户列表' className='m-cards'>
                <TableHeader>
                  <TableRow>
                    <TableHead>用户名</TableHead>
                    <TableHead>角色</TableHead>
                    <TableHead>状态</TableHead>
                    <TableHead>绑定分组池</TableHead>
                    <TableHead>允许模型</TableHead>
                    <TableHead>用户并发上限</TableHead>
                    <TableHead>最近登录</TableHead>
                    <TableHead className='text-end'>操作</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {items.length === 0 ? (
                    <TableRow>
                      <TableCell
                        colSpan={8}
                        className='h-24 text-center text-muted-foreground'
                      >
                        暂无用户
                      </TableCell>
                    </TableRow>
                  ) : null}
                  {items.map((u) => {
                    const isSelf = u.username === me?.user
                    const uKey = keyByUserId.get(u.id) ?? null
                    const strictPoolIds =
                      uKey?.pool_binding_mode === 'strict_pool'
                        ? uKey.allowed_pool_ids || []
                        : []
                    const allowedModels = uKey?.allowed_models || []
                    return (
                      <TableRow key={u.id}>
                        <TableCell data-m='head' className='font-medium'>
                          {u.username}
                          {isSelf ? (
                            <span className='ms-2 text-xs text-muted-foreground'>
                              (当前)
                            </span>
                          ) : null}
                        </TableCell>
                        <TableCell data-m='end'>
                          <Badge
                            variant={
                              u.role === 'admin' ? 'default' : 'secondary'
                            }
                          >
                            {roleLabel(u.role)}
                          </Badge>
                        </TableCell>
                        <TableCell data-label='状态'>
                          {u.enabled === false ? (
                            <Badge variant='outline'>已停用</Badge>
                          ) : (
                            <Badge variant='secondary'>启用</Badge>
                          )}
                        </TableCell>
                        <TableCell data-label='绑定分组池'>
                          {strictPoolIds.length > 0 ? (
                            <div className='flex flex-wrap gap-1'>
                              {strictPoolIds.map((pid) => (
                                <Badge
                                  key={pid}
                                  variant='outline'
                                  className='text-[11px] font-normal'
                                >
                                  {poolNameById.get(pid) || pid}
                                </Badge>
                              ))}
                            </div>
                          ) : (
                            <span className='text-xs text-muted-foreground'>
                              全部可用账号
                            </span>
                          )}
                        </TableCell>
                        <TableCell
                          data-label='允许模型'
                          title={
                            allowedModels.length > 0
                              ? allowedModels.join(', ')
                              : undefined
                          }
                        >
                          {allowedModels.length > 0 ? (
                            <div className='flex flex-wrap gap-1'>
                              {allowedModels.slice(0, 3).map((m) => (
                                <Badge
                                  key={m}
                                  variant='secondary'
                                  className='font-mono text-[10px] font-normal'
                                >
                                  {m}
                                </Badge>
                              ))}
                              {allowedModels.length > 3 ? (
                                <Badge
                                  variant='outline'
                                  className='text-[10px] font-normal'
                                >
                                  +{allowedModels.length - 3}
                                </Badge>
                              ) : null}
                            </div>
                          ) : (
                            <span className='text-xs text-muted-foreground'>
                              全部模型
                            </span>
                          )}
                        </TableCell>
                        <TableCell
                          data-label='并发上限'
                          className='tabular-nums'
                        >
                          {concurrencyLabel(u)}
                        </TableCell>
                        <TableCell
                          data-label='最近登录'
                          className='text-muted-foreground'
                          title={u.last_login_at || ''}
                        >
                          {fmtAgo(u.last_login_at) || '从未'}
                        </TableCell>
                        <TableCell
                          data-m='full'
                          className='text-end whitespace-nowrap'
                        >
                          <div className='inline-flex items-center justify-end gap-1'>
                            <Button
                              size='sm'
                              variant='outline'
                              aria-label={`配置 ${u.username} 分组池与模型权限`}
                              onClick={() => setAccessTarget(u)}
                            >
                              <SlidersHorizontal
                                className='size-3.5'
                                aria-hidden='true'
                              />
                              池与模型
                            </Button>
                            <Button
                              size='sm'
                              variant='ghost'
                              loading={copyingKeyFor === u.id}
                              aria-label={`复制 ${u.username} 的 API Key`}
                              onClick={() => void handleCopyUserKey(u, uKey)}
                            >
                              <Copy className='size-3.5' aria-hidden='true' />
                              {uKey ? '复制 Key' : '签发 Key'}
                            </Button>
                            <Button
                              size='sm'
                              variant='ghost'
                              aria-label={`编辑用户 ${u.username}`}
                              onClick={() => setEdit(u)}
                            >
                              <Pencil aria-hidden='true' />
                              编辑
                            </Button>
                            <Button
                              size='sm'
                              variant='ghost'
                              aria-label={`修改 ${u.username} 密码`}
                              onClick={() => setPwTarget(u)}
                            >
                              <KeyRound aria-hidden='true' />
                              改密码
                            </Button>
                            <DropdownMenu>
                              <Tooltip>
                                <TooltipTrigger asChild>
                                  <DropdownMenuTrigger asChild>
                                    <Button
                                      ref={(el) => {
                                        moreTriggerRefs.current[u.id] = el
                                      }}
                                      size='icon'
                                      variant='ghost'
                                      className='size-8'
                                      aria-label={`更多操作 ${u.username}`}
                                    >
                                      <svg
                                        viewBox='0 0 24 24'
                                        fill='none'
                                        stroke='currentColor'
                                        strokeWidth={2}
                                        strokeLinecap='round'
                                        strokeLinejoin='round'
                                        className='size-4'
                                        aria-hidden='true'
                                      >
                                        <path d='M5 12h.01M12 12h.01M19 12h.01' />
                                      </svg>
                                    </Button>
                                  </DropdownMenuTrigger>
                                </TooltipTrigger>
                                <TooltipContent>更多操作</TooltipContent>
                              </Tooltip>
                              <DropdownMenuContent align='end'>
                                <DropdownMenuItem
                                  variant='destructive'
                                  aria-label={`重置 ${u.username} 两步验证`}
                                  disabled={!u.two_factor}
                                  onSelect={() => {
                                    confirmReturnFocusRef.current =
                                      moreTriggerRefs.current[u.id] ?? null
                                    setTwoFaReset(u)
                                  }}
                                >
                                  <ShieldOff aria-hidden='true' />
                                  {u.two_factor
                                    ? '重置 2FA'
                                    : '重置 2FA（未开启）'}
                                </DropdownMenuItem>
                                <DropdownMenuItem
                                  variant='destructive'
                                  aria-label={`删除用户 ${u.username}`}
                                  disabled={isSelf}
                                  onSelect={() => {
                                    confirmReturnFocusRef.current =
                                      moreTriggerRefs.current[u.id] ?? null
                                    setDel(u)
                                    setDelInput('')
                                  }}
                                >
                                  <Trash2 aria-hidden='true' />
                                  {isSelf ? '删除用户（当前账号）' : '删除用户'}
                                </DropdownMenuItem>
                              </DropdownMenuContent>
                            </DropdownMenu>
                          </div>
                        </TableCell>
                      </TableRow>
                    )
                  })}
                </TableBody>
              </Table>
            </div>
          </QueryGate>
        </TabsContent>
      </Tabs>

      <CreateUserDialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        onDone={refresh}
        pools={pools}
      />
      {accessTarget ? (
        <UserAccessDialog
          key={accessTarget.id}
          open={true}
          onOpenChange={(open) => {
            if (!open) setAccessTarget(null)
          }}
          user={accessTarget}
          userKey={keyByUserId.get(accessTarget.id) ?? null}
          pools={pools}
        />
      ) : null}
      <EditUserDialog
        user={edit}
        isSelf={!!edit && edit.username === me?.user}
        onClose={() => setEdit(null)}
        onDone={refresh}
      />
      <PasswordDialog
        user={pwTarget}
        isSelf={!!pwTarget && pwTarget.username === me?.user}
        onClose={() => setPwTarget(null)}
        onDone={refresh}
      />
      <ConfirmDialog
        open={!!twoFaReset}
        onOpenChange={(open) => {
          if (!open && !resetTwoFa.isPending) setTwoFaReset(null)
        }}
        returnFocusRef={confirmReturnFocusRef}
        title={twoFaReset ? `重置 ${twoFaReset.username} 的两步验证` : ''}
        desc={
          twoFaReset
            ? '清掉该账号的验证器密钥和全部恢复码，下次登录只要密码；该账号的现有会话会被登出。用于用户同时丢失手机和恢复码的情况。'
            : ''
        }
        confirmText='重置 2FA'
        cancelBtnText='取消'
        destructive
        isLoading={resetTwoFa.isPending}
        handleConfirm={() => {
          if (twoFaReset && !resetTwoFa.isPending) {
            resetTwoFa.mutate(twoFaReset.id)
          }
        }}
      />
      <ConfirmDialog
        open={!!del}
        onOpenChange={(open) => {
          if (!open && !deleteUser.isPending) {
            setDel(null)
            setDelInput('')
          }
        }}
        returnFocusRef={confirmReturnFocusRef}
        title={del ? `删除用户 ${del.username}` : ''}
        desc={
          del
            ? `将删除用户「${del.username}」(${del.id})，删除后其所有会话立即失效。不能删除最后一个管理员或自己。`
            : ''
        }
        confirmText='删除用户'
        cancelBtnText='取消'
        destructive
        disabled={!del || delInput.trim() !== del.id}
        isLoading={deleteUser.isPending}
        handleConfirm={() => {
          if (del && !deleteUser.isPending && delInput.trim() === del.id) {
            deleteUser.mutate(del.id)
          }
        }}
      >
        {del ? (
          <div className='space-y-1.5'>
            <Label
              htmlFor={delInputId}
              className='text-xs text-muted-foreground'
            >
              输入用户 ID{' '}
              <code className='font-mono text-foreground'>{del.id}</code>{' '}
              确认删除
            </Label>
            <Input
              id={delInputId}
              autoComplete='off'
              spellCheck={false}
              placeholder={del.id}
              aria-label='确认 ID'
              value={delInput}
              onChange={(e) => setDelInput(e.target.value)}
              onKeyDown={(event) => {
                if (
                  delInput.trim() === del.id &&
                  !deleteUser.isPending &&
                  consumeSubmitEnter(event)
                ) {
                  deleteUser.mutate(del.id)
                }
              }}
            />
          </div>
        ) : null}
      </ConfirmDialog>
    </PageHeader>
  )
}

export function CreateUserDialog({
  open,
  onOpenChange,
  onDone,
  pools = [],
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onDone: () => Promise<unknown>
  pools?: readonly SchedulerPool[]
}) {
  const openIdRef = useRef(0)
  const openRef = useRef(open)
  const wasOpenRef = useRef(false)
  if (open && !wasOpenRef.current) {
    openIdRef.current += 1
  }
  wasOpenRef.current = open
  openRef.current = open

  const create = useMutation({
    mutationFn: ({ body }: { body: Record<string, unknown>; openId: number }) =>
      api('/api/panel/users', {
        method: 'POST',
        body: JSON.stringify(body),
      }),
    onSuccess: async (_data, vars) => {
      toast.success('已创建')
      if (openRef.current && openIdRef.current === vars.openId) {
        onOpenChange(false)
      }
      await onDone()
    },
    onError: (error: Error) => toast.error(error.message),
  })

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className='max-h-[88vh] overflow-y-auto sm:max-w-xl'>
        {open ? (
          <CreateUserForm
            pending={create.isPending}
            pools={pools}
            onSubmit={(body) =>
              create.mutate({ body, openId: openIdRef.current })
            }
            onClose={() => onOpenChange(false)}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  )
}

function CreateUserForm({
  pending,
  pools,
  onSubmit,
  onClose,
}: {
  pending: boolean
  pools: readonly SchedulerPool[]
  onSubmit: (body: Record<string, unknown>) => void
  onClose: () => void
}) {
  const uid = useId()
  const descId = `${uid}-d`
  const usernameId = `${uid}-u`
  const userErrId = `${uid}-ue`
  const modelsId = `${uid}-models`
  const poolErrId = `${uid}-pe`
  const defaultPoolSelectId = `${uid}-default-pool`
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [confirm, setConfirm] = useState('')
  const [uBlurred, setUBlurred] = useState(false)
  const [qBlurred, setQBlurred] = useState(false)
  const [submitted, setSubmitted] = useState(false)
  const [role, setRole] = useState<PanelRole>('user')
  const [quota, setQuota] = useState('0')
  const [concurrency, setConcurrency] = useState(String(CONCURRENCY_DEFAULT))
  const [enabled, setEnabled] = useState(true)
  const [modelsText, setModelsText] = useState('')
  const [poolScopeMode, setPoolScopeMode] = useState<'all' | 'strict_pool'>(
    'all'
  )
  const [selectedPoolIds, setSelectedPoolIds] = useState<string[]>([])
  const [defaultPoolId, setDefaultPoolId] = useState('')

  const policyQ = useQuery({
    ...modelPolicyQueryOptions('openai'),
    enabled: role !== 'admin',
  })

  const parsedModels = useMemo(() => parseModelList(modelsText), [modelsText])
  const modelChips = useMemo(
    () =>
      resolveModelChips(policyQ.isError ? undefined : policyQ.data, parsedModels),
    [policyQ.isError, policyQ.data, parsedModels]
  )
  const displayNameById = useMemo(
    () => extractModelDisplayNames(policyQ.isError ? undefined : policyQ.data),
    [policyQ.isError, policyQ.data]
  )
  const eligiblePools = useMemo(() => eligibleOpenAiPools(pools), [pools])

  const userErr = uBlurred || submitted ? userErrText(username) : ''
  const quotaValue = parseQuota(quota)
  const quotaInvalid = (qBlurred || submitted) && quotaValue == null
  const concurrencyValue = parseConcurrency(concurrency)
  const strictPoolMissing =
    role !== 'admin' &&
    poolScopeMode === 'strict_pool' &&
    selectedPoolIds.length === 0
  const poolErr =
    submitted && strictPoolMissing
      ? '选择「指定分组池」时至少勾选一个分组池'
      : ''

  function toggleModelChip(model: string) {
    const exists = parsedModels.some(
      (m) => m.toLowerCase() === model.toLowerCase()
    )
    const next = exists
      ? parsedModels.filter((m) => m.toLowerCase() !== model.toLowerCase())
      : [...parsedModels, model]
    setModelsText(next.join(', '))
  }

  function togglePool(id: string) {
    setSelectedPoolIds((prev) => {
      const next = prev.includes(id)
        ? prev.filter((x) => x !== id)
        : [...prev, id]
      if (!next.includes(defaultPoolId)) {
        setDefaultPoolId(next[0] ?? '')
      }
      return next
    })
  }

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault()
    if (pending) return
    setSubmitted(true)
    const badId = userErrText(username)
      ? usernameId
      : firstPwBadId(uid, password, confirm) ||
        (quotaValue == null
          ? 'user-quota'
          : concurrencyValue == null
            ? 'user-concurrency'
            : '')
    if (badId) {
      if (typeof document !== 'undefined') {
        document.getElementById(badId)?.focus()
      }
      return
    }
    if (strictPoolMissing) {
      return
    }
    const body: Record<string, unknown> = {
      username: username.trim(),
      password,
      role,
      enabled,
      vm_create_quota: quotaValue,
      concurrency: concurrencyValue,
    }
    if (role !== 'admin') {
      const effDefault =
        poolScopeMode === 'strict_pool'
          ? selectedPoolIds.includes(defaultPoolId)
            ? defaultPoolId
            : (selectedPoolIds[0] ?? null)
          : null
      body.allowed_models = parsedModels
      body.pool_binding_mode =
        poolScopeMode === 'strict_pool' ? 'strict_pool' : 'legacy_scope'
      body.allowed_pool_ids =
        poolScopeMode === 'strict_pool' ? selectedPoolIds : []
      body.default_pool_id = effDefault
    }
    onSubmit(body)
  }

  return (
    <form
      autoComplete='off'
      noValidate
      className='space-y-4'
      onSubmit={handleSubmit}
    >
      <DialogHeader>
        <DialogTitle>新建用户</DialogTitle>
        <DialogDescription id={descId}>
          用户名 2–32 位，字母开头，仅字母数字 . _ -
        </DialogDescription>
      </DialogHeader>
      <Field id={usernameId} label='用户名' error={userErr} errorId={userErrId}>
        <Input
          id={usernameId}
          value={username}
          onChange={(e) => setUsername(e.target.value)}
          onBlur={() => {
            if (username) setUBlurred(true)
          }}
          required
          minLength={2}
          maxLength={32}
          pattern={USERNAME_PATTERN_SRC}
          autoComplete='off'
          autoCorrect='off'
          autoCapitalize='none'
          spellCheck={false}
          aria-invalid={Boolean(userErr)}
          aria-describedby={userErr ? `${descId} ${userErrId}` : descId}
        />
      </Field>
      <PasswordFields
        idPrefix={uid}
        password={password}
        setPassword={setPassword}
        confirm={confirm}
        setConfirm={setConfirm}
        submitted={submitted}
      />
      <RoleFields
        role={role}
        setRole={setRole}
        enabled={enabled}
        setEnabled={setEnabled}
        quota={quota}
        setQuota={setQuota}
        quotaInvalid={quotaInvalid}
        onBlurQuota={() => setQBlurred(true)}
        concurrency={concurrency}
        setConcurrency={setConcurrency}
        concurrencyInvalid={concurrencyValue == null}
      />
      {role !== 'admin' ? (
        <div className='space-y-4 border-t pt-4'>
          <div className='space-y-2'>
            <div className='flex items-center justify-between gap-2'>
              <Label
                htmlFor={modelsId}
                className='flex items-center gap-1.5 text-sm font-medium'
              >
                <Sparkles
                  className='size-3.5 text-muted-foreground'
                  aria-hidden='true'
                />
                允许使用的模型
              </Label>
              {parsedModels.length > 0 ? (
                <Button
                  type='button'
                  size='sm'
                  variant='ghost'
                  className='h-6 px-2 text-[11px]'
                  onClick={() => setModelsText('')}
                >
                  清空（恢复不限）
                </Button>
              ) : (
                <Badge variant='secondary' className='text-[11px] font-normal'>
                  当前：全部模型可用
                </Badge>
              )}
            </div>
            <div className='flex flex-wrap gap-1.5'>
              {modelChips.map((m) => {
                const active = parsedModels.some(
                  (item) => item.toLowerCase() === m.toLowerCase()
                )
                return (
                  <button
                    key={m}
                    type='button'
                    aria-pressed={active}
                    title={displayNameById.get(m.toLowerCase()) || m}
                    onClick={() => toggleModelChip(m)}
                    className={cn(
                      'rounded-md border px-2 py-1 font-mono text-[11px] transition-colors',
                      active
                        ? 'border-primary bg-primary text-primary-foreground'
                        : 'border-border bg-background text-muted-foreground hover:border-primary/40 hover:text-foreground'
                    )}
                  >
                    {m}
                  </button>
                )
              })}
            </div>
            <Input
              id={modelsId}
              value={modelsText}
              onChange={(e) => setModelsText(e.target.value)}
              className='font-mono text-xs'
              placeholder='留空表示不限；也可手动输入逗号分隔模型名或通配符，如 gpt-6.2-sol, gpt-6*'
            />
            <p className='text-[11px] text-muted-foreground'>
              留空表示全部模型可用；设置后该用户仅可看到并调用名单内的模型。
            </p>
          </div>

          <div className='space-y-2 border-t pt-4'>
            <Label className='flex items-center gap-1.5 text-sm font-medium'>
              <Layers
                className='size-3.5 text-muted-foreground'
                aria-hidden='true'
              />
              可用分组池
            </Label>
            <div className='grid grid-cols-2 gap-2'>
              <button
                type='button'
                aria-pressed={poolScopeMode === 'all'}
                onClick={() => setPoolScopeMode('all')}
                className={cn(
                  'rounded-md border px-3 py-2 text-left text-xs transition-colors',
                  poolScopeMode === 'all'
                    ? 'border-primary bg-primary/5 text-foreground'
                    : 'border-border text-muted-foreground hover:border-primary/40'
                )}
              >
                <div className='font-medium text-foreground'>全部可用账号</div>
                <div className='mt-0.5 text-[11px]'>
                  不限定特定分组池，走平台默认调度
                </div>
              </button>
              <button
                type='button'
                aria-pressed={poolScopeMode === 'strict_pool'}
                onClick={() => setPoolScopeMode('strict_pool')}
                className={cn(
                  'rounded-md border px-3 py-2 text-left text-xs transition-colors',
                  poolScopeMode === 'strict_pool'
                    ? 'border-primary bg-primary/5 text-foreground'
                    : 'border-border text-muted-foreground hover:border-primary/40'
                )}
              >
                <div className='font-medium text-foreground'>指定分组池</div>
                <div className='mt-0.5 text-[11px]'>
                  仅调度勾选的分组池（可单选专享池或降级池）
                </div>
              </button>
            </div>

            {poolScopeMode === 'strict_pool' ? (
              <div className='space-y-2 rounded-md border bg-muted/20 p-3'>
                {eligiblePools.length === 0 ? (
                  <p className='text-xs text-muted-foreground'>
                    当前还没有自建的 OpenAI
                    分组池，请先在左侧「分组池」创建后再来绑定。
                  </p>
                ) : (
                  <>
                    <div className='max-h-36 space-y-1.5 overflow-y-auto'>
                      {eligiblePools.map((pool) => {
                        const checked = selectedPoolIds.includes(pool.id)
                        return (
                          <label
                            key={pool.id}
                            className='flex cursor-pointer items-center justify-between gap-2 rounded px-2 py-1 text-xs hover:bg-background/80'
                          >
                            <span className='flex min-w-0 items-center gap-2'>
                              <Checkbox
                                checked={checked}
                                onCheckedChange={() => togglePool(pool.id)}
                              />
                              <span className='truncate font-medium'>
                                {pool.name}
                              </span>
                            </span>
                            <Badge
                              variant='outline'
                              className='shrink-0 text-[10px]'
                            >
                              {POOL_ROLE_LABELS[pool.pool_role]}
                            </Badge>
                          </label>
                        )
                      })}
                    </div>

                    {selectedPoolIds.length > 1 ? (
                      <div className='space-y-1 border-t pt-2'>
                        <Label
                          htmlFor={defaultPoolSelectId}
                          className='text-xs text-muted-foreground'
                        >
                          首选默认池（多池绑定时优先命中）
                        </Label>
                        <Select
                          value={defaultPoolId || selectedPoolIds[0] || ''}
                          onValueChange={setDefaultPoolId}
                        >
                          <SelectTrigger
                            id={defaultPoolSelectId}
                            className='h-8 text-xs'
                          >
                            <SelectValue />
                          </SelectTrigger>
                          <SelectContent>
                            {eligiblePools
                              .filter((p) => selectedPoolIds.includes(p.id))
                              .map((p) => (
                                <SelectItem key={p.id} value={p.id}>
                                  {p.name}
                                </SelectItem>
                              ))}
                          </SelectContent>
                        </Select>
                      </div>
                    ) : null}
                  </>
                )}
              </div>
            ) : null}

            {poolErr ? (
              <p id={poolErrId} role='alert' className='text-xs text-destructive'>
                {poolErr}
              </p>
            ) : null}
          </div>
        </div>
      ) : null}
      <DialogFooter>
        <Button
          type='button'
          variant='outline'
          disabled={pending}
          onClick={onClose}
        >
          取消
        </Button>
        <Button type='submit' loading={pending}>
          创建用户
        </Button>
      </DialogFooter>
    </form>
  )
}

function EditUserDialog({
  user,
  isSelf,
  onClose,
  onDone,
}: {
  user: PanelUser | null
  isSelf: boolean
  onClose: () => void
  onDone: () => Promise<unknown>
}) {
  // Keyed by user id so the draft resets whenever a different row opens.
  return (
    <Dialog open={!!user} onOpenChange={(next) => !next && onClose()}>
      <DialogContent>
        {user ? (
          <EditUserForm
            key={user.id}
            user={user}
            isSelf={isSelf}
            onClose={onClose}
            onDone={onDone}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  )
}

function EditUserForm({
  user,
  isSelf,
  onClose,
  onDone,
}: {
  user: PanelUser
  isSelf: boolean
  onClose: () => void
  onDone: () => Promise<unknown>
}) {
  const [role, setRole] = useState<PanelRole>(user.role)
  const [enabled, setEnabled] = useState(user.enabled !== false)
  const [quota, setQuota] = useState(String(user.vm_create_quota ?? 0))
  const [submitted, setSubmitted] = useState(false)
  const quotaValue = parseQuota(quota)
  const quotaInvalid = quotaValue == null
  // Only an edited value is sent, so saving other fields never rewrites the limit.
  const initialConcurrency = String(user.concurrency ?? 0)
  const [concurrency, setConcurrency] = useState(initialConcurrency)
  const concurrencyDirty = concurrency !== initialConcurrency
  const concurrencyValue = parseConcurrency(concurrency)
  const concurrencyInvalid = concurrencyDirty && concurrencyValue == null

  const patch = useMutation({
    mutationFn: () =>
      api(`/api/panel/users/${encodeURIComponent(user.id)}`, {
        method: 'PATCH',
        body: JSON.stringify({
          role,
          enabled,
          vm_create_quota: quotaValue,
          ...(concurrencyDirty ? { concurrency: concurrencyValue } : {}),
        }),
      }),
    onSuccess: async () => {
      toast.success('已更新')
      onClose()
      await onDone()
    },
    onError: (error: Error) => toast.error(error.message),
  })

  return (
    <form
      autoComplete='off'
      noValidate
      className='space-y-4'
      onSubmit={(e) => {
        e.preventDefault()
        if (patch.isPending) return
        setSubmitted(true)
        const badId = quotaInvalid
          ? 'user-quota'
          : concurrencyInvalid
            ? 'user-concurrency'
            : ''
        if (badId) {
          document.getElementById(badId)?.focus()
          return
        }
        patch.mutate()
      }}
    >
      <DialogHeader>
        <DialogTitle>编辑 {user.username}</DialogTitle>
      </DialogHeader>
      <RoleFields
        role={role}
        setRole={setRole}
        enabled={enabled}
        setEnabled={setEnabled}
        quota={quota}
        setQuota={setQuota}
        quotaInvalid={submitted && quotaInvalid}
        concurrency={concurrency}
        setConcurrency={setConcurrency}
        concurrencyInvalid={concurrencyInvalid}
        lockSelf={isSelf}
      />
      <DialogFooter>
        <Button
          type='submit'
          disabled={concurrencyInvalid}
          loading={patch.isPending}
        >
          保存
        </Button>
      </DialogFooter>
    </form>
  )
}

function PasswordDialog({
  user,
  isSelf,
  onClose,
  onDone,
}: {
  user: PanelUser | null
  isSelf: boolean
  onClose: () => void
  onDone: () => Promise<unknown>
}) {
  return (
    <Dialog open={!!user} onOpenChange={(next) => !next && onClose()}>
      <DialogContent>
        {user ? (
          <PasswordForm
            key={user.id}
            user={user}
            isSelf={isSelf}
            onClose={onClose}
            onDone={onDone}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  )
}

function PasswordForm({
  user,
  isSelf,
  onClose,
  onDone,
}: {
  user: PanelUser
  isSelf: boolean
  onClose: () => void
  onDone: () => Promise<unknown>
}) {
  const uid = useId()
  const descId = `${uid}-d`
  const [password, setPassword] = useState('')
  const [confirm, setConfirm] = useState('')
  const [submitted, setSubmitted] = useState(false)

  const save = useMutation({
    mutationFn: () =>
      api(`/api/panel/users/${encodeURIComponent(user.id)}`, {
        method: 'PATCH',
        body: JSON.stringify({ password }),
      }),
    onSuccess: async () => {
      toast.success(
        isSelf
          ? '密码已修改，其它设备的会话已退出'
          : '密码已修改，该用户需重新登录'
      )
      onClose()
      await onDone()
    },
    onError: (error: Error) => toast.error(error.message),
  })

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault()
    if (save.isPending) return
    setSubmitted(true)
    const badId = firstPwBadId(uid, password, confirm)
    if (badId) {
      document.getElementById(badId)?.focus()
      return
    }
    save.mutate()
  }

  return (
    <form
      autoComplete='off'
      noValidate
      className='space-y-4'
      onSubmit={handleSubmit}
    >
      <DialogHeader>
        <DialogTitle>修改密码 · {user.username}</DialogTitle>
        <DialogDescription id={descId}>
          {isSelf
            ? '保存后当前会话保留，其它设备上的登录会失效。'
            : '保存后该用户所有已登录会话立即失效。'}
        </DialogDescription>
      </DialogHeader>
      <PasswordFields
        idPrefix={uid}
        password={password}
        setPassword={setPassword}
        confirm={confirm}
        setConfirm={setConfirm}
        submitted={submitted}
        descId={descId}
        newLabel='新密码'
      />
      <DialogFooter>
        <Button
          type='button'
          variant='outline'
          disabled={save.isPending}
          onClick={onClose}
        >
          取消
        </Button>
        <Button type='submit' loading={save.isPending}>
          保存密码
        </Button>
      </DialogFooter>
    </form>
  )
}

function Field({
  id,
  label,
  hint,
  hintId,
  error,
  errorId,
  children,
}: {
  id?: string
  label: string
  hint?: string
  hintId?: string
  error?: string
  errorId?: string
  children: React.ReactNode
}) {
  return (
    <div className='space-y-1.5'>
      <Label htmlFor={id}>{label}</Label>
      {children}
      {hint ? (
        <p id={hintId} className='text-xs text-muted-foreground'>
          {hint}
        </p>
      ) : null}
      {error ? (
        <p id={errorId} className='text-xs text-destructive'>
          {error}
        </p>
      ) : null}
    </div>
  )
}

function PasswordFields({
  idPrefix,
  password,
  setPassword,
  confirm,
  setConfirm,
  submitted,
  descId,
  newLabel = '密码',
}: {
  idPrefix: string
  password: string
  setPassword: (v: string) => void
  confirm: string
  setConfirm: (v: string) => void
  submitted: boolean
  descId?: string
  newLabel?: string
}) {
  const [blurred, setBlurred] = useState(0)
  const newId = `${idPrefix}-pn`
  const confirmId = `${idPrefix}-pc`
  const hintId = `${idPrefix}-ph`
  const pwErrId = `${idPrefix}-pe`
  const confirmErrId = `${idPrefix}-ce`
  const pwErr = submitted || blurred & 1 ? pwErrText(password) : ''
  const confirmErr =
    submitted || blurred & 2 ? confirmErrText(password, confirm) : ''
  const describedBy = [descId, hintId, pwErr ? pwErrId : '']
    .filter(Boolean)
    .join(' ')
  return (
    <>
      <Field
        id={newId}
        label={newLabel}
        hint={`需 ${PASSWORD_MIN}–${PASSWORD_MAX} 位字符`}
        hintId={hintId}
        error={pwErr}
        errorId={pwErrId}
      >
        <PasswordInput
          id={newId}
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          onBlur={() => {
            if (password) setBlurred((b) => b | 1)
          }}
          required
          minLength={PASSWORD_MIN}
          maxLength={PASSWORD_MAX}
          autoComplete='new-password'
          placeholder={`${PASSWORD_MIN}–${PASSWORD_MAX} 位`}
          aria-invalid={Boolean(pwErr)}
          aria-describedby={describedBy}
        />
      </Field>
      <Field
        id={confirmId}
        label='确认密码'
        error={confirmErr}
        errorId={confirmErrId}
      >
        <PasswordInput
          id={confirmId}
          value={confirm}
          onChange={(e) => setConfirm(e.target.value)}
          onBlur={() => {
            if (confirm) setBlurred((b) => b | 2)
          }}
          required
          minLength={PASSWORD_MIN}
          maxLength={PASSWORD_MAX}
          autoComplete='new-password'
          aria-invalid={Boolean(confirmErr)}
          aria-describedby={confirmErr ? confirmErrId : undefined}
        />
      </Field>
    </>
  )
}

export function RoleFields({
  role,
  setRole,
  enabled,
  setEnabled,
  quota,
  setQuota,
  quotaInvalid = false,
  onBlurQuota,
  concurrency,
  setConcurrency,
  concurrencyInvalid,
  lockSelf,
}: {
  role: PanelRole
  setRole: (role: PanelRole) => void
  enabled: boolean
  setEnabled: (on: boolean) => void
  quota: string | number
  setQuota: (raw: string) => void
  quotaInvalid?: boolean
  onBlurQuota?: () => void
  concurrency: string
  setConcurrency: (raw: string) => void
  concurrencyInvalid: boolean
  lockSelf?: boolean
}) {
  return (
    <>
      <Field id='user-role' label='角色'>
        <Select
          value={role}
          onValueChange={(v) => setRole(v as PanelRole)}
          disabled={lockSelf}
        >
          <SelectTrigger id='user-role' className='w-full'>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {selectableRoles(role).map((r) => (
              <SelectItem key={r.value} value={r.value}>
                {r.label} ({r.value})
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </Field>
      <Field
        id='user-quota'
        label='自建 VM 配额 (0–100)'
        hint='仅租户受此配额限制；0 表示禁止自建 VM'
        hintId='user-quota-help'
        error={quotaInvalid ? '请输入 0–100 的整数' : ''}
        errorId='user-quota-error'
      >
        <Input
          id='user-quota'
          type='number'
          inputMode='numeric'
          min={0}
          max={100}
          step={1}
          value={quota}
          onChange={(e) => setQuota(e.target.value)}
          onBlur={onBlurQuota}
          aria-invalid={quotaInvalid}
          aria-describedby={
            quotaInvalid
              ? 'user-quota-error user-quota-help'
              : 'user-quota-help'
          }
        />
      </Field>
      <Field
        id='user-concurrency'
        label={`并发上限 (${CONCURRENCY_MIN}–${CONCURRENCY_MAX}，0 为不限)`}
      >
        <Input
          id='user-concurrency'
          type='number'
          inputMode='numeric'
          min={CONCURRENCY_MIN}
          max={CONCURRENCY_MAX}
          step={1}
          value={concurrency}
          onChange={(e) => setConcurrency(e.target.value)}
          aria-invalid={concurrencyInvalid}
          aria-describedby='user-concurrency-hint'
        />
        <p
          id='user-concurrency-hint'
          className={cn(
            'text-xs',
            concurrencyInvalid ? 'text-destructive' : 'text-muted-foreground'
          )}
        >
          {concurrencyInvalid
            ? `请输入 ${CONCURRENCY_MIN}–${CONCURRENCY_MAX} 的整数`
            : '该用户所有 Key 同时在途的请求合计上限，0 为不限；管理员不受限。'}
        </p>
      </Field>
      <div className='flex items-center justify-between'>
        <Label htmlFor='user-enabled'>启用</Label>
        <Switch
          id='user-enabled'
          checked={enabled}
          onCheckedChange={setEnabled}
          disabled={lockSelf}
        />
      </div>
      {lockSelf ? (
        <p className='text-xs text-muted-foreground'>
          不能修改自己的角色或停用自己 ——
          保存后会立刻失去访问权限，且无法自助恢复。
        </p>
      ) : null}
    </>
  )
}
