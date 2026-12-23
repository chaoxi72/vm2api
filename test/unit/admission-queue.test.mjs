import test from 'node:test'
import assert from 'node:assert/strict'
import { createAdmissionQueue } from '../../src/lib/admission/admission-queue.mjs'
import { fairUserIdForKey } from '../../src/lib/admission/fair-identity.mjs'

test('fair identity binds user_id and isolates legacy keys', () => {
  assert.equal(fairUserIdForKey({ user_id: 'u-1', id: 'key-1' }), 'u-1')
  assert.equal(fairUserIdForKey({ user_id: '', id: 'key-1' }), 'legacy:key-1')
})

test('admission queue rotates users while preserving per-user FIFO', async () => {
  const queue = createAdmissionQueue({ pollMs: 1, maxActive: 1 })
  queue.start()
  const order = []
  const run = (userId, requestId) =>
    queue.run({
      user_id: userId,
      request_id: requestId,
      reserve: async () => ({ ok: true, release: () => {} }),
      run: async () => {
        order.push(requestId)
        await new Promise((resolve) => setTimeout(resolve, 2))
        return requestId
      },
    })
  await Promise.all([run('u1', 'u1-a'), run('u1', 'u1-b'), run('u2', 'u2-a')])
  queue.stop()
  assert.deepEqual(order, ['u1-a', 'u2-a', 'u1-b'])
})

test('external ticket can reserve, claim, and release a local slot', async () => {
  const queue = createAdmissionQueue({ pollMs: 1 })
  queue.start()
  let releases = 0
  const created = await queue.createExternal({
    user_id: 'u1',
    request_id: 'external-1',
    reserve: async () => ({ ok: true, release: () => releases++ }),
  })
  await new Promise((resolve) => setTimeout(resolve, 5))
  assert.equal((await queue.get(created.ticket_id, 'u1')).state, 'admitted')
  const claimed = await queue.claim(created.ticket_id, 'u1')
  const held = await queue.takeExternal(created.ticket_id, 'u1', claimed.claim_token)
  assert.ok(held)
  await held.release()
  assert.equal(releases, 1)
  assert.equal((await queue.get(created.ticket_id, 'u1')).state, 'completed')
  queue.stop()
})
