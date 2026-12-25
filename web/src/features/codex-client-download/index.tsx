import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Download, Loader2, Terminal } from 'lucide-react'
import { api, panelFetch } from '@/lib/api'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Button } from '@/components/ui/button'

type CodexPlatform = {
  id: string
  label: string
  available: boolean
}

type CodexClientStatus = {
  product: 'codex'
  version: string
  platforms: CodexPlatform[]
}

const queryKey = ['panel', 'codex-client'] as const

function downloadBlob(blob: Blob, filename: string) {
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = filename
  anchor.rel = 'noreferrer'
  anchor.click()
  window.setTimeout(() => URL.revokeObjectURL(url), 60_000)
}

export function CodexClientDownloadCard() {
  const status = useQuery({
    queryKey,
    queryFn: () => api<CodexClientStatus>('/api/panel/codex-client'),
    staleTime: 60_000,
    retry: false,
  })
  const [pending, setPending] = useState<string | null>(null)
  const [error, setError] = useState('')

  async function download(platform: CodexPlatform) {
    if (!platform.available || pending) return
    setPending(platform.id)
    setError('')
    try {
      const response = await panelFetch('/api/panel/codex-client/download', {
        method: 'POST',
        body: JSON.stringify({ platform: platform.id }),
      })
      if (!response.ok) {
        const body = (await response.json().catch(() => null)) as
          | { error?: { message?: string } }
          | null
        throw new Error(body?.error?.message || `下载失败（${response.status}）`)
      }
      const blob = await response.blob()
      const version = status.data?.version || 'managed'
      downloadBlob(blob, `codex-${platform.id}-${version}.tar.gz`)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : '下载失败，请稍后重试')
    } finally {
      setPending(null)
    }
  }

  return (
    <Card className='shadow-none'>
      <CardHeader className='gap-2'>
        <CardTitle className='flex items-center gap-2 text-base'>
          <Terminal className='size-4' aria-hidden='true' />
          CLIProxyApi Codex 客户端
        </CardTitle>
        <CardDescription>
          下载已连接服务端、带用户权限配置的排队版 Codex。API Key 已写入本地配置，不在网页中显示。
        </CardDescription>
      </CardHeader>
      <CardContent className='space-y-3'>
        {status.isPending ? (
          <p className='text-sm text-muted-foreground'>正在检查可用版本…</p>
        ) : status.isError ? (
          <p className='text-sm text-muted-foreground'>当前服务未配置 Codex 下载包。</p>
        ) : (
          <>
            <div className='flex flex-wrap gap-2'>
              {status.data?.platforms.map((platform) => (
                <Button
                  key={platform.id}
                  type='button'
                  variant={platform.available ? 'default' : 'outline'}
                  disabled={!platform.available || pending !== null}
                  onClick={() => void download(platform)}
                >
                  {pending === platform.id ? (
                    <Loader2 className='size-4 animate-spin' aria-hidden='true' />
                  ) : (
                    <Download className='size-4' aria-hidden='true' />
                  )}
                  {platform.available ? `下载 ${platform.label}` : `${platform.label} 未配置`}
                </Button>
              ))}
            </div>
          </>
        )}
        {error ? <p className='text-sm text-destructive'>{error}</p> : null}
      </CardContent>
    </Card>
  )
}
