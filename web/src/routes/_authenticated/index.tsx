import { createFileRoute, redirect } from '@tanstack/react-router'
import { consoleEntry } from '@/config/nav'
import { hasSession } from '@/lib/session'

export const Route = createFileRoute('/_authenticated/')({
  beforeLoad: async () => {
    // The router can still reach this hook after the layout redirect; a sessionless
    // fetch would 401 and the global handler would bounce to the sign-in page.
    if (!hasSession()) throw redirect({ to: '/login' })
    throw redirect({ to: consoleEntry() })
  },
})
