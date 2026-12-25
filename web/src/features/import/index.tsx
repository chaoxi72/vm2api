import { lazy, Suspense, useEffect, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useSearch } from '@tanstack/react-router'
import { VIEW_TITLES } from '@/config/nav'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { PageHeader } from '@/components/page-header'
import { SectionSkeleton } from '@/components/page-skeletons'
import { QueryGate } from '@/components/query-gate'
import { dashboardQueryOptions } from '@/features/overview/queries'
import { VmPackageImportCard } from './vm-package-card'

// 两个页签各自很大，只下载当前打开的那个。
const OnboardFlow = lazy(() =>
  import('./onboard-flow').then((m) => ({ default: m.OnboardFlow }))
)
export function ImportPage() {
  const requested = useSearch({
    from: '/_authenticated/import',
    select: (search) => search.tab,
  })
  const [selected, setSelected] = useState<{
    requested?: string
    tab: string
  }>()
  const tab =
    selected && selected.requested === requested
      ? selected.tab
      : requested || 'onboard'
  const activeTab = tab === 'gemini' ? 'onboard' : tab
  const onboardActive = activeTab === 'onboard'
  const [onboardVisited, setOnboardVisited] = useState(onboardActive)
  useEffect(() => {
    if (onboardActive && !onboardVisited) {
      setOnboardVisited(true)
    }
  }, [onboardActive, onboardVisited])
  const onboardMounted = onboardVisited || onboardActive
  const dash = useQuery({
    ...dashboardQueryOptions(),
    enabled: onboardMounted,
  })
  return (
    <PageHeader
      title={VIEW_TITLES.import}
      description='从一台空槽到可调度：建槽、绑出口、导入账号、初装。'
    >
      <Tabs
        value={activeTab}
        onValueChange={(nextTab) => {
          if (nextTab === 'onboard') setOnboardVisited(true)
          setSelected({ requested, tab: nextTab })
        }}
        className='max-w-6xl gap-6'
      >
        <TabsList>
          <TabsTrigger value='onboard'>上线一台</TabsTrigger>
          <TabsTrigger value='package'>导入 JSON 包</TabsTrigger>
        </TabsList>
        {/* 粘性 forceMount：直达 /import?tab=gemini 时不挂载也不拉取 dashboard；
            进入过「上线一台」后切走再切回保持原生授权终端与流程状态不断联（PR #3416）。 */}
        <TabsContent
          value='onboard'
          forceMount={onboardMounted || undefined}
          className='data-[state=inactive]:hidden'
        >
          {onboardMounted ? (
            <QueryGate
              loading={dash.isLoading}
              error={dash.error}
              skeleton={
                <SectionSkeleton
                  titleWidth='w-28'
                  showDescription={false}
                  rows={8}
                />
              }
            >
              <Suspense
                fallback={
                  <SectionSkeleton
                    titleWidth='w-28'
                    showDescription={false}
                    rows={8}
                  />
                }
              >
                <OnboardFlow />
              </Suspense>
            </QueryGate>
          ) : null}
        </TabsContent>
        <TabsContent value='package' className='max-w-2xl'>
          {activeTab === 'package' ? <VmPackageImportCard /> : null}
        </TabsContent>
      </Tabs>
    </PageHeader>
  )
}
