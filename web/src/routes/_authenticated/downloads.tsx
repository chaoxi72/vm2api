import { createFileRoute } from '@tanstack/react-router'
import { DownloadsPage } from '@/features/downloads'

export const Route = createFileRoute('/_authenticated/downloads')({
  component: DownloadsPage,
})
