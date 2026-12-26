import { useMemo, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Check,
  Copy,
  Download,
  MonitorDown,
  RefreshCw,
  ShieldCheck,
  Terminal,
} from 'lucide-react'
import { toast } from 'sonner'
import { api } from '@/lib/api'
import { useAuthStore } from '@/stores/auth-store'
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
import { PageHeader } from '@/components/page-header'

type RemoteReleaseInfo = {
  version: string
  tag_name: string
  asset_name: string
  size_bytes: number
  download_url: string
  published_at: string
}

type CodexClientStatus = {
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

const CODEX_CLIENT_STATUS_KEY = ['panel', 'codex-client', 'status'] as const

function fmtBytes(bytes: number | null | undefined): string {
  const n = Number(bytes || 0)
  if (!Number.isFinite(n) || n <= 0) return '—'
  if (n >= 1024 * 1024 * 1024) return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${n} B`
}

function fmtIso(iso: string | null | undefined): string {
  if (!iso) return '—'
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return iso
  return d.toLocaleString()
}

export function DownloadsPage() {
  const qc = useQueryClient()
  const me = useAuthStore((s) => s.me)
  const isAdmin = me?.role === 'admin'

  const [presetKey, setPresetKey] = useState('')
  const [defaultModel, setDefaultModel] = useState('gpt-6.2-sol')
  const [customProxy, setCustomProxy] = useState('')
  const [copiedId, setCopiedId] = useState<string | null>(null)

  const statusQ = useQuery({
    queryKey: CODEX_CLIENT_STATUS_KEY,
    queryFn: () => api<CodexClientStatus>('/api/panel/codex-client/status'),
    refetchInterval: (q) => (q.state.data?.syncing ? 1500 : false),
  })

  const checkMut = useMutation({
    mutationFn: () =>
      api<CodexClientStatus>(
        '/api/panel/codex-client/status?check=1&force=1'
      ),
    onSuccess: (data) => {
      qc.setQueryData(CODEX_CLIENT_STATUS_KEY, data)
      if (data.last_error) {
        toast.error(`检测失败：${data.last_error}`)
      } else if (data.update_available && data.latest_remote_version) {
        toast.info(
          `发现官方最新版 v${data.latest_remote_version}，可点击「同步最新版」下载到本服务器`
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
        toast.success(`已开始同步 Codex Windows v${res.version ?? ''}`)
      }
    },
    onError: (err: Error) => toast.error(err.message || '同步失败'),
  })

  const st = statusQ.data
  const origin = useMemo(() => {
    if (typeof window !== 'undefined' && window.location?.origin) {
      return window.location.origin
    }
    return 'http://127.0.0.1:8787'
  }, [])

  const downloadUrl = st?.download_url || `${origin}/downloads/codex/windows/codex-windows-x64.zip`

  const installScriptUrl = useMemo(() => {
    const base = st?.install_ps1_url || `${origin}/downloads/codex/windows/install.ps1`
    const params = new URLSearchParams()
    const m = defaultModel.trim()
    if (m && m !== 'gpt-6.2-sol') params.set('model', m)
    const k = presetKey.trim()
    if (k) params.set('key', k)
    const qs = params.toString()
    return qs ? `${base}?${qs}` : base
  }, [st?.install_ps1_url, origin, defaultModel, presetKey])

  const installCommand = `irm '${installScriptUrl}' | iex`

  const manualConfigToml = useMemo(
    () =>
      [
        `model = "${defaultModel.trim() || 'gpt-6.2-sol'}"`,
        `model_provider = "intranet_codex"`,
        `check_for_update_on_startup = false`,
        `model_reasoning_effort = "medium"`,
        ``,
        `[model_providers.intranet_codex]`,
        `name = "Intranet Codex Gateway"`,
        `base_url = "${origin}/v1"`,
        `wire_api = "responses"`,
        `env_key = "OPENAI_API_KEY"`,
      ].join('\n'),
    [defaultModel, origin]
  )

  async function copyText(id: string, text: string, label: string) {
    try {
      await navigator.clipboard.writeText(text)
      setCopiedId(id)
      toast.success(`已复制${label}`)
      window.setTimeout(() => {
        setCopiedId((prev) => (prev === id ? null : prev))
      }, 1800)
    } catch {
      toast.error('复制失败，请手动选中复制')
    }
  }

  return (
    <PageHeader
      title='客户端下载'
      description='面向内网断网 Windows 电脑的 Codex CLI 离线安装包分发、一键配置与版本自动检测同步'
    >
      <div className='space-y-4'>
        <Card className='shadow-none'>
          <CardHeader className='flex flex-row flex-wrap items-start justify-between gap-3'>
            <div className='space-y-1'>
              <div className='flex flex-wrap items-center gap-2'>
                <MonitorDown className='size-4 text-primary' aria-hidden />
                <CardTitle className='text-base'>
                  Codex Windows 离线包（x86_64）
                </CardTitle>
                {st?.ready && st.version ? (
                  <Badge variant='secondary' className='font-mono'>
                    v{st.version}
                  </Badge>
                ) : (
                  <Badge variant='outline'>尚未同步离线包</Badge>
                )}
                {st?.update_available && st.latest_remote_version ? (
                  <Badge className='bg-amber-500/15 text-amber-600 hover:bg-amber-500/20 dark:text-amber-400'>
                    发现新版 v{st.latest_remote_version}
                  </Badge>
                ) : st?.ready && st.latest_remote_version ? (
                  <Badge className='bg-emerald-500/15 text-emerald-600 hover:bg-emerald-500/20 dark:text-emerald-400'>
                    已是最新
                  </Badge>
                ) : null}
              </div>
              <CardDescription>
                由当前服务器统一联网拉取官方 Windows 单文件离线包并缓存在本地；内网电脑零外网依赖，直接从本服务器下载与升级。
              </CardDescription>
            </div>
            <div className='flex flex-wrap items-center gap-2'>
              {st?.ready ? (
                <Button asChild size='sm'>
                  <a href={downloadUrl} download={st.filename || 'codex-windows-x64.zip'}>
                    <Download className='mr-1.5 size-3.5' />
                    下载 Windows 离线包 (.zip)
                  </a>
                </Button>
              ) : (
                <Button size='sm' disabled>
                  <Download className='mr-1.5 size-3.5' />
                  请先同步离线包
                </Button>
              )}
              {isAdmin ? (
                <>
                  <Button
                    size='sm'
                    variant='outline'
                    disabled={checkMut.isPending || Boolean(st?.syncing)}
                    onClick={() => checkMut.mutate()}
                  >
                    <RefreshCw
                      className={`mr-1.5 size-3.5 ${checkMut.isPending ? 'animate-spin' : ''}`}
                    />
                    检测最新版
                  </Button>
                  <Button
                    size='sm'
                    variant={st?.ready && !st?.update_available ? 'outline' : 'default'}
                    disabled={syncMut.isPending || Boolean(st?.syncing)}
                    onClick={() => syncMut.mutate(!st?.ready || Boolean(st?.update_available))}
                  >
                    <RefreshCw
                      className={`mr-1.5 size-3.5 ${st?.syncing || syncMut.isPending ? 'animate-spin' : ''}`}
                    />
                    {st?.syncing
                      ? '正在同步...'
                      : st?.update_available
                        ? `同步 v${st.latest_remote_version}`
                        : st?.ready
                          ? '重新同步'
                          : '立即同步最新版'}
                  </Button>
                </>
              ) : null}
            </div>
          </CardHeader>

          <CardContent className='space-y-4'>
            {st?.syncing ? (
              <div className='space-y-2 rounded-lg border bg-muted/30 p-3'>
                <div className='flex items-center justify-between text-xs'>
                  <span className='font-medium'>
                    正在从 GitHub 拉取 Codex Windows{' '}
                    {st.target_version ? `v${st.target_version}` : '最新版'}...
                  </span>
                  <span className='font-mono tabular-nums text-muted-foreground'>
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

            <div className='grid gap-3 text-xs sm:grid-cols-2 lg:grid-cols-4'>
              <div className='rounded-lg border bg-muted/20 p-3'>
                <div className='text-muted-foreground'>本地缓存版本</div>
                <div className='mt-1 font-mono text-sm font-medium'>
                  {st?.version ? `v${st.version}` : '未缓存'}
                </div>
                <div className='mt-0.5 text-[11px] text-muted-foreground'>
                  远端最新：{st?.latest_remote_version ? `v${st.latest_remote_version}` : '未检测'}
                </div>
              </div>
              <div className='rounded-lg border bg-muted/20 p-3'>
                <div className='text-muted-foreground'>离线包大小</div>
                <div className='mt-1 font-mono text-sm font-medium tabular-nums'>
                  {fmtBytes(st?.size_bytes)}
                </div>
                <div className='mt-0.5 truncate text-[11px] text-muted-foreground'>
                  {st?.filename || 'codex-windows-x64.zip'}
                </div>
              </div>
              <div className='rounded-lg border bg-muted/20 p-3'>
                <div className='text-muted-foreground'>最近同步时间</div>
                <div className='mt-1 text-sm font-medium'>
                  {fmtIso(st?.synced_at)}
                </div>
                <div className='mt-0.5 text-[11px] text-muted-foreground'>
                  自动更新检测：{st?.auto_sync_enabled ? '已开启（每 6h + 按需）' : '已关闭'}
                </div>
              </div>
              <div className='rounded-lg border bg-muted/20 p-3'>
                <div className='flex items-center justify-between text-muted-foreground'>
                  <span>SHA256 校验</span>
                  {st?.sha256 ? (
                    <button
                      type='button'
                      className='inline-flex items-center gap-1 text-[11px] text-primary hover:underline'
                      onClick={() => copyText('sha', st.sha256 || '', 'SHA256')}
                    >
                      {copiedId === 'sha' ? (
                        <Check className='size-3' />
                      ) : (
                        <Copy className='size-3' />
                      )}
                      复制
                    </button>
                  ) : null}
                </div>
                <div
                  className='mt-1 truncate font-mono text-xs'
                  title={st?.sha256 || ''}
                >
                  {st?.sha256 || '—'}
                </div>
                <div className='mt-0.5 flex items-center gap-1 text-[11px] text-muted-foreground'>
                  <ShieldCheck className='size-3 text-emerald-500' />
                  安装脚本自动校验完整性
                </div>
              </div>
            </div>

            {isAdmin ? (
              <div className='flex flex-wrap items-end gap-2 border-t pt-3'>
                <div className='min-w-[260px] flex-1 space-y-1'>
                  <Label htmlFor='sync-proxy-url' className='text-xs text-muted-foreground'>
                    可选：同步 GitHub 代理地址（留空则自动复用代理池中可用代理或直连）
                  </Label>
                  <Input
                    id='sync-proxy-url'
                    value={customProxy}
                    onChange={(e) => setCustomProxy(e.target.value)}
                    placeholder='例如 http://127.0.0.1:17890 或 socks5://127.0.0.1:1080（留空自动）'
                    className='h-8 font-mono text-xs'
                  />
                </div>
              </div>
            ) : null}
          </CardContent>
        </Card>

        <Card className='shadow-none'>
          <CardHeader>
            <div className='flex items-center gap-2'>
              <Terminal className='size-4 text-primary' aria-hidden />
              <CardTitle className='text-base'>
                Windows 内网电脑一键安装 / 更新（PowerShell）
              </CardTitle>
            </div>
            <CardDescription>
              在完全断网的 Windows 10 / 11 电脑打开 PowerShell，粘贴下面的一行命令即可自动完成下载、SHA256 校验、写入 PATH、生成离线 config.toml 与更新命令{' '}
              <code className='rounded bg-muted px-1 py-0.5 font-mono text-[11px]'>
                codex-update
              </code>
              。
            </CardDescription>
          </CardHeader>
          <CardContent className='space-y-4'>
            <div className='grid gap-3 sm:grid-cols-2'>
              <div className='space-y-1'>
                <Label htmlFor='win-default-model' className='text-xs'>
                  默认模型
                </Label>
                <Input
                  id='win-default-model'
                  value={defaultModel}
                  onChange={(e) => setDefaultModel(e.target.value)}
                  className='h-8 font-mono text-xs'
                />
              </div>
              <div className='space-y-1'>
                <Label htmlFor='win-preset-key' className='text-xs'>
                  预设 API Key（可选，留空则在安装时提示粘贴）
                </Label>
                <Input
                  id='win-preset-key'
                  value={presetKey}
                  onChange={(e) => setPresetKey(e.target.value)}
                  placeholder='sk-vm-...'
                  className='h-8 font-mono text-xs'
                />
              </div>
            </div>

            <div className='space-y-2'>
              <div className='flex items-center justify-between'>
                <span className='text-xs font-medium text-muted-foreground'>
                  PowerShell 一键安装命令
                </span>
                <div className='flex items-center gap-2'>
                  <Button
                    size='sm'
                    variant='outline'
                    className='h-7 text-xs'
                    asChild
                  >
                    <a href={installScriptUrl} download='install.ps1'>
                      下载 install.ps1
                    </a>
                  </Button>
                  <Button
                    size='sm'
                    className='h-7 text-xs'
                    onClick={() => copyText('ps1-cmd', installCommand, '安装命令')}
                  >
                    {copiedId === 'ps1-cmd' ? (
                      <Check className='mr-1 size-3' />
                    ) : (
                      <Copy className='mr-1 size-3' />
                    )}
                    复制命令
                  </Button>
                </div>
              </div>
              <pre className='overflow-x-auto rounded-lg border bg-muted/40 p-3 font-mono text-xs select-all'>
                {installCommand}
              </pre>
            </div>

            <div className='rounded-lg border bg-muted/20 p-3 text-xs leading-relaxed text-muted-foreground'>
              <div className='font-medium text-foreground'>后续升级方式：</div>
              <p className='mt-1'>
                当服务器检测到官方新版本并同步完成后，内网 Windows 电脑无需重新配置，只需在 CMD 或 PowerShell 运行{' '}
                <code className='rounded bg-muted px-1.5 py-0.5 font-mono text-foreground'>
                  codex-update
                </code>{' '}
                即可自动从本服务器校验并热更新到最新版。
              </p>
            </div>
          </CardContent>
        </Card>

        <Card className='shadow-none'>
          <CardHeader className='flex flex-row items-center justify-between gap-2'>
            <div>
              <CardTitle className='text-base'>
                手动离线配置参考（%USERPROFILE%\.codex\config.toml）
              </CardTitle>
              <CardDescription>
                如果你选择直接下载 .zip 手动解压，将以下内容写入用户目录下的 .codex\config.toml 并设置环境变量 OPENAI_API_KEY 即可。
              </CardDescription>
            </div>
            <Button
              size='sm'
              variant='outline'
              onClick={() => copyText('toml', manualConfigToml, 'config.toml')}
            >
              {copiedId === 'toml' ? (
                <Check className='mr-1 size-3.5' />
              ) : (
                <Copy className='mr-1 size-3.5' />
              )}
              复制配置
            </Button>
          </CardHeader>
          <CardContent>
            <pre className='overflow-x-auto rounded-lg border bg-muted/40 p-3 font-mono text-xs'>
              {manualConfigToml}
            </pre>
          </CardContent>
        </Card>
      </div>
    </PageHeader>
  )
}
