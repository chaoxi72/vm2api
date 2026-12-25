import { createFileRoute } from '@tanstack/react-router'
import { CragDisabledPage } from '@/features/billing/crag-disabled'

// Kept as a compatibility route for old links. The internal deployment does not expose CRAG.
export const Route = createFileRoute('/crag-preview')({
  component: CragDisabledPage,
})
