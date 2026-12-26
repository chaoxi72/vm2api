import { useMemo, useState } from 'react'
import type { ApiKeyItem } from '@/types/panel-keys'
import { Check, Copy, Gauge, Terminal } from 'lucide-react'
import { toast } from 'sonner'
import { copyText } from '@/lib/clipboard'
import { fmtNum } from '@/lib/format'
import { apiBase } from '@/lib/session'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from '@/components/ui/card'

function resolveGatewayBaseUrl(): string {
  if (typeof window === 'undefined' || typeof location === 'undefined') {
    return 'http://127.0.0.1:8787/v1'
  }
  const configured = apiBase().trim().replace(/\/$/, '')
  if (configured) return `${configured}/v1`
  if (window.location?.origin) {
    return `${window.location.origin.replace(/\/$/, '')}/v1`
  }
  return 'http://127.0.0.1:8787/v1'
}

export function CodexConnectCard({
  keys,
  defaultConcurrency,
}: {
  keys: readonly ApiKeyItem[]
  defaultConcurrency?: number
}) {
  const [copied, setCopied] = useState<'url' | 'config' | null>(null)
  const baseUrl = useMemo(() => resolveGatewayBaseUrl(), [])
  const activeKey = useMemo(
    () => keys.find((k) => k.status === 'active') ?? keys[0] ?? null,
    [keys]
  )

  const configSnippet = useMemo(
    () =>
      [
        '# ~/.codex/config.toml',
        'model_provider = "cliproxyapi"',
        '',
        '[model_providers.cliproxyapi]',
        'name = "CLIProxyApi"',
        `base_url = "${baseUrl}"`,
        'wire_api = "responses"',
        'env_key = "OPENAI_API_KEY"',
      ].join('\n'),
    [baseUrl]
  )

  async function handleCopy(kind: 'url' | 'config', text: string) {
    const ok = await copyText(text)
    if (ok) {
      setCopied(kind)
      toast.success('已复制到剪贴板')
      window.setTimeout(() => setCopied((prev) => (prev === kind ? null : prev)), 1500)
    } else {
      toast.error('复制失败，请手动选中复制')
    }
  }

  const maxConcurrency =
    activeKey?.max_concurrency && activeKey.max_concurrency > 0
      ? activeKey.max_concurrency
      : defaultConcurrency || 0
  const maxRpm = activeKey?.rpm ?? 0
  const maxTpm = activeKey?.tpm ?? 0
  const allowedModels = useMemo(
    () =>
      (activeKey?.allowed_models ?? []).map((m) => m.trim()).filter(Boolean),
    [activeKey]
  )

  return (
    <Card className='mb-4 shadow-none'>
      <CardHeader className='gap-2 pb-3'>
        <div className='flex flex-wrap items-center justify-between gap-2'>
          <CardTitle className='flex items-center gap-2 text-base'>
            <Terminal className='size-4' aria-hidden='true' />
            官方 Codex CLI 自助接入
          </CardTitle>
          <div className='flex flex-wrap items-center gap-1.5 text-xs'>
            <Badge variant='secondary' className='gap-1 font-normal'>
              <Gauge className='size-3' aria-hidden='true' />
              并发上限：{maxConcurrency > 0 ? maxConcurrency : '默认'}
            </Badge>
            <Badge variant='secondary' className='font-normal'>
              RPM：{maxRpm > 0 ? `${fmtNum(maxRpm)}/分` : '不限'}
            </Badge>
            <Badge variant='secondary' className='font-normal'>
              TPM：{maxTpm > 0 ? `${fmtNum(maxTpm)}/分` : '不限'}
            </Badge>
            {allowedModels.length === 0 ? (
              <Badge variant='secondary' className='font-normal'>
                模型：全部可用
              </Badge>
            ) : null}
          </div>
        </div>
        {allowedModels.length > 0 ? (
          <div
            className='flex flex-wrap items-center gap-1.5 text-xs'
            aria-label='可用模型'
          >
            <span className='text-muted-foreground'>可用模型：</span>
            {allowedModels.map((model) => (
              <Badge
                key={model}
                variant='outline'
                className='font-mono text-[11px] font-normal'
              >
                {model}
              </Badge>
            ))}
          </div>
        ) : null}
        <CardDescription>
          内网环境请前往「客户端下载」页，通过 PowerShell / CMD
          一键离线安装并自动配置官方 Codex CLI；如需手动配置，可复制下方网关地址与配置模板。高负载时网关按用户公平排队并平滑限流。
        </CardDescription>
      </CardHeader>
      <CardContent className='space-y-3 text-xs'>
        <div className='flex flex-wrap items-center justify-between gap-2 rounded-md border bg-muted/40 px-3 py-2'>
          <div className='min-w-0'>
            <span className='text-muted-foreground'>网关地址：</span>
            <code className='font-mono text-foreground break-all'>{baseUrl}</code>
          </div>
          <Button
            type='button'
            size='sm'
            variant='outline'
            className='h-7 gap-1.5'
            onClick={() => void handleCopy('url', baseUrl)}
          >
            {copied === 'url' ? (
              <Check className='size-3.5' aria-hidden='true' />
            ) : (
              <Copy className='size-3.5' aria-hidden='true' />
            )}
            复制地址
          </Button>
        </div>

        <div className='relative rounded-md border bg-muted/40'>
          <div className='flex items-center justify-between border-b px-3 py-1.5 text-muted-foreground'>
            <span>~/.codex/config.toml（环境变量设置 OPENAI_API_KEY 为下方密钥）</span>
            <Button
              type='button'
              size='sm'
              variant='ghost'
              className='h-6 gap-1 px-2 text-xs'
              onClick={() => void handleCopy('config', configSnippet)}
            >
              {copied === 'config' ? (
                <Check className='size-3' aria-hidden='true' />
              ) : (
                <Copy className='size-3' aria-hidden='true' />
              )}
              复制配置
            </Button>
          </div>
          <pre className='overflow-x-auto px-3 py-2.5 font-mono leading-relaxed text-foreground'>
            {configSnippet}
          </pre>
        </div>
      </CardContent>
    </Card>
  )
}
