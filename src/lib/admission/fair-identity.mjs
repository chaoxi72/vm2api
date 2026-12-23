/**
 * Stable fairness identity for an authenticated API key.
 *
 * New managed keys are expected to carry `user_id`. Older installations may
 * still contain unbound keys, so those keys get an isolated legacy identity
 * instead of accidentally sharing a queue with every other legacy key.
 */
export function fairUserIdForKey(record = null) {
  const userId = String(record?.user_id || '').trim()
  if (userId) return userId
  const keyId = String(record?.id || '').trim()
  return keyId ? `legacy:${keyId}` : 'anonymous'
}

