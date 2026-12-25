import { createFileRoute } from '@tanstack/react-router'
import { CragDisabledPage } from '@/features/billing/crag-disabled'

export const Route = createFileRoute('/_authenticated/crag-subscription')({
  validateSearch: (search: Record<string, unknown>) => ({
    ...(search.product === 'craggemini'
      ? { product: 'craggemini' as const }
      : {}),
  }),
  component: CragDisabledPage,
})
