import type { ComponentProps } from 'react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import type { ApiKeyItem } from '@/types/panel-keys'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const testState = vi.hoisted(() => {
  const storage = new Map<string, string>()
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
    clear: () => storage.clear(),
  })

  return {
    status: {
      ok: true,
      platform: 'windows-x86_64',
      ready: true,
      auto_sync_enabled: true,
      version: '0.180.0' as string | null,
      tag_name: 'rust-v0.180.0',
      filename: 'codex-0.180.0-windows-x64.zip',
      asset_name: 'codex-x86_64-pc-windows-msvc.exe.zip',
      size_bytes: 207801519,
      sha256: 'deadbeef',
      published_at: '2026-12-23T01:47:07Z',
      synced_at: '2026-12-26T00:00:00Z',
      download_url: 'http://10.0.0.5:8787/downloads/codex/windows/codex-windows-x64.zip',
      install_ps1_url: 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1',
      latest_json_url: 'http://10.0.0.5:8787/downloads/codex/windows/latest.json',
      install_cmd: "irm 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1' | iex",
      install_ps_cmd: "irm 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1' | iex",
      install_cmd_bat:
        'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm \'http://10.0.0.5:8787/downloads/codex/windows/install.ps1\' | iex"',
      syncing: false,
      phase: 'idle',
      target_version: null as string | null,
      downloaded_bytes: 0,
      total_bytes: 0,
      percent: 0,
      last_error: null as string | null,
      latest_remote_version: '0.180.0' as string | null,
      update_available: false,
    },
    me: { user: 'alice', role: 'user' as 'user' | 'admin' | 'super' },
    keys: [] as ApiKeyItem[],
    buttons: [] as Array<{
      label: string
      ariaLabel?: string
      onClick?: () => void
    }>,
    toastSuccess: vi.fn(),
    toastError: vi.fn(),
    toastInfo: vi.fn(),
  }
})

vi.mock('sonner', () => ({
  toast: {
    success: (...args: unknown[]) => testState.toastSuccess(...args),
    error: (...args: unknown[]) => testState.toastError(...args),
    info: (...args: unknown[]) => testState.toastInfo(...args),
  },
}))

vi.mock('@/components/ui/button', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/components/ui/button')>()
  const textOf = (node: unknown): string => {
    if (typeof node === 'string' || typeof node === 'number')
      return String(node)
    if (Array.isArray(node)) return node.map(textOf).join('')
    if (node && typeof node === 'object' && 'props' in node) {
      return textOf(
        (node as { props?: { children?: unknown } }).props?.children
      )
    }
    return ''
  }
  return {
    ...actual,
    Button: (props: ComponentProps<typeof actual.Button>) => {
      testState.buttons.push({
        label: textOf(props.children).trim(),
        ariaLabel: props['aria-label'],
        onClick: props.onClick as (() => void) | undefined,
      })
      return actual.Button(props)
    },
  }
})

vi.mock('@tanstack/react-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@tanstack/react-query')>()
  return {
    ...actual,
    useQuery: (opts: { queryKey: readonly unknown[] }) => {
      const key = opts.queryKey
      if (key[0] === 'panel' && key[1] === 'me') {
        return {
          data: testState.me,
          isLoading: false,
          error: null,
        }
      }
      if (key[0] === 'panel' && key[1] === 'codex-client' && key[2] === 'status') {
        return {
          data: testState.status,
          isLoading: false,
          error: null,
        }
      }
      if (key[0] === 'panel' && key[1] === 'api-keys') {
        return {
          data: { keys: testState.keys },
          isLoading: false,
          error: null,
        }
      }
      return {
        data: undefined,
        isLoading: false,
        error: null,
      }
    },
  }
})

import { useAuthStore } from '@/stores/auth-store'
import { DownloadsPage } from './index'

function renderDownloads(): string {
  testState.buttons = []
  return renderToStaticMarkup(
    <QueryClientProvider client={new QueryClient()}>
      <DownloadsPage />
    </QueryClientProvider>
  )
}

function decodeHtmlEntities(html: string): string {
  return html
    .replace(/&quot;/g, '"')
    .replace(/&#x27;/g, "'")
    .replace(/&amp;/g, '&')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
}

function stubClipboardDom({
  isSecureContext,
  origin,
  writeText,
  execCommandResult = true,
}: {
  isSecureContext: boolean
  origin: string
  writeText?: ReturnType<typeof vi.fn>
  execCommandResult?: boolean
}) {
  const copiedViaExec: string[] = []
  let mountedTextarea: {
    value: string
    style: Record<string, string>
    setAttribute: ReturnType<typeof vi.fn>
    focus: ReturnType<typeof vi.fn>
    select: ReturnType<typeof vi.fn>
    setSelectionRange: ReturnType<typeof vi.fn>
    remove: ReturnType<typeof vi.fn>
  } | null = null

  const execCommand = vi.fn((cmd: string) => {
    if (cmd === 'copy' && mountedTextarea) {
      copiedViaExec.push(mountedTextarea.value)
      return execCommandResult
    }
    return false
  })

  vi.stubGlobal('window', {
    isSecureContext,
    location: { origin },
    setTimeout: globalThis.setTimeout,
  })
  vi.stubGlobal('navigator', {
    clipboard: writeText ? { writeText } : undefined,
  })
  vi.stubGlobal('document', {
    title: '',
    activeElement: null,
    body: {
      appendChild: (el: typeof mountedTextarea) => {
        mountedTextarea = el
      },
    },
    createElement: (tag: string) => {
      expect(tag).toBe('textarea')
      return {
        value: '',
        style: {} as Record<string, string>,
        setAttribute: vi.fn(),
        focus: vi.fn(),
        select: vi.fn(),
        setSelectionRange: vi.fn(),
        remove: vi.fn(() => {
          mountedTextarea = null
        }),
      }
    },
    execCommand,
  })

  return { copiedViaExec, execCommand }
}

beforeEach(() => {
  testState.status = {
    ok: true,
    platform: 'windows-x86_64',
    ready: true,
    auto_sync_enabled: true,
    version: '0.180.0',
    tag_name: 'rust-v0.180.0',
    filename: 'codex-0.180.0-windows-x64.zip',
    asset_name: 'codex-x86_64-pc-windows-msvc.exe.zip',
    size_bytes: 207801519,
    sha256: 'deadbeef',
    published_at: '2026-12-23T01:47:07Z',
    synced_at: '2026-12-26T00:00:00Z',
    download_url: 'http://10.0.0.5:8787/downloads/codex/windows/codex-windows-x64.zip',
    install_ps1_url: 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1',
    latest_json_url: 'http://10.0.0.5:8787/downloads/codex/windows/latest.json',
    install_cmd: "irm 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1' | iex",
    install_ps_cmd: "irm 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1' | iex",
    install_cmd_bat:
      'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm \'http://10.0.0.5:8787/downloads/codex/windows/install.ps1\' | iex"',
    syncing: false,
    phase: 'idle',
    target_version: null,
    downloaded_bytes: 0,
    total_bytes: 0,
    percent: 0,
    last_error: null,
    latest_remote_version: '0.180.0',
    update_available: false,
  }
  testState.me = { user: 'alice', role: 'user' }
  testState.keys = []
  testState.buttons = []
  testState.toastSuccess.mockReset()
  testState.toastError.mockReset()
  testState.toastInfo.mockReset()
  useAuthStore.setState({
    me: testState.me,
    user: testState.me.user,
  })
  vi.stubGlobal('window', {
    isSecureContext: false,
    location: { origin: 'http://10.0.0.5:8787' },
    setTimeout: globalThis.setTimeout,
  })
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe('DownloadsPage streamlined UI', () => {
  it('renders both PowerShell and CMD commands and strips offline zip/config/manual inputs', () => {
    const html = decodeHtmlEntities(renderDownloads())

    const expectedPs =
      "irm 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1' | iex"
    const expectedCmd =
      'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm \'http://10.0.0.5:8787/downloads/codex/windows/install.ps1\' | iex"'

    expect(html).toContain('PowerShell')
    expect(html).toContain('CMD')
    expect(html).toContain(expectedPs)
    expect(html).toContain(expectedCmd)
    expect(html).toContain('v0.180.0')
    expect(html).toContain('codex-update')

    // Removed legacy clutter must not appear
    expect(html).not.toContain('.zip')
    expect(html).not.toContain('离线包')
    expect(html).not.toContain('手动离线配置')
    expect(html).not.toContain('config.toml')
    expect(html).not.toContain('下载 install.ps1')
    expect(html).not.toContain('默认模型')
    expect(html).not.toContain('预设 API Key')
    expect(html).not.toContain('SHA256')
    expect(html).not.toContain('本地缓存版本')
    expect(html).not.toContain('<input')
  })

  it('copies both PowerShell and CMD commands on plain HTTP via execCommand fallback', async () => {
    const { copiedViaExec, execCommand } = stubClipboardDom({
      isSecureContext: false,
      origin: 'http://10.0.0.5:8787',
      writeText: undefined,
      execCommandResult: true,
    })

    renderDownloads()

    const psBtn = testState.buttons.find(
      (b) => b.ariaLabel === '复制 PowerShell 命令'
    )
    const cmdBtn = testState.buttons.find(
      (b) => b.ariaLabel === '复制 CMD 命令'
    )
    expect(psBtn?.onClick).toBeTypeOf('function')
    expect(cmdBtn?.onClick).toBeTypeOf('function')

    psBtn!.onClick!()
    cmdBtn!.onClick!()
    await new Promise((r) => setTimeout(r, 0))

    expect(execCommand).toHaveBeenCalledTimes(2)
    expect(execCommand).toHaveBeenNthCalledWith(1, 'copy')
    expect(execCommand).toHaveBeenNthCalledWith(2, 'copy')
    expect(copiedViaExec).toEqual([
      "irm 'http://10.0.0.5:8787/downloads/codex/windows/install.ps1' | iex",
      'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm \'http://10.0.0.5:8787/downloads/codex/windows/install.ps1\' | iex"',
    ])
    expect(testState.toastSuccess).toHaveBeenCalledTimes(2)
    expect(testState.toastError).not.toHaveBeenCalled()
  })

  it('shows error toast when clipboard copy fails on plain HTTP', async () => {
    stubClipboardDom({
      isSecureContext: false,
      origin: 'http://10.0.0.5:8787',
      writeText: undefined,
      execCommandResult: false,
    })

    renderDownloads()
    const psBtn = testState.buttons.find(
      (b) => b.ariaLabel === '复制 PowerShell 命令'
    )
    psBtn!.onClick!()
    await new Promise((r) => setTimeout(r, 0))

    expect(testState.toastError).toHaveBeenCalledWith('复制失败，请手动选中复制')
    expect(testState.toastSuccess).not.toHaveBeenCalled()
  })

  it('copies both PowerShell and CMD commands on HTTPS via navigator.clipboard.writeText', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    const { execCommand } = stubClipboardDom({
      isSecureContext: true,
      origin: 'https://codex.intranet.local',
      writeText,
    })
    testState.status.install_ps1_url =
      'https://codex.intranet.local/downloads/codex/windows/install.ps1'
    testState.status.install_ps_cmd =
      "irm 'https://codex.intranet.local/downloads/codex/windows/install.ps1' | iex"
    testState.status.install_cmd_bat =
      'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm \'https://codex.intranet.local/downloads/codex/windows/install.ps1\' | iex"'

    renderDownloads()

    const psBtn = testState.buttons.find(
      (b) => b.ariaLabel === '复制 PowerShell 命令'
    )
    const cmdBtn = testState.buttons.find(
      (b) => b.ariaLabel === '复制 CMD 命令'
    )

    psBtn!.onClick!()
    cmdBtn!.onClick!()
    await new Promise((r) => setTimeout(r, 0))

    expect(writeText).toHaveBeenCalledTimes(2)
    expect(writeText).toHaveBeenNthCalledWith(
      1,
      "irm 'https://codex.intranet.local/downloads/codex/windows/install.ps1' | iex"
    )
    expect(writeText).toHaveBeenNthCalledWith(
      2,
      'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm \'https://codex.intranet.local/downloads/codex/windows/install.ps1\' | iex"'
    )
    expect(execCommand).not.toHaveBeenCalled()
    expect(testState.toastSuccess).toHaveBeenCalledTimes(2)
  })

  it('injects admin-assigned allowed_models into both PowerShell and CMD commands without free-text inputs', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    stubClipboardDom({
      isSecureContext: true,
      origin: 'https://codex.intranet.local',
      writeText,
    })
    testState.keys = [
      {
        id: 'key-disabled',
        status: 'disabled',
        allowed_models: ['gpt-old'],
      },
      {
        id: 'key-active',
        status: 'active',
        allowed_models: ['gpt-6-luna'],
      },
    ]

    const html = decodeHtmlEntities(renderDownloads())
    const expectedUrl =
      'http://10.0.0.5:8787/downloads/codex/windows/install.ps1?model=gpt-6-luna'
    const expectedPs = `irm '${expectedUrl}' | iex`
    const expectedCmd = `powershell -NoProfile -ExecutionPolicy Bypass -Command "irm '${expectedUrl}' | iex"`

    expect(html).toContain(expectedPs)
    expect(html).toContain(expectedCmd)
    expect(html).toContain('模型：gpt-6-luna')
    expect(html).not.toContain('gpt-old')
    expect(html).not.toContain('<input')

    const psBtn = testState.buttons.find(
      (b) => b.ariaLabel === '复制 PowerShell 命令'
    )
    const cmdBtn = testState.buttons.find(
      (b) => b.ariaLabel === '复制 CMD 命令'
    )
    psBtn!.onClick!()
    cmdBtn!.onClick!()
    await new Promise((r) => setTimeout(r, 0))

    expect(writeText).toHaveBeenNthCalledWith(1, expectedPs)
    expect(writeText).toHaveBeenNthCalledWith(2, expectedCmd)
  })

  it('omits ?model= when allowed_models is unrestricted wildcard or prefix pattern, and offers select only for multiple concrete models', () => {
    testState.keys = [
      {
        id: 'key-wild',
        status: 'active',
        allowed_models: ['*', 'gpt-6*'],
      },
    ]
    const wildHtml = decodeHtmlEntities(renderDownloads())
    expect(wildHtml).not.toContain('?model=')
    expect(wildHtml).not.toContain('data-slot="select-trigger"')

    testState.keys = [
      {
        id: 'key-multi',
        status: 'active',
        allowed_models: ['gpt-6-luna', 'gpt-6.2-sol'],
      },
    ]
    const multiHtml = decodeHtmlEntities(renderDownloads())
    expect(multiHtml).toContain('?model=gpt-6-luna')
    expect(multiHtml).toContain('data-slot="select-trigger"')
    expect(multiHtml).not.toContain('<input')
  })

  it('hides admin sync controls from normal users and shows them to admins', () => {
    testState.me = { user: 'alice', role: 'user' }
    const userHtml = renderDownloads()
    expect(userHtml).not.toContain('检测更新')
    expect(userHtml).not.toContain('同步最新版')
    expect(userHtml).toContain('v0.180.0')

    // Normal user sees brief alert when package is not yet synced
    testState.status.ready = false
    testState.status.version = null
    const notReadyUserHtml = renderDownloads()
    expect(notReadyUserHtml).toContain('管理员尚未同步')
    expect(notReadyUserHtml).not.toContain('检测更新')
    expect(notReadyUserHtml).not.toContain('同步最新版')

    // Admin sees sync controls, version badge, and conditional sync/error banners
    testState.me = { user: 'root', role: 'admin' }
    testState.status.ready = true
    testState.status.version = '0.180.0'
    testState.status.syncing = true
    testState.status.target_version = '0.181.0'
    testState.status.downloaded_bytes = 50 * 1024 * 1024
    testState.status.total_bytes = 100 * 1024 * 1024
    testState.status.percent = 50
    testState.status.last_error = 'network timeout'

    const adminHtml = renderDownloads()
    expect(adminHtml).toContain('检测更新')
    expect(adminHtml).toContain('同步中...')
    expect(adminHtml).toContain('50.0%')
    expect(adminHtml).toContain('network timeout')
    expect(adminHtml).not.toContain('管理员尚未同步')

    // When idle, admin sees 检测更新 + 同步最新版
    testState.status.syncing = false
    testState.status.last_error = null
    const adminIdleHtml = renderDownloads()
    expect(adminIdleHtml).toContain('检测更新')
    expect(adminIdleHtml).toContain('同步最新版')
    expect(adminIdleHtml).not.toContain('50.0%')
    expect(adminIdleHtml).not.toContain('network timeout')
  })
})
