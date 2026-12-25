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
      description='支持无界面服务器的浏览器 OAuth 两步登录，以及单条/批量导入 auth.json。'
    >
      <CodexQuickImport />
    </PageHeader>
  )
}
