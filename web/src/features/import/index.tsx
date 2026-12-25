import { useQuery } from '@tanstack/react-query'
import { VIEW_TITLES } from '@/config/nav'
import { PageHeader } from '@/components/page-header'
import { dashboardQueryOptions } from '@/features/overview/queries'
import { CodexQuickImport } from './codex-quick-import'

export function ImportPage() {
  useQuery({
    ...dashboardQueryOptions(),
    enabled: true,
  })
  return (
    <PageHeader
      title={VIEW_TITLES.import}
      description='直接存入 Codex OAuth 账号（支持单条或批量），暂不配置代理时默认本机直连。'
    >
      <CodexQuickImport />
    </PageHeader>
  )
}
