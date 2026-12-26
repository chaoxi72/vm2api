import { useMemo, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Check, Copy, RefreshCw, Settings2, Terminal } from 'lucide-react'
import { toast } from 'sonner'
import { api } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { useAuthStore } from '@/stores/auth-store'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { PageHeader } from '@/components/page-header'
import { meQueryOptions } from '@/features/auth/queries'
import { apiKeysQueryOptions } from '@/features/keys/queries'

type RemoteReleaseInfo = {
  version: string
  tag_name: string
  asset_name: string
  size_bytes: number
  download_url: string
  published_at: string
}

export type CodexClientStatus = {
  ok: boolean
  platform: string
  ready: boolean
  auto_sync_enabled: boolean
  version?: string | null
  tag_name?: string | null
  filename?: string
  asset_name?: string | null
  size_bytes: number
  sha256?: string | null
  published_at?: string | null
  synced_at?: string | null
  download_url: string
  install_ps1_url: string
  latest_json_url: string
  install_cmd: string
  install_ps_cmd?: string
  install_cmd_bat?: string
  syncing: boolean
  phase?: string
  target_version?: string | null
  downloaded_bytes: number
  total_bytes: number
  percent: number
  last_error?: string | null
  last_checked_at_ms?: number
  latest_remote?: RemoteReleaseInfo | null
  latest_remote_version?: string | null
  update_available: boolean
}

const CODEX_CLIENT_STATUS_KEY = [
  'panel',
  'codex-client',
  'status',
] as const

function fmtBytes(bytes: number | null | undefined): string {
  const n = Number(bytes || 0)
  if (!Number.isFinite(n) || n <= 0) return '—'
  if (n >= 1024 * 1024 * 1024)
    return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${n} B`
}

export function DownloadsPage() {
  const qc = useQueryClient()
  const meQ = useQuery(meQueryOptions())
  const storeMe = useAuthStore((s) => s.me)
  const me = meQ.data ?? storeMe
  const isAdmin = me?.role === 'admin'

  const [selectedModel, setSelectedModel] = useState('')
  const [customProxy, setCustomProxy] = useState('')
  const [showProxy, setShowProxy] = useState(false)
  const [copiedId, setCopiedId] = useState<'ps' | 'cmd' | null>(null)

  const statusQ = useQuery({
    queryKey: CODEX_CLIENT_STATUS_KEY,
    queryFn: () => api<CodexClientStatus>('/api/panel/codex-client/status'),
    refetchInterval: (q) => (q.state.data?.syncing ? 1500 : false),
  })

  const keysQ = useQuery({
    ...apiKeysQueryOptions(),
    enabled: !isAdmin && me?.role === 'user',
  })

  const checkMut = useMutation({
    mutationFn: () =>
      api<CodexClientStatus>('/api/panel/codex-client/status?check=1&force=1'),
    onSuccess: (data) => {
      qc.setQueryData(CODEX_CLIENT_STATUS_KEY, data)
      if (data.last_error) {
        toast.error(`检测失败：${data.last_error}`)
      } else if (data.update_available && data.latest_remote_version) {
        toast.info(
          `发现官方最新版 v${data.latest_remote_version}，可点击「同步最新版」更新`
        )
      } else if (data.latest_remote_version) {
        toast.success(`已是最新版本 v${data.latest_remote_version}`)
      } else {
        toast.success('已刷新状态')
      }
    },
    onError: (err: Error) => toast.error(err.message || '检测失败'),
  })

  const syncMut = useMutation({
    mutationFn: (force: boolean) =>
      api<{ ok?: boolean; status?: string; version?: string }>(
        '/api/panel/codex-client/sync',
        {
          method: 'POST',
          body: JSON.stringify({
            force,
            ...(customProxy.trim() ? { proxy_url: customProxy.trim() } : {}),
          }),
        }
      ),
    onSuccess: (res) => {
      void qc.invalidateQueries({ queryKey: CODEX_CLIENT_STATUS_KEY })
      if (res.status === 'up_to_date') {
        toast.success(`当前缓存已是最新版 v${res.version ?? ''}`)
      } else if (res.status === 'already_syncing') {
        toast.info('正在同步中，请稍候')
      } else {
        toast.success(`已开始同步 Codex v${res.version ?? ''}`)
      }
    },
    onError: (err: Error) => toast.error(err.message || '同步失败'),
  })

  const st = statusQ.data
  const origin = useMemo(() => {
    if (typeof window !== 'undefined' && window.location?.origin) {
      return window.location.origin.replace(/\/$/, '')
    }
    return 'http://127.0.0.1:8787'
  }, [])

  const assignedModels = useMemo(() => {
    if (isAdmin) return []
    const keys = keysQ.data?.keys ?? []
    const activeKey =
      keys.find((k) => k.status === 'active') ?? keys[0] ?? null
    const raw = activeKey?.allowed_models
    if (!Array.isArray(raw)) return []
    const seen = new Set<string>()
    const list: string[] = []
    for (const item of raw) {
      const m = typeof item === 'string' ? item.trim() : ''
      if (!m || m.includes('*') || seen.has(m)) continue
      seen.add(m)
      list.push(m)
    }
    return list
  }, [keysQ.data?.keys, isAdmin])

  const effectiveModel = useMemo(() => {
    if (assignedModels.length === 0) return ''
    if (selectedModel && assignedModels.includes(selectedModel)) {
      return selectedModel
    }
    return assignedModels[0]
  }, [assignedModels, selectedModel])

  const installScriptUrl = useMemo(() => {
    const base =
      st?.install_ps1_url || `${origin}/downloads/codex/windows/install.ps1`
    if (!effectiveModel) return base
    const sep = base.includes('?') ? '&' : '?'
    return `${base}${sep}${new URLSearchParams({ model: effectiveModel }).toString()}`
  }, [st?.install_ps1_url, origin, effectiveModel])

  const psCommand =
    !effectiveModel && st?.install_ps_cmd
      ? st.install_ps_cmd
      : `irm '${installScriptUrl}' | iex`

  const cmdCommand =
    !effectiveModel && st?.install_cmd_bat
      ? st.install_cmd_bat
      : `powershell -NoProfile -ExecutionPolicy Bypass -Command "irm '${installScriptUrl}' | iex"`

  async function handleCopy(id: 'ps' | 'cmd', text: string, label: string) {
    const ok = await copyText(text)
    if (ok) {
      setCopiedId(id)
      toast.success(`已复制 ${label} 命令`)
      globalThis.setTimeout(() => {
        setCopiedId((prev) => (prev === id ? null : prev))
      }, 1800)
    } else {
      toast.error('复制失败，请手动选中复制')
    }
  }

  const headerExtra = isAdmin ? (
    <>
      {st?.ready && st.version ? (
        <Badge variant='secondary' className='font-mono'>
          v{st.version}
        </Badge>
      ) : (
        <Badge variant='outline'>未同步</Badge>
      )}
      {st?.update_available && st.latest_remote_version ? (
        <Badge className='bg-amber-500/15 text-amber-600 hover:bg-amber-500/20 dark:text-amber-400'>
          新版 v{st.latest_remote_version}
        </Badge>
      ) : null}
      <Button
        type='button'
        size='sm'
        variant='outline'
        disabled={checkMut.isPending || Boolean(st?.syncing)}
        onClick={() => checkMut.mutate()}
      >
        <RefreshCw
          className={`mr-1.5 size-3.5 ${checkMut.isPending ? 'animate-spin' : ''}`}
          aria-hidden
        />
        检测更新
      </Button>
      <Button
        type='button'
        size='sm'
        variant={st?.ready && !st?.update_available ? 'outline' : 'default'}
        disabled={syncMut.isPending || Boolean(st?.syncing)}
        onClick={() => syncMut.mutate(false)}
      >
        <RefreshCw
          className={`mr-1.5 size-3.5 ${st?.syncing || syncMut.isPending ? 'animate-spin' : ''}`}
          aria-hidden
        />
        {st?.syncing ? '同步中...' : '同步最新版'}
      </Button>
      <Button
        type='button'
        size='sm'
        variant={showProxy ? 'secondary' : 'ghost'}
        aria-label='同步代理设置'
        title='同步代理设置'
        onClick={() => setShowProxy((prev) => !prev)}
      >
        <Settings2 className='size-3.5' aria-hidden />
      </Button>
    </>
  ) : st?.ready && st.version ? (
    <Badge variant='secondary' className='font-mono'>
      v{st.version}
    </Badge>
  ) : null

  return (
    <PageHeader
      title='客户端下载'
      description='通过 PowerShell 或 CMD 一键下载安装 Codex 客户端'
      extra={headerExtra}
    >
      <div className='space-y-4'>
        {st?.syncing ? (
          <div className='space-y-2 rounded-lg border bg-muted/30 p-3'>
            <div className='flex items-center justify-between text-xs'>
              <span className='font-medium'>
                正在同步 Codex{' '}
                {st.target_version ? `v${st.target_version}` : '最新版'}...
              </span>
              <span className='font-mono text-muted-foreground tabular-nums'>
                {fmtBytes(st.downloaded_bytes)} / {fmtBytes(st.total_bytes)} ·{' '}
                {st.percent.toFixed(1)}%
              </span>
            </div>
            <div className='h-2 w-full overflow-hidden rounded-full bg-muted'>
              <div
                className='h-full bg-primary transition-all duration-300'
                style={{ width: `${Math.min(100, Math.max(2, st.percent))}%` }}
              />
            </div>
          </div>
        ) : null}

        {st?.last_error ? (
          <div className='rounded-lg border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive'>
            最近同步/检测错误：{st.last_error}
          </div>
        ) : null}

        {!isAdmin && st && !st.ready && !st.syncing ? (
          <div className='rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300'>
            管理员尚未同步 Codex 客户端，请联系管理员同步后再执行安装命令。
          </div>
        ) : null}

        {isAdmin && showProxy ? (
          <div className='flex flex-wrap items-center gap-2 rounded-lg border bg-muted/20 p-3'>
            <span className='text-xs text-muted-foreground'>同步代理：</span>
            <Input
              aria-label='同步代理地址'
              value={customProxy}
              onChange={(e) => setCustomProxy(e.target.value)}
              placeholder='可选，如 http://127.0.0.1:17890 或 socks5://127.0.0.1:1080（留空自动）'
              className='h-8 min-w-[260px] flex-1 font-mono text-xs'
            />
          </div>
        ) : null}

        <Card className='shadow-none'>
          <CardHeader className='flex flex-row flex-wrap items-center justify-between gap-2'>
            <div className='flex items-center gap-2'>
              <Terminal className='size-4 text-primary' aria-hidden />
              <CardTitle className='text-base'>Codex 客户端一键安装</CardTitle>
            </div>
            {assignedModels.length === 1 ? (
              <Badge variant='outline' className='font-mono text-xs'>
                模型：{effectiveModel}
              </Badge>
            ) : assignedModels.length > 1 ? (
              <div className='flex items-center gap-2'>
                <span className='text-xs text-muted-foreground'>模型</span>
                <Select value={effectiveModel} onValueChange={setSelectedModel}>
                  <SelectTrigger
                    size='sm'
                    aria-label='选择已分配模型'
                    className='h-7 font-mono text-xs'
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {assignedModels.map((model) => (
                      <SelectItem
                        key={model}
                        value={model}
                        className='font-mono text-xs'
                      >
                        {model}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
            ) : null}
          </CardHeader>

          <CardContent className='space-y-4'>
            <div className='space-y-1.5'>
              <div className='flex items-center justify-between gap-2'>
                <span className='text-sm font-medium'>PowerShell</span>
                <Button
                  type='button'
                  size='sm'
                  variant='outline'
                  className='h-7 gap-1.5 text-xs'
                  aria-label='复制 PowerShell 命令'
                  onClick={() =>
                    void handleCopy('ps', psCommand, 'PowerShell')
                  }
                >
                  {copiedId === 'ps' ? (
                    <Check className='size-3.5' aria-hidden />
                  ) : (
                    <Copy className='size-3.5' aria-hidden />
                  )}
                  {copiedId === 'ps' ? '已复制' : '复制'}
                </Button>
              </div>
              <pre className='overflow-x-auto rounded-lg border bg-muted/40 p-3 font-mono text-xs select-all'>
                {psCommand}
              </pre>
            </div>

            <div className='space-y-1.5'>
              <div className='flex items-center justify-between gap-2'>
                <span className='text-sm font-medium'>CMD</span>
                <Button
                  type='button'
                  size='sm'
                  variant='outline'
                  className='h-7 gap-1.5 text-xs'
                  aria-label='复制 CMD 命令'
                  onClick={() => void handleCopy('cmd', cmdCommand, 'CMD')}
                >
                  {copiedId === 'cmd' ? (
                    <Check className='size-3.5' aria-hidden />
                  ) : (
                    <Copy className='size-3.5' aria-hidden />
                  )}
                  {copiedId === 'cmd' ? '已复制' : '复制'}
                </Button>
              </div>
              <pre className='overflow-x-auto rounded-lg border bg-muted/40 p-3 font-mono text-xs select-all'>
                {cmdCommand}
              </pre>
            </div>

            <p className='text-xs text-muted-foreground'>
              安装完成后新开终端运行{' '}
              <code className='rounded bg-muted px-1 py-0.5 font-mono text-foreground'>
                codex
              </code>
              ，后续更新运行{' '}
              <code className='rounded bg-muted px-1 py-0.5 font-mono text-foreground'>
                codex-update
              </code>
              。
            </p>
          </CardContent>
        </Card>
      </div>
    </PageHeader>
  )
}
