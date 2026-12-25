import { useEffect, useMemo, useState } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import type { ApiKeyItem } from '@/types/panel-keys'
import type { SchedulerPool } from '@/types/panel-pools'
import type { PanelUser } from '@/types/panel-users'
import { Check, Copy, KeyRound, Layers, RefreshCw, Sparkles } from 'lucide-react'
import { toast } from 'sonner'
import { api } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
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
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { apiKeysQueryOptions } from '@/features/keys/queries'
import { parseModelList } from '@/features/keys/key-payload'
import { POOL_ROLE_LABELS } from '@/features/pools/pool-rules'
import { SCHEDULER_POOLS_KEY } from '@/features/pools/queries'
import { usersQueryOptions } from './queries'

const PRESET_CODEX_MODELS = [
  'gpt-6.3-astra',
  'gpt-6.2-sol',
  'gpt-6.1-sol',
  'gpt-6-luna',
  'gpt-5.4',
  'gpt-5.4-mini',
] as const

type PoolScopeMode = 'all' | 'strict_pool'

type KeyMutationResponse = {
  ok?: boolean
  key?: string
  item?: ApiKeyItem & { key?: string }
  data?: {
    key?: string
    item?: ApiKeyItem & { key?: string }
  }
}

function extractPlainKey(res: KeyMutationResponse): string {
  return (
    res.key ||
    res.item?.key ||
    res.data?.key ||
    res.data?.item?.key ||
    ''
  )
}

function nonNegIntOrZero(raw: string): number {
  const s = raw.trim()
  if (!s) return 0
  const n = Number(s)
  return Number.isFinite(n) && n >= 0 ? Math.trunc(n) : 0
}

export function UserAccessDialog({
  open,
  onOpenChange,
  user,
  userKey,
  pools,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  user: PanelUser | null
  userKey: ApiKeyItem | null
  pools: readonly SchedulerPool[]
}) {
  const qc = useQueryClient()

  const eligiblePools = useMemo(
    () =>
      pools.filter(
        (p) =>
          p.enabled &&
          (p.provider_scope === 'openai' ||
            p.provider_scope === 'mixed' ||
            !p.provider_scope)
      ),
    [pools]
  )

  const [scopeMode, setScopeMode] = useState<PoolScopeMode>('all')
  const [selectedPoolIds, setSelectedPoolIds] = useState<string[]>([])
  const [defaultPoolId, setDefaultPoolId] = useState<string>('')
  const [modelsText, setModelsText] = useState('')
  const [maxConc, setMaxConc] = useState('0')
  const [rpm, setRpm] = useState('0')
  const [tpm, setTpm] = useState('0')
  const [issuedKey, setIssuedKey] = useState('')
  const [copied, setCopied] = useState(false)

  useEffect(() => {
    if (!open || !user) return
    const isStrict =
      userKey?.pool_binding_mode === 'strict_pool' &&
      (userKey.allowed_pool_ids?.length ?? 0) > 0
    setScopeMode(isStrict ? 'strict_pool' : 'all')
    const ids = isStrict ? [...(userKey?.allowed_pool_ids ?? [])] : []
    setSelectedPoolIds(ids)
    setDefaultPoolId(
      isStrict
        ? userKey?.default_pool_id || ids[0] || ''
        : ''
    )
    setModelsText((userKey?.allowed_models ?? []).join(', '))
    setMaxConc(String(userKey?.max_concurrency ?? 0))
    setRpm(String(userKey?.rpm ?? 0))
    setTpm(String(userKey?.tpm ?? 0))
    setIssuedKey('')
    setCopied(false)
  }, [open, user, userKey])

  const parsedModels = useMemo(() => parseModelList(modelsText), [modelsText])

  function toggleModelChip(model: string) {
    const exists = parsedModels.includes(model)
    const next = exists
      ? parsedModels.filter((m) => m !== model)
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

  const refreshAll = async () => {
    await Promise.all([
      qc.invalidateQueries({ queryKey: apiKeysQueryOptions().queryKey }),
      qc.invalidateQueries({ queryKey: usersQueryOptions().queryKey }),
      qc.invalidateQueries({ queryKey: SCHEDULER_POOLS_KEY }),
    ])
  }

  const saveMut = useMutation({
    mutationFn: async () => {
      if (!user) throw new Error('未选择用户')
      if (scopeMode === 'strict_pool' && selectedPoolIds.length === 0) {
        throw new Error('选择「指定分组池」时至少勾选一个分组池')
      }
      const effDefault =
        scopeMode === 'strict_pool'
          ? selectedPoolIds.includes(defaultPoolId)
            ? defaultPoolId
            : selectedPoolIds[0]
          : null

      const payload: Record<string, unknown> = {
        user_id: user.id,
        pool_binding_mode:
          scopeMode === 'strict_pool' ? 'strict_pool' : 'legacy_scope',
        default_pool_id: effDefault,
        allowed_pool_ids: scopeMode === 'strict_pool' ? selectedPoolIds : [],
        allowed_models: parsedModels,
        max_concurrency: nonNegIntOrZero(maxConc),
        rpm: nonNegIntOrZero(rpm),
        tpm: nonNegIntOrZero(tpm),
      }

      if (userKey?.id) {
        const res = await api<KeyMutationResponse>(
          `/api/panel/api-keys/${encodeURIComponent(userKey.id)}`,
          {
            method: 'PATCH',
            body: JSON.stringify(payload),
          }
        )
        return { created: false, plainKey: extractPlainKey(res) }
      }

      const res = await api<KeyMutationResponse>('/api/panel/api-keys', {
        method: 'POST',
        body: JSON.stringify({
          name: `${user.username}-key`,
          user_id: user.id,
          ...payload,
        }),
      })
      return { created: true, plainKey: extractPlainKey(res) }
    },
    onSuccess: async ({ created, plainKey }) => {
      await refreshAll()
      if (created && plainKey) {
        setIssuedKey(plainKey)
        toast.success(`已为用户「${user?.username}」签发密钥并保存权限`)
      } else {
        toast.success(`已更新用户「${user?.username}」的分组池与模型权限`)
        onOpenChange(false)
      }
    },
    onError: (err: Error) => toast.error(err.message || '保存失败'),
  })

  const rotateMut = useMutation({
    mutationFn: async () => {
      if (!userKey?.id) throw new Error('该用户尚未生成密钥')
      const res = await api<KeyMutationResponse>(
        `/api/panel/api-keys/${encodeURIComponent(userKey.id)}/rotate`,
        { method: 'POST', body: JSON.stringify({}) }
      )
      return extractPlainKey(res)
    },
    onSuccess: async (plainKey) => {
      await refreshAll()
      if (plainKey) {
        setIssuedKey(plainKey)
        toast.success('已轮换新密钥，旧密钥立即失效')
      }
    },
    onError: (err: Error) => toast.error(err.message || '轮换失败'),
  })

  async function handleCopyIssued(text: string) {
    if (!text) return
    const ok = await copyText(text)
    if (ok) {
      setCopied(true)
      toast.success('已复制 API Key')
      window.setTimeout(() => setCopied(false), 1600)
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className='max-h-[88vh] overflow-y-auto sm:max-w-xl'>
        <DialogHeader>
          <DialogTitle className='flex items-center gap-2'>
            <Layers className='size-4' aria-hidden='true' />
            用户权限配置 · {user?.username || ''}
          </DialogTitle>
          <DialogDescription>
            统一配置该用户可调度的分组池（如高优池、降智池、个人专享池）、允许使用的模型白名单以及并发/速率限额。
          </DialogDescription>
        </DialogHeader>

        <div className='space-y-5 py-1'>
          {/* 1. 分组池绑定 */}
          <div className='space-y-2.5'>
            <Label className='flex items-center gap-1.5 text-sm font-medium'>
              <Layers className='size-3.5 text-muted-foreground' />
              可用分组池范围
            </Label>
            <div className='grid grid-cols-2 gap-2'>
              <button
                type='button'
                onClick={() => setScopeMode('all')}
                className={cn(
                  'rounded-md border px-3 py-2 text-left text-xs transition-colors',
                  scopeMode === 'all'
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
                onClick={() => setScopeMode('strict_pool')}
                className={cn(
                  'rounded-md border px-3 py-2 text-left text-xs transition-colors',
                  scopeMode === 'strict_pool'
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

            {scopeMode === 'strict_pool' ? (
              <div className='space-y-2 rounded-md border bg-muted/20 p-3'>
                {eligiblePools.length === 0 ? (
                  <p className='text-xs text-muted-foreground'>
                    当前还没有自建的 OpenAI 分组池，请先在左侧「分组池」创建后再来绑定。
                  </p>
                ) : (
                  <>
                    <div className='max-h-40 space-y-1.5 overflow-y-auto'>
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
                          htmlFor='user-default-pool'
                          className='text-xs text-muted-foreground'
                        >
                          首选默认池（多池绑定时优先命中）
                        </Label>
                        <Select
                          value={defaultPoolId || selectedPoolIds[0] || ''}
                          onValueChange={setDefaultPoolId}
                        >
                          <SelectTrigger id='user-default-pool' className='h-8 text-xs'>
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
          </div>

          {/* 2. 模型白名单 */}
          <div className='space-y-2 border-t pt-4'>
            <div className='flex items-center justify-between gap-2'>
              <Label
                htmlFor='user-allowed-models'
                className='flex items-center gap-1.5 text-sm font-medium'
              >
                <Sparkles className='size-3.5 text-muted-foreground' />
                允许使用的模型（白名单）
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
              {PRESET_CODEX_MODELS.map((m) => {
                const active = parsedModels.includes(m)
                return (
                  <button
                    key={m}
                    type='button'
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
              id='user-allowed-models'
              value={modelsText}
              onChange={(e) => setModelsText(e.target.value)}
              className='font-mono text-xs'
              placeholder='留空表示不限；也可手动输入逗号分隔模型名，如 gpt-6.2-sol, gpt-6-luna'
            />
            <p className='text-[11px] text-muted-foreground'>
              设置后，该用户请求白名单之外的模型会被网关直接拦截并返回 403。
            </p>
          </div>

          {/* 3. 并发与限流 */}
          <div className='grid gap-3 border-t pt-4 sm:grid-cols-3'>
            <div className='space-y-1'>
              <Label htmlFor='user-key-conc' className='text-xs'>
                同时并发上限（0=不限）
              </Label>
              <Input
                id='user-key-conc'
                type='number'
                min={0}
                max={128}
                value={maxConc}
                onChange={(e) => setMaxConc(e.target.value)}
                className='h-8 font-mono text-xs'
              />
            </div>
            <div className='space-y-1'>
              <Label htmlFor='user-key-rpm' className='text-xs'>
                RPM 上限（0=不限）
              </Label>
              <Input
                id='user-key-rpm'
                type='number'
                min={0}
                max={1000000}
                value={rpm}
                onChange={(e) => setRpm(e.target.value)}
                className='h-8 font-mono text-xs'
              />
            </div>
            <div className='space-y-1'>
              <Label htmlFor='user-key-tpm' className='text-xs'>
                TPM 上限（0=不限）
              </Label>
              <Input
                id='user-key-tpm'
                type='number'
                min={0}
                max={1000000000}
                value={tpm}
                onChange={(e) => setTpm(e.target.value)}
                className='h-8 font-mono text-xs'
              />
            </div>
          </div>

          {/* 4. 专属 Key 提示 / 新签发结果 */}
          <div className='rounded-md border bg-muted/30 p-3 text-xs space-y-2'>
            <div className='flex flex-wrap items-center justify-between gap-2'>
              <div className='flex items-center gap-1.5 font-medium'>
                <KeyRound className='size-3.5 text-muted-foreground' />
                <span>
                  {userKey
                    ? `专属 API Key：${userKey.key_prefix}…`
                    : '尚未签发专属 API Key（点击保存将自动生成）'}
                </span>
              </div>
              {userKey ? (
                <Button
                  type='button'
                  size='sm'
                  variant='outline'
                  className='h-7 text-xs'
                  loading={rotateMut.isPending}
                  onClick={() => rotateMut.mutate()}
                >
                  <RefreshCw className='size-3' />
                  轮换新 Key
                </Button>
              ) : null}
            </div>
            {issuedKey ? (
              <div className='flex items-center justify-between gap-2 rounded border bg-background px-2.5 py-1.5'>
                <code className='break-all font-mono text-[11px]'>
                  {issuedKey}
                </code>
                <Button
                  type='button'
                  size='sm'
                  variant='outline'
                  className='h-7 shrink-0'
                  onClick={() => void handleCopyIssued(issuedKey)}
                >
                  {copied ? (
                    <Check className='size-3.5' />
                  ) : (
                    <Copy className='size-3.5' />
                  )}
                  {copied ? '已复制' : '复制'}
                </Button>
              </div>
            ) : null}
          </div>
        </div>

        <DialogFooter>
          <Button
            type='button'
            variant='outline'
            onClick={() => onOpenChange(false)}
          >
            {issuedKey ? '关闭' : '取消'}
          </Button>
          <Button
            type='button'
            loading={saveMut.isPending}
            onClick={() => saveMut.mutate()}
          >
            {userKey ? '保存权限配置' : '签发 Key 并保存'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
