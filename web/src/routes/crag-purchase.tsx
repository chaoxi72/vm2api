import { createFileRoute } from '@tanstack/react-router'
import { CragDisabledPage } from '@/features/billing/crag-disabled'

export const Route = createFileRoute('/crag-purchase')({
  component: CragDisabledPage,
})
