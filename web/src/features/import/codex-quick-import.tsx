import { useEffect, useMemo, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import type { SchedulerPoolMemberInput } from '@/types/panel-pools'
import {
  Check,
  CheckCircle2,
  Copy,
  ExternalLink,
  FileJson,
  Globe,
  KeyRound,
  Layers,
  RefreshCw,
  Trash2,
  Upload,
  XCircle,
} from 'lucide-react'
import { toast } from 'sonner'
import { api } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Textarea } from '@/components/ui/textarea'
import { dashboardQueryOptions } from '@/features/overview/queries'
import { getSchedulerPool, replacePoolMembers } from '@/features/pools/api'
import { schedulerPoolsQueryOptions } from '@/features/pools/queries'
import { proxiesQueryOptions } from '@/features/proxies/queries'
import { vmsListQueryOptions } from '@/features/vm/queries'

type ImportMode = 'oauth' | 'single' | 'batch'

type ParsedEntry = {
  label: string
  rawJson: string
  email?: string
}

type ImportOutcome = {
  label: string
  ok: boolean
  vmId?: string
  email?: string
  error?: string
}

type CreateVmPayloadResponse = {
  id?: string
  vm_id?: string
  vm?: { id?: string; slot_code?: string | null; name?: string }
  data?: {
    id?: string
    vm_id?: string
    vm?: { id?: string; slot_code?: string | null; name?: string }
  }
}

type ImportCredResponse = {
  ok?: boolean
  oauth_email?: string
  vm?: { id?: string; oauth_email?: string; name?: string }
  data?: {
    ok?: boolean
    oauth_email?: string
    vm?: { id?: string; oauth_email?: string; name?: string }
  }
}

type GenerateAuthUrlResponse = {
  ok?: boolean
  auth_url?: string
  session_id?: string
  expires_at?: number
  data?: {
    auth_url?: string
    session_id?: string
    expires_at?: number
  }
}

type PendingOAuthDraft = {
  vmId: string
  sessionId: string
  authUrl: string
  expiresAt?: number
  proxyId: string
  poolId: string
  name: string
}

const LOCAL_PROXY_VALUE = 'px-local'
const NO_POOL_VALUE = '__none__'

function extractEmailFromAuthObject(obj: Record<string, unknown>): string {
  const direct = obj.email
  if (typeof direct === 'string' && direct.includes('@')) return direct.trim()
  const tokens =
    obj.tokens && typeof obj.tokens === 'object'
      ? (obj.tokens as Record<string, unknown>)
      : obj
  const jwt =
    (typeof tokens.id_token === 'string' && tokens.id_token) ||
    (typeof tokens.access_token === 'string' && tokens.access_token) ||
    (typeof tokens.accessToken === 'string' && tokens.accessToken) ||
    ''
  const parts = jwt.split('.')
  if (parts.length >= 2) {
    try {
      const b64 = parts[1].replace(/-/g, '+').replace(/_/g, '/')
      const padded = b64 + '='.repeat((4 - (b64.length % 4)) % 4)
      const payload = JSON.parse(atob(padded)) as Record<string, unknown>
      if (typeof payload.email === 'string' && payload.email.includes('@')) {
        return payload.email.trim()
      }
      const profile = payload['https://api.openai.com/profile']
      if (
        profile &&
        typeof profile === 'object' &&
        typeof (profile as Record<string, unknown>).email === 'string'
      ) {
        return String((profile as Record<string, unknown>).email).trim()
      }
    } catch {
      // JWT payload preview is best-effort only.
    }
  }
  return ''
}

export function parseBatchCodexInput(raw: string): ParsedEntry[] {
  const trimmed = raw.trim()
  if (!trimmed) return []
  try {
    const parsed = JSON.parse(trimmed) as unknown
    if (Array.isArray(parsed)) {
      return parsed
        .filter((item): item is Record<string, unknown> =>
          Boolean(item && typeof item === 'object' && !Array.isArray(item))
        )
        .map((item, idx) => {
          const email = extractEmailFromAuthObject(item)
          return {
            label:
              (typeof item.name === 'string' && item.name.trim()) ||
              email ||
              `账号 #${idx + 1}`,
            email: email || undefined,
            rawJson: JSON.stringify(item),
          }
        })
    }
    if (parsed && typeof parsed === 'object') {
      const rec = parsed as Record<string, unknown>
      if (Array.isArray(rec.accounts)) {
        return parseBatchCodexInput(JSON.stringify(rec.accounts))
      }
      const email = extractEmailFromAuthObject(rec)
      return [
        {
          label:
            (typeof rec.name === 'string' && rec.name.trim()) ||
            email ||
            '账号 #1',
          email: email || undefined,
          rawJson: trimmed,
        },
      ]
    }
  } catch {
    // Fall through to line-delimited JSONL parsing.
  }

  const lines = trimmed
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
  const out: ParsedEntry[] = []
  for (let i = 0; i < lines.length; i += 1) {
    try {
      const parsed = JSON.parse(lines[i]) as unknown
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        const rec = parsed as Record<string, unknown>
        const email = extractEmailFromAuthObject(rec)
        out.push({
          label:
            (typeof rec.name === 'string' && rec.name.trim()) ||
            email ||
            `账号 #${i + 1}`,
          email: email || undefined,
          rawJson: lines[i],
        })
      }
    } catch {
      // Skip malformed line.
    }
  }
  return out
}

function createdVmIdOf(res: CreateVmPayloadResponse): string {
  return (
    res.vm?.id ||
    res.data?.vm?.id ||
    res.id ||
    res.vm_id ||
    res.data?.id ||
    res.data?.vm_id ||
    ''
  )
}

function importedEmailOf(res: ImportCredResponse): string {
  return (
    res.oauth_email ||
    res.vm?.oauth_email ||
    res.data?.oauth_email ||
    res.data?.vm?.oauth_email ||
    ''
  )
}

function authLinkOf(res: GenerateAuthUrlResponse): {
  authUrl: string
  sessionId: string
  expiresAt?: number
} {
  return {
    authUrl: res.auth_url || res.data?.auth_url || '',
    sessionId: res.session_id || res.data?.session_id || '',
    expiresAt: res.expires_at ?? res.data?.expires_at,
  }
}

async function addVmToPool(poolId: string, vmId: string) {
  const detail = await getSchedulerPool(poolId)
  const existing = detail.members ?? []
  if (
    existing.some((m) => m.node_type === 'codex_vm' && m.node_id === vmId)
  ) {
    return
  }
  const nextMembers: SchedulerPoolMemberInput[] = [
    ...existing.map((m, idx) => ({
      node_type: m.node_type,
      node_id: m.node_id,
      enabled: m.enabled,
      member_role: m.member_role,
      weight_tier_override: m.weight_tier_override,
      sub_weight_override: m.sub_weight_override,
      prompt_mask_override: m.prompt_mask_override ?? null,
      member_order: idx,
    })),
    {
      node_type: 'codex_vm',
      node_id: vmId,
      enabled: true,
      member_role: 'active',
      weight_tier_override: null,
      sub_weight_override: null,
      prompt_mask_override: null,
      member_order: existing.length,
    },
  ]
  await replacePoolMembers(poolId, nextMembers)
}

export function CodexQuickImport() {
  const qc = useQueryClient()
  const singleFileRef = useRef<HTMLInputElement>(null)
  const batchFileRef = useRef<HTMLInputElement>(null)

  const [mode, setMode] = useState<ImportMode>('oauth')
  const [name, setName] = useState('')
  const [authText, setAuthText] = useState('')
  const [batchText, setBatchText] = useState('')
  const [proxyId, setProxyId] = useState(LOCAL_PROXY_VALUE)
  const [proxyTouched, setProxyTouched] = useState(false)
  const [poolId, setPoolId] = useState(NO_POOL_VALUE)
  const [submitting, setSubmitting] = useState(false)
  const [outcomes, setOutcomes] = useState<ImportOutcome[]>([])

  // Guided browser OAuth 2-step state
  const [oauthDraft, setOauthDraft] = useState<PendingOAuthDraft | null>(null)
  const [callbackInput, setCallbackInput] = useState('')
  const [copiedAuthUrl, setCopiedAuthUrl] = useState(false)

  const proxiesQuery = useQuery(proxiesQueryOptions())
  const poolsQuery = useQuery(schedulerPoolsQueryOptions())

  const externalProxies = useMemo(() => {
    const list = proxiesQuery.data?.proxies ?? []
    return list.filter(
      (p) =>
        p.id &&
        p.id !== LOCAL_PROXY_VALUE &&
        !p.id.startsWith(`${LOCAL_PROXY_VALUE}-`) &&
        p.enabled !== false
    )
  }, [proxiesQuery.data])

  // Smart default: auto-select the first healthy external proxy if configured, else px-local.
  useEffect(() => {
    if (proxyTouched || externalProxies.length === 0) return
    const preferred =
      externalProxies.find((p) => p.status === 'ok') ?? externalProxies[0]
    if (preferred?.id) {
      setProxyId(String(preferred.id))
    }
  }, [externalProxies, proxyTouched])

  const codexPools = useMemo(() => {
    const list = poolsQuery.data ?? []
    return list.filter(
      (p) =>
        p.enabled &&
        (p.provider_scope === 'openai' ||
          p.provider_scope === 'mixed' ||
          !p.provider_scope)
    )
  }, [poolsQuery.data])

  const singlePreviewEmail = useMemo(() => {
    const trimmed = authText.trim()
    if (!trimmed) return ''
    try {
      const parsed = JSON.parse(trimmed) as unknown
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        return extractEmailFromAuthObject(parsed as Record<string, unknown>)
      }
    } catch {
      // Raw token paste without JSON wrapper is also supported by backend.
    }
    return ''
  }, [authText])

  const batchEntries = useMemo(
    () => parseBatchCodexInput(batchText),
    [batchText]
  )

  async function refreshQueries() {
    await Promise.all([
      qc.invalidateQueries({ queryKey: vmsListQueryOptions().queryKey }),
      qc.invalidateQueries({ queryKey: dashboardQueryOptions().queryKey }),
      qc.invalidateQueries({ queryKey: proxiesQueryOptions().queryKey }),
      qc.invalidateQueries({
        queryKey: schedulerPoolsQueryOptions().queryKey,
      }),
    ])
  }

  async function handleGenerateOAuthLink(regenerateExisting = false) {
    setSubmitting(true)
    let createdId = ''
    try {
      let targetVmId =
        regenerateExisting && oauthDraft?.vmId ? oauthDraft.vmId : ''
      const targetProxy =
        regenerateExisting && oauthDraft
          ? oauthDraft.proxyId
          : proxyId || LOCAL_PROXY_VALUE
      const targetPool =
        regenerateExisting && oauthDraft ? oauthDraft.poolId : poolId
      const targetName =
        regenerateExisting && oauthDraft ? oauthDraft.name : name.trim()

      if (!targetVmId) {
        const created = await api<CreateVmPayloadResponse>(
          '/api/panel/vms/create',
          {
            method: 'POST',
            body: JSON.stringify({
              ...(targetName ? { name: targetName } : {}),
              platform: 'openai',
              family: 'codex',
              runtime_type: 'host',
              proxy_id: targetProxy,
              start: true,
            }),
          }
        )
        createdId = createdVmIdOf(created)
        if (!createdId) {
          throw new Error('后端未返回账号 ID')
        }
        targetVmId = createdId
      }

      const generated = await api<GenerateAuthUrlResponse>(
        `/api/panel/vms/${encodeURIComponent(targetVmId)}/oauth/generate-auth-url`,
        {
          method: 'POST',
          body: JSON.stringify({}),
        }
      )
      const { authUrl, sessionId, expiresAt } = authLinkOf(generated)
      if (!authUrl || !sessionId) {
        throw new Error('后端未返回有效的 OAuth 登录链接')
      }

      setOauthDraft({
        vmId: targetVmId,
        sessionId,
        authUrl,
        expiresAt,
        proxyId: targetProxy,
        poolId: targetPool,
        name: targetName,
      })
      setCallbackInput('')
      toast.success(
        regenerateExisting
          ? '已刷新 OAuth 登录链接'
          : `已准备账号 ${targetVmId}，请打开链接完成浏览器登录`
      )
    } catch (error) {
      if (createdId) {
        await api(`/api/panel/vms/${encodeURIComponent(createdId)}`, {
          method: 'DELETE',
        }).catch(() => undefined)
      }
      toast.error(
        error instanceof Error ? error.message : '生成 OAuth 登录链接失败'
      )
    } finally {
      setSubmitting(false)
    }
  }

  async function handleCompleteOAuthBind() {
    if (!oauthDraft) return
    const trimmed = callbackInput.trim()
    if (!trimmed) {
      toast.error('请先粘贴浏览器回调地址（http://localhost:1455/auth/callback?...）')
      return
    }
    setSubmitting(true)
    try {
      const exchanged = await api<ImportCredResponse>(
        `/api/panel/vms/${encodeURIComponent(oauthDraft.vmId)}/oauth/exchange-code`,
        {
          method: 'POST',
          body: JSON.stringify({
            session_id: oauthDraft.sessionId,
            code: trimmed,
          }),
        }
      )
      if (oauthDraft.poolId !== NO_POOL_VALUE) {
        await addVmToPool(oauthDraft.poolId, oauthDraft.vmId)
      }
      await api(
        `/api/panel/vms/${encodeURIComponent(oauthDraft.vmId)}/openai-quota/refresh`,
        { method: 'POST', signal: AbortSignal.timeout(15000) }
      ).catch(() => undefined)

      const email = importedEmailOf(exchanged)
      setOutcomes([
        {
          label: oauthDraft.name || email || oauthDraft.vmId,
          ok: true,
          vmId: oauthDraft.vmId,
          email: email || undefined,
        },
      ])
      setOauthDraft(null)
      setCallbackInput('')
      setName('')
      await refreshQueries()
      toast.success(
        `已完成 OAuth 绑定并检测额度：${email || oauthDraft.vmId}`
      )
    } catch (error) {
      toast.error(
        error instanceof Error ? error.message : '换取 OAuth 凭证失败，请检查回调 URL 或重新生成链接'
      )
    } finally {
      setSubmitting(false)
    }
  }

  async function handleCancelOAuthDraft() {
    if (!oauthDraft) return
    setSubmitting(true)
    try {
      await api(`/api/panel/vms/${encodeURIComponent(oauthDraft.vmId)}`, {
        method: 'DELETE',
      }).catch(() => undefined)
      setOauthDraft(null)
      setCallbackInput('')
      await refreshQueries()
      toast.info('已取消并清理临时槽位')
    } finally {
      setSubmitting(false)
    }
  }

  async function handleCopyAuthUrl() {
    if (!oauthDraft?.authUrl) return
    const ok = await copyText(oauthDraft.authUrl)
    if (ok) {
      setCopiedAuthUrl(true)
      toast.success('已复制登录链接')
      window.setTimeout(() => setCopiedAuthUrl(false), 1800)
    } else {
      toast.error('复制失败，请手动选中复制')
    }
  }

  async function importOne(entry: {
    label: string
    name?: string
    rawJson: string
    email?: string
  }): Promise<ImportOutcome> {
    let createdId = ''
    try {
      const created = await api<CreateVmPayloadResponse>(
        '/api/panel/vms/create',
        {
          method: 'POST',
          body: JSON.stringify({
            ...(entry.name ? { name: entry.name } : {}),
            platform: 'openai',
            family: 'codex',
            runtime_type: 'host',
            proxy_id: proxyId || LOCAL_PROXY_VALUE,
            start: true,
          }),
        }
      )
      createdId = createdVmIdOf(created)
      if (!createdId) {
        throw new Error('后端未返回账号 ID')
      }
      const imported = await api<ImportCredResponse>('/api/panel/vms/import', {
        method: 'POST',
        body: JSON.stringify({
          vm_id: createdId,
          type: 'codex',
          mode: 'json',
          auth_json: entry.rawJson,
        }),
      })
      if (poolId !== NO_POOL_VALUE) {
        await addVmToPool(poolId, createdId)
      }
      // Best-effort initial 5h/7d quota probe after credentials land.
      await api(
        `/api/panel/vms/${encodeURIComponent(createdId)}/openai-quota/refresh`,
        { method: 'POST', signal: AbortSignal.timeout(15000) }
      ).catch(() => undefined)
      return {
        label: entry.label,
        ok: true,
        vmId: createdId,
        email: importedEmailOf(imported) || entry.email,
      }
    } catch (error) {
      if (createdId) {
        // Avoid leaving orphan credential-less records if auth_json fails validation.
        await api(`/api/panel/vms/${encodeURIComponent(createdId)}`, {
          method: 'DELETE',
        }).catch(() => undefined)
      }
      return {
        label: entry.label,
        ok: false,
        error: error instanceof Error ? error.message : String(error),
      }
    }
  }

  async function handleSingleSubmit() {
    const trimmed = authText.trim()
    if (!trimmed) {
      toast.error('请先粘贴 auth.json 内容或选择账号文件')
      return
    }
    setSubmitting(true)
    try {
      const customName = name.trim() || singlePreviewEmail || undefined
      const outcome = await importOne({
        label: customName || 'Codex 账号',
        name: customName,
        rawJson: trimmed,
        email: singlePreviewEmail || undefined,
      })
      setOutcomes([outcome])
      await refreshQueries()
      if (outcome.ok) {
        setName('')
        setAuthText('')
        toast.success(
          `已存入 Codex 账号 ${outcome.email || outcome.vmId || ''}`.trim()
        )
      } else {
        toast.error(outcome.error || '导入失败')
      }
    } finally {
      setSubmitting(false)
    }
  }

  async function handleBatchSubmit() {
    if (!batchEntries.length) {
      toast.error('未识别到有效的 JSON 账号条目')
      return
    }
    setSubmitting(true)
    const results: ImportOutcome[] = []
    try {
      for (const entry of batchEntries) {
        const res = await importOne({
          label: entry.label,
          name: entry.email || entry.label,
          rawJson: entry.rawJson,
          email: entry.email,
        })
        results.push(res)
        setOutcomes([...results])
      }
      await refreshQueries()
      const okCount = results.filter((r) => r.ok).length
      const failCount = results.length - okCount
      if (failCount === 0) {
        setBatchText('')
        toast.success(`批量导入完成，共存入 ${okCount} 个 Codex 账号`)
      } else {
        toast.warning(`已存入 ${okCount} 个，失败 ${failCount} 个`)
      }
    } finally {
      setSubmitting(false)
    }
  }

  async function onPickSingleFile(file: File | undefined) {
    if (!file) return
    try {
      const raw = await file.text()
      setAuthText(raw)
      if (!name.trim()) {
        const base = file.name.replace(/\.json$/i, '')
        if (base && base.toLowerCase() !== 'auth') setName(base)
      }
    } catch {
      toast.error('读取文件失败')
    }
  }

  async function onPickBatchFiles(files: FileList | null) {
    if (!files?.length) return
    const collected: unknown[] = []
    for (const file of Array.from(files)) {
      try {
        const text = await file.text()
        const parsed = JSON.parse(text) as unknown
        if (Array.isArray(parsed)) collected.push(...parsed)
        else if (parsed && typeof parsed === 'object') collected.push(parsed)
      } catch {
        toast.error(`跳过无效 JSON 文件：${file.name}`)
      }
    }
    if (collected.length) {
      setBatchText(JSON.stringify(collected, null, 2))
    }
  }

  return (
    <div className='max-w-3xl space-y-4'>
      <Card className='shadow-none'>
        <CardHeader className='pb-3'>
          <div className='flex flex-wrap items-center justify-between gap-2'>
            <div>
              <CardTitle className='text-base'>添加 Codex OAuth 账号</CardTitle>
              <CardDescription className='mt-1'>
                支持浏览器 OAuth 一键登录或导入 `auth.json`；自动启动并探测额度，不创建虚拟机或容器。
              </CardDescription>
            </div>
            <div
              role='tablist'
              aria-label='导入模式'
              className='flex flex-wrap items-center gap-1.5'
            >
              <Button
                type='button'
                role='tab'
                size='sm'
                aria-selected={mode === 'oauth'}
                variant={mode === 'oauth' ? 'default' : 'outline'}
                disabled={submitting}
                onClick={() => setMode('oauth')}
              >
                <KeyRound className='size-3.5' />
                浏览器登录
              </Button>
              <Button
                type='button'
                role='tab'
                size='sm'
                aria-selected={mode === 'single'}
                variant={mode === 'single' ? 'default' : 'outline'}
                disabled={submitting}
                onClick={() => setMode('single')}
              >
                导入 auth.json
              </Button>
              <Button
                type='button'
                role='tab'
                size='sm'
                aria-selected={mode === 'batch'}
                variant={mode === 'batch' ? 'default' : 'outline'}
                disabled={submitting}
                onClick={() => setMode('batch')}
              >
                批量导入
              </Button>
            </div>
          </div>
        </CardHeader>

        <CardContent className='space-y-4'>
          <div className='grid gap-4 sm:grid-cols-2'>
            <div className='space-y-1.5'>
              <Label
                htmlFor='codex-import-proxy'
                className='flex items-center gap-1.5'
              >
                <Globe className='size-3.5 text-muted-foreground' />
                出口代理
              </Label>
              <Select
                value={proxyId}
                onValueChange={(v) => {
                  setProxyTouched(true)
                  setProxyId(v)
                }}
                disabled={submitting || Boolean(oauthDraft)}
              >
                <SelectTrigger id='codex-import-proxy'>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {externalProxies.map((px) => (
                    <SelectItem key={px.id} value={String(px.id)}>
                      {px.label
                        ? `${px.label} (${px.host}:${px.port})`
                        : `${px.host}:${px.port}`}
                      {px.bound_count ? ` · 已绑 ${px.bound_count}` : ''}
                    </SelectItem>
                  ))}
                  <SelectItem value={LOCAL_PROXY_VALUE}>
                    本机直连（px-local）
                  </SelectItem>
                </SelectContent>
              </Select>
              <p className='text-xs text-muted-foreground'>
                已配置可用代理时默认自动选中，每个账号均维护独立 HTTP/2 连接与 Cookie 隔离。
              </p>
            </div>

            <div className='space-y-1.5'>
              <Label
                htmlFor='codex-import-pool'
                className='flex items-center gap-1.5'
              >
                <Layers className='size-3.5 text-muted-foreground' />
                加入分组池（可选）
              </Label>
              <Select
                value={poolId}
                onValueChange={setPoolId}
                disabled={submitting || Boolean(oauthDraft)}
              >
                <SelectTrigger id='codex-import-pool'>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={NO_POOL_VALUE}>
                    仅存入账号列表（参与默认调度）
                  </SelectItem>
                  {codexPools.map((pool) => (
                    <SelectItem key={pool.id} value={pool.id}>
                      {pool.name}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <p className='text-xs text-muted-foreground'>
                需要按团队或用户组隔离账号池时，可直接在这里归组。
              </p>
            </div>
          </div>

          {mode === 'oauth' ? (
            <div className='space-y-4 border-t pt-4'>
              {!oauthDraft ? (
                <>
                  <div className='space-y-1.5'>
                    <Label htmlFor='codex-oauth-name'>账号备注（可选）</Label>
                    <Input
                      id='codex-oauth-name'
                      value={name}
                      disabled={submitting}
                      placeholder='例如：pro-03（留空自动编号，登录后自动识别邮箱）'
                      onChange={(e) => setName(e.target.value)}
                    />
                  </div>
                  <div className='flex flex-wrap items-center justify-between gap-2 rounded-md border bg-muted/30 px-3.5 py-3 text-xs'>
                    <span className='text-muted-foreground'>
                      服务器无需图形界面：1. 生成链接并在你本地电脑/手机浏览器登录；2. 把跳转后的{' '}
                      <code className='font-mono text-foreground'>localhost:1455</code>{' '}
                      地址栏 URL 贴回来，换取凭证全程由服务端走出口代理完成。
                    </span>
                    <Button
                      type='button'
                      loading={submitting}
                      disabled={submitting}
                      onClick={() => void handleGenerateOAuthLink(false)}
                    >
                      <KeyRound className='size-3.5' />
                      生成 OAuth 登录链接
                    </Button>
                  </div>
                </>
              ) : (
                <div className='space-y-4'>
                  <div className='rounded-md border bg-muted/30 p-3.5 space-y-2.5'>
                    <div className='flex flex-wrap items-center justify-between gap-2'>
                      <div className='flex items-center gap-2 text-xs font-medium'>
                        <span>第 1 步：在浏览器中完成 ChatGPT 授权登录</span>
                        <Badge variant='outline' className='font-mono text-[11px]'>
                          {oauthDraft.vmId}
                        </Badge>
                      </div>
                      <div className='flex flex-wrap items-center gap-1.5'>
                        <Button
                          type='button'
                          size='sm'
                          variant='outline'
                          disabled={submitting}
                          onClick={() => void handleCopyAuthUrl()}
                        >
                          {copiedAuthUrl ? (
                            <Check className='size-3.5' />
                          ) : (
                            <Copy className='size-3.5' />
                          )}
                          {copiedAuthUrl ? '已复制' : '复制链接'}
                        </Button>
                        <Button asChild size='sm'>
                          <a
                            href={oauthDraft.authUrl}
                            target='_blank'
                            rel='noopener noreferrer'
                          >
                            <ExternalLink className='size-3.5' />
                            打开浏览器登录
                          </a>
                        </Button>
                        <Button
                          type='button'
                          size='sm'
                          variant='ghost'
                          disabled={submitting}
                          title='链接过期时可重新生成'
                          onClick={() => void handleGenerateOAuthLink(true)}
                        >
                          <RefreshCw className='size-3.5' />
                          刷新链接
                        </Button>
                      </div>
                    </div>
                    <p className='text-xs text-muted-foreground'>
                      登录确认后，浏览器会跳转到{' '}
                      <code className='font-mono text-foreground'>
                        http://localhost:1455/auth/callback?code=...
                      </code>
                      （页面显示“无法访问此网站”属正常），直接复制地址栏整段 URL 贴到下面。
                    </p>
                  </div>

                  <div className='space-y-1.5'>
                    <Label htmlFor='codex-oauth-callback'>
                      第 2 步：粘贴回调 URL（或授权码）
                    </Label>
                    <Textarea
                      id='codex-oauth-callback'
                      rows={3}
                      disabled={submitting}
                      value={callbackInput}
                      onChange={(e) => setCallbackInput(e.target.value)}
                      className='font-mono text-xs'
                      placeholder='粘贴 http://localhost:1455/auth/callback?code=...&state=... 整段地址'
                    />
                  </div>

                  <div className='flex flex-wrap items-center justify-between gap-2 pt-1'>
                    <Button
                      type='button'
                      size='sm'
                      variant='ghost'
                      disabled={submitting}
                      onClick={() => void handleCancelOAuthDraft()}
                    >
                      <Trash2 className='size-3.5' />
                      取消并清理临时槽位
                    </Button>
                    <Button
                      type='button'
                      loading={submitting}
                      disabled={!callbackInput.trim() || submitting}
                      onClick={() => void handleCompleteOAuthBind()}
                    >
                      完成绑定并检测额度
                    </Button>
                  </div>
                </div>
              )}
            </div>
          ) : mode === 'single' ? (
            <div className='space-y-3 border-t pt-4'>
              <div className='space-y-1.5'>
                <Label htmlFor='codex-account-name'>账号备注（可选）</Label>
                <Input
                  id='codex-account-name'
                  value={name}
                  disabled={submitting}
                  placeholder={
                    singlePreviewEmail
                      ? `留空将自动使用 ${singlePreviewEmail}`
                      : '例如：team-01（留空自动编号或读取邮箱）'
                  }
                  onChange={(e) => setName(e.target.value)}
                />
              </div>

              <div className='space-y-1.5'>
                <div className='flex flex-wrap items-center justify-between gap-2'>
                  <Label htmlFor='codex-auth-json'>
                    Codex 账号凭证（~/.codex/auth.json）
                  </Label>
                  <div className='flex items-center gap-2'>
                    {singlePreviewEmail ? (
                      <Badge variant='secondary' className='font-normal'>
                        已识别：{singlePreviewEmail}
                      </Badge>
                    ) : null}
                    <input
                      ref={singleFileRef}
                      type='file'
                      accept='application/json,.json'
                      className='hidden'
                      onChange={(e) => {
                        void onPickSingleFile(e.target.files?.[0])
                        e.target.value = ''
                      }}
                    />
                    <Button
                      type='button'
                      size='sm'
                      variant='outline'
                      disabled={submitting}
                      onClick={() => singleFileRef.current?.click()}
                    >
                      <Upload className='size-3.5' />
                      选择 auth.json
                    </Button>
                  </div>
                </div>
                <Textarea
                  id='codex-auth-json'
                  rows={8}
                  disabled={submitting}
                  value={authText}
                  onChange={(e) => setAuthText(e.target.value)}
                  className='font-mono text-xs'
                  placeholder='粘贴官方 Codex CLI 生成的 ~/.codex/auth.json 内容，或含 access_token / refresh_token 的 JSON'
                />
              </div>

              <div className='flex flex-wrap items-center justify-between gap-2 pt-1'>
                <span className='text-xs text-muted-foreground'>
                  支持标准 Codex CLI `auth.json`、`tokens.access_token/refresh_token`
                  或扁平 OAuth JSON。
                </span>
                <Button
                  type='button'
                  loading={submitting}
                  disabled={!authText.trim() || submitting}
                  onClick={() => void handleSingleSubmit()}
                >
                  保存 Codex 账号
                </Button>
              </div>
            </div>
          ) : (
            <div className='space-y-3 border-t pt-4'>
              <div className='flex flex-wrap items-center justify-between gap-2'>
                <Label htmlFor='codex-batch-json'>
                  批量账号 JSON（数组、多行 JSONL 或多选文件）
                </Label>
                <div className='flex items-center gap-2'>
                  {batchEntries.length > 0 ? (
                    <Badge variant='secondary' className='font-normal'>
                      已解析 {batchEntries.length} 个账号
                    </Badge>
                  ) : null}
                  <input
                    ref={batchFileRef}
                    type='file'
                    multiple
                    accept='application/json,.json,.jsonl'
                    className='hidden'
                    onChange={(e) => {
                      void onPickBatchFiles(e.target.files)
                      e.target.value = ''
                    }}
                  />
                  <Button
                    type='button'
                    size='sm'
                    variant='outline'
                    disabled={submitting}
                    onClick={() => batchFileRef.current?.click()}
                  >
                    <FileJson className='size-3.5' />
                    多选 auth.json 文件
                  </Button>
                </div>
              </div>
              <Textarea
                id='codex-batch-json'
                rows={9}
                disabled={submitting}
                value={batchText}
                onChange={(e) => setBatchText(e.target.value)}
                className='font-mono text-xs'
                placeholder='支持 JSON 数组 [{...}, {...}]，或每行一个 auth.json 对象'
              />
              <div className='flex flex-wrap items-center justify-between gap-2 pt-1'>
                <span className='text-xs text-muted-foreground'>
                  所有条目统一绑定当前选择的出口，并自动启动与探测额度。
                </span>
                <Button
                  type='button'
                  loading={submitting}
                  disabled={!batchEntries.length || submitting}
                  onClick={() => void handleBatchSubmit()}
                >
                  批量保存（{batchEntries.length}）
                </Button>
              </div>
            </div>
          )}
        </CardContent>
      </Card>

      {outcomes.length > 0 ? (
        <Card className='shadow-none'>
          <CardHeader className='pb-2'>
            <div className='flex items-center justify-between gap-2'>
              <CardTitle className='text-sm'>添加结果</CardTitle>
              <Button asChild size='sm' variant='outline'>
                <Link to='/vm'>前往 Codex 账号列表</Link>
              </Button>
            </div>
          </CardHeader>
          <CardContent className='space-y-2'>
            {outcomes.map((item, index) => (
              <div
                key={`${item.label}-${index}`}
                className='flex flex-wrap items-center justify-between gap-2 rounded-md border px-3 py-2 text-xs'
              >
                <div className='flex items-center gap-2'>
                  {item.ok ? (
                    <CheckCircle2 className='size-4 text-[color:var(--status-ok)]' />
                  ) : (
                    <XCircle className='size-4 text-destructive' />
                  )}
                  <span className='font-medium'>
                    {item.email || item.label}
                  </span>
                  {item.vmId ? (
                    <Badge variant='outline' className='font-mono text-[11px]'>
                      {item.vmId}
                    </Badge>
                  ) : null}
                </div>
                <span
                  className={
                    item.ok ? 'text-muted-foreground' : 'text-destructive'
                  }
                >
                  {item.ok
                    ? proxyId === LOCAL_PROXY_VALUE
                      ? '已就绪 · 本机直连'
                      : `已就绪 · ${proxyId}`
                    : item.error || '添加失败'}
                </span>
              </div>
            ))}
          </CardContent>
        </Card>
      ) : null}
    </div>
  )
}
