import crypto from 'node:crypto'
import { EventEmitter } from 'node:events'

const DEFAULT_QUEUE_MAX = 10_000
const DEFAULT_TICKET_TTL_MS = 30 * 60_000
const DEFAULT_POLL_MS = 250
const RETRYABLE_LIMIT_TYPES = new Set(['key_concurrency', 'user_concurrency', 'rpm', 'tpm'])
const RETRYABLE_CODES = new Set(['api_key_concurrency_limit', 'user_concurrency_limit', 'api_key_rate_limit', 'api_key_tpm_limit'])

function iso(now) {
  return new Date(now).toISOString()
}

function text(value, fallback = null) {
  const out = String(value ?? '').trim()
  return out || fallback
}

function positiveInt(value, fallback) {
  const n = Number(value)
  return Number.isFinite(n) && n > 0 ? Math.floor(n) : fallback
}

function isRetryableGate(gate) {
  return Boolean(
    gate &&
      (RETRYABLE_LIMIT_TYPES.has(String(gate.limit_type || '')) || RETRYABLE_CODES.has(String(gate.code || ''))),
  )
}

function statusView(ticket, position = null, queueDepth = null) {
  if (!ticket) return null
  return {
    ticket_id: ticket.ticket_id,
    request_id: ticket.request_id,
    user_id: ticket.user_id,
    api_key_id: ticket.api_key_id,
    task_id: ticket.task_id,
    turn_id: ticket.turn_id,
    session_id: ticket.session_id,
    pool_id: ticket.pool_id,
    model: ticket.model,
    model_family: ticket.model_family,
    state: ticket.state,
    position,
    queue_depth: queueDepth,
    reason: ticket.reason || null,
    account_id: ticket.account_id || null,
    lease_id: ticket.lease_id || null,
    created_at: ticket.created_at,
    updated_at: ticket.updated_at,
    admitted_at: ticket.admitted_at || null,
    claimed_at: ticket.claimed_at || null,
    started_at: ticket.started_at || null,
    finished_at: ticket.finished_at || null,
    expires_at: ticket.expires_at || null,
    error_code: ticket.error_code || null,
    error_message: ticket.error_message || null,
  }
}

/**
 * User-fair admission queue used before Codex key-slot acquisition.
 *
 * PostgreSQL stores the ticket state. The live dispatcher is intentionally
 * local to one gateway process because the actual key slot is acquired by the
 * same process. Redis can still be used by ApiKeyStore for the underlying
 * distributed key/user slot. A restart rehydrates durable tickets as queued
 * records and marks abandoned running records as expired.
 */
export function createAdmissionQueue({
  pgPool = null,
  queueMax = DEFAULT_QUEUE_MAX,
  ticketTtlMs = DEFAULT_TICKET_TTL_MS,
  pollMs = DEFAULT_POLL_MS,
  maxActive = 0,
  logger = console,
} = {}) {
  const maxQueued = positiveInt(queueMax, DEFAULT_QUEUE_MAX)
  const ttl = positiveInt(ticketTtlMs, DEFAULT_TICKET_TTL_MS)
  const intervalMs = positiveInt(pollMs, DEFAULT_POLL_MS)
  const activeLimit = Number.isFinite(Number(maxActive)) && Number(maxActive) > 0 ? Math.floor(Number(maxActive)) : 0
  const tickets = new Map()
  const userQueues = new Map()
  const userOrder = []
  const activeByUser = new Map()
  const events = new EventEmitter()
  let nextUserIndex = 0
  let enqueueSeq = Date.now() * 1000
  let active = 0
  let running = false
  let pumpTimer = null
  let pumping = false

  async function pgQuery(sql, params = []) {
    if (!pgPool || typeof pgPool.query !== 'function') return null
    return pgPool.query(sql, params)
  }

  async function persist(ticket) {
    if (!pgPool) return
    try {
      await pgQuery(
        `INSERT INTO admission_tickets (
          ticket_id, request_id, user_id, api_key_id, task_id, turn_id, session_id,
          pool_id, model, model_family, state, enqueue_seq, estimated_input_tokens,
          estimated_output_tokens, account_id, lease_id, reason, error_code,
          error_message, created_at, updated_at, admitted_at, claimed_at, started_at,
          finished_at, expires_at
        ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26)
        ON CONFLICT (ticket_id) DO UPDATE SET
          state = EXCLUDED.state,
          account_id = EXCLUDED.account_id,
          lease_id = EXCLUDED.lease_id,
          reason = EXCLUDED.reason,
          error_code = EXCLUDED.error_code,
          error_message = EXCLUDED.error_message,
          updated_at = EXCLUDED.updated_at,
          admitted_at = EXCLUDED.admitted_at,
          claimed_at = EXCLUDED.claimed_at,
          started_at = EXCLUDED.started_at,
          finished_at = EXCLUDED.finished_at,
          expires_at = EXCLUDED.expires_at`,
        [
          ticket.ticket_id,
          ticket.request_id,
          ticket.user_id,
          ticket.api_key_id,
          ticket.task_id,
          ticket.turn_id,
          ticket.session_id,
          ticket.pool_id,
          ticket.model,
          ticket.model_family,
          ticket.state,
          ticket.enqueue_seq,
          ticket.estimated_input_tokens,
          ticket.estimated_output_tokens,
          ticket.account_id,
          ticket.lease_id,
          ticket.reason,
          ticket.error_code,
          ticket.error_message,
          ticket.created_at,
          ticket.updated_at,
          ticket.admitted_at,
          ticket.claimed_at,
          ticket.started_at,
          ticket.finished_at,
          ticket.expires_at,
        ],
      )
    } catch (err) {
      logger?.warn?.(`[admission] persistence failed: ${err?.message || err}`)
    }
  }

  async function update(ticket, patch = {}) {
    Object.assign(ticket, patch, { updated_at: iso(Date.now()) })
    tickets.set(ticket.ticket_id, ticket)
    await persist(ticket)
    events.emit(`ticket:${ticket.ticket_id}`, statusView(ticket, positionOf(ticket), queueDepth()))
    events.emit('changed', statusView(ticket, positionOf(ticket), queueDepth()))
    return ticket
  }

  function positionOf(ticket) {
    if (!ticket || !['queued', 'granting'].includes(ticket.state)) return null
    const q = userQueues.get(ticket.user_id) || []
    const index = q.findIndex((item) => item.ticket_id === ticket.ticket_id)
    if (index < 0) return null
    let position = index + 1
    for (const [userId, items] of userQueues) {
      if (userId === ticket.user_id) continue
      if (items.some((item) => ['queued', 'granting'].includes(item.state))) position++
    }
    return position
  }

  function queueDepth() {
    let count = 0
    for (const q of userQueues.values()) count += q.filter((item) => ['queued', 'granting'].includes(item.state)).length
    return count
  }

  function waitingUsers() {
    return userOrder.filter((userId) => (userQueues.get(userId) || []).some((item) => item.state === 'queued'))
  }

  function ensureUser(userId) {
    if (!userQueues.has(userId)) {
      userQueues.set(userId, [])
      userOrder.push(userId)
    }
    return userQueues.get(userId)
  }

  function removeTicketFromQueue(ticket) {
    const q = userQueues.get(ticket.user_id)
    if (!q) return
    const i = q.findIndex((item) => item.ticket_id === ticket.ticket_id)
    if (i >= 0) q.splice(i, 1)
    if (!q.length) {
      userQueues.delete(ticket.user_id)
      const oi = userOrder.indexOf(ticket.user_id)
      if (oi >= 0) {
        userOrder.splice(oi, 1)
        if (nextUserIndex > oi) nextUserIndex--
        if (nextUserIndex >= userOrder.length) nextUserIndex = 0
      }
    }
  }

  function nextCandidate() {
    const users = waitingUsers()
    if (!users.length) return null
    const manyUsersWaiting = users.length > 1
    for (let offset = 0; offset < userOrder.length; offset++) {
      const index = (nextUserIndex + offset) % userOrder.length
      const userId = userOrder[index]
      const q = userQueues.get(userId) || []
      const ticket = q.find((item) => item.state === 'queued')
      if (!ticket) continue
      if (manyUsersWaiting && (activeByUser.get(userId) || 0) > 0) continue
      nextUserIndex = (index + 1) % Math.max(1, userOrder.length)
      return ticket
    }
    return null
  }

  async function expireTicket(ticket, code = 'admission_ticket_expired', message = 'Admission ticket expired') {
    if (ticket.activeHeld) await finishExternal(ticket, 'expired', code, message)
    removeTicketFromQueue(ticket)
    await update(ticket, {
      state: 'expired',
      error_code: code,
      error_message: message,
      finished_at: iso(Date.now()),
    })
    ticket.reject?.(Object.assign(new Error(message), { code }))
  }

  async function dispatch(ticket) {
    // External tickets are durable declarations used by an async adapter. The
    // adapter supplies the reservation/run callbacks when it claims the ticket.
    // They remain visible in the queue until then and are never dispatched by
    // the inline Codex runner.
    if (typeof ticket.reserve !== 'function' || (!ticket.external && typeof ticket.run !== 'function')) return
    ticket.state = 'granting'
    await update(ticket, { state: 'granting', reason: null })
    let result
    try {
      result = await ticket.reserve()
    } catch (err) {
      result = { ok: false, code: 'admission_reserve_error', message: err?.message || String(err), status: 500 }
    }
    if (ticket.cancelled) {
      try {
        await result?.release?.()
      } catch {}
      ticket.reject?.(Object.assign(new Error('Admission ticket cancelled'), { code: 'cancelled' }))
      return
    }
    if (!result?.ok) {
      if (ticket.cancelled) return
      if (isRetryableGate(result)) {
        await update(ticket, {
          state: 'queued',
          reason: result.limit_type || result.code || 'capacity_wait',
          error_code: null,
          error_message: null,
        })
        ticket.retryAt = Date.now() + Math.max(100, Math.min(60_000, Number(result.retry_after || 1) * 1000))
        return
      }
      removeTicketFromQueue(ticket)
      await update(ticket, {
        state: 'failed',
        error_code: result.code || 'admission_rejected',
        error_message: result.message || 'Admission rejected',
        finished_at: iso(Date.now()),
      })
      ticket.reject?.(Object.assign(new Error(result.message || 'Admission rejected'), { gate: result }))
      return
    }
    if (ticket.external) {
      removeTicketFromQueue(ticket)
      active++
      activeByUser.set(ticket.user_id, (activeByUser.get(ticket.user_id) || 0) + 1)
      ticket.activeHeld = true
      ticket.reservation = result
      const now = iso(Date.now())
      await update(ticket, {
        state: 'admitted',
        admitted_at: now,
        started_at: now,
        account_id: result.account_id || result.accountId || null,
        lease_id: result.lease_id || result.leaseId || null,
      })
      return
    }
    removeTicketFromQueue(ticket)
    active++
    activeByUser.set(ticket.user_id, (activeByUser.get(ticket.user_id) || 0) + 1)
    const now = iso(Date.now())
    await update(ticket, {
      state: 'admitted',
      admitted_at: now,
      started_at: now,
      account_id: result.account_id || result.accountId || null,
      lease_id: result.lease_id || result.leaseId || null,
    })
    try {
      await update(ticket, { state: 'running' })
      const value = await ticket.run({ ticket: statusView(ticket, null, queueDepth()), reservation: result })
      await update(ticket, { state: 'completed', finished_at: iso(Date.now()) })
      ticket.resolve(value)
    } catch (err) {
      const aborted = ticket.signal?.aborted || err?.name === 'AbortError' || err?.code === 'ABORT_ERR'
      await update(ticket, {
        state: aborted ? 'cancelled' : 'failed',
        error_code: aborted ? 'client_aborted' : err?.code || 'admission_run_failed',
        error_message: aborted ? 'Client disconnected' : err?.message || String(err),
        finished_at: iso(Date.now()),
      })
      ticket.reject(err)
    } finally {
      try {
        await result.release?.()
      } catch (err) {
        logger?.warn?.(`[admission] slot release failed: ${err?.message || err}`)
      }
      active = Math.max(0, active - 1)
      const current = Math.max(0, (activeByUser.get(ticket.user_id) || 1) - 1)
      if (current) activeByUser.set(ticket.user_id, current)
      else activeByUser.delete(ticket.user_id)
    }
  }

  async function pump() {
    if (pumping) return
    pumping = true
    try {
      const now = Date.now()
      for (const ticket of tickets.values()) {
        if (ticket.activeHeld && Date.parse(ticket.expires_at || '') <= now) await expireTicket(ticket)
      }
      let guard = 0
      while (guard++ < maxQueued) {
        if (activeLimit > 0 && active >= activeLimit) break
        const candidate = nextCandidate()
        if (!candidate) break
        if (candidate.retryAt && candidate.retryAt > Date.now()) {
          nextUserIndex = (nextUserIndex + 1) % Math.max(1, userOrder.length)
          if (!waitingUsers().some((userId) => (userQueues.get(userId) || []).some((item) => item.state === 'queued' && (!item.retryAt || item.retryAt <= Date.now())))) break
          continue
        }
        if (Date.parse(candidate.expires_at || '') <= Date.now()) {
          await expireTicket(candidate)
          continue
        }
        // Dispatch concurrently so one reserve callback cannot hold up other users.
        void dispatch(candidate).finally(() => void pump())
        if (activeLimit > 0 && active + 1 >= activeLimit) break
      }
    } finally {
      pumping = false
      if (running && (queueDepth() > 0 || [...tickets.values()].some((ticket) => ticket.activeHeld))) schedulePump()
    }
  }

  function schedulePump() {
    if (!running) return
    if (pumpTimer) return
    pumpTimer = setTimeout(() => {
      pumpTimer = null
      void pump()
    }, intervalMs)
  }

  function makeTicket(input = {}) {
    const now = Date.now()
    const ticket = {
      ticket_id: text(input.ticket_id, `adt_${crypto.randomBytes(12).toString('hex')}`),
      request_id: text(input.request_id, crypto.randomUUID()),
      user_id: text(input.user_id, 'anonymous'),
      api_key_id: text(input.api_key_id),
      task_id: text(input.task_id),
      turn_id: text(input.turn_id),
      session_id: text(input.session_id),
      pool_id: text(input.pool_id),
      model: text(input.model),
      model_family: text(input.model_family, 'openai'),
      state: 'queued',
      enqueue_seq: ++enqueueSeq,
      estimated_input_tokens: Number.isFinite(Number(input.estimated_input_tokens)) ? Math.max(0, Math.floor(Number(input.estimated_input_tokens))) : null,
      estimated_output_tokens: Number.isFinite(Number(input.estimated_output_tokens)) ? Math.max(0, Math.floor(Number(input.estimated_output_tokens))) : null,
      account_id: null,
      lease_id: null,
      reason: 'fair_queue',
      error_code: null,
      error_message: null,
      created_at: iso(now),
      updated_at: iso(now),
      admitted_at: null,
      claimed_at: null,
      started_at: null,
      finished_at: null,
      expires_at: iso(now + Math.max(1_000, Number(input.ttl_ms) || ttl)),
      reserve: input.reserve,
      run: input.run,
      signal: input.signal || null,
      resolve: null,
      reject: null,
      cancelled: false,
      retryAt: 0,
    }
    return ticket
  }

  async function enqueue(input = {}) {
    const depth = queueDepth()
    if (depth >= maxQueued) {
      const error = Object.assign(new Error('Admission queue is full'), {
        code: 'admission_queue_full',
        status: 429,
        retry_after: 1,
      })
      throw error
    }
    if (typeof input.reserve !== 'function' || typeof input.run !== 'function') {
      throw new TypeError('admission queue tickets require reserve and run callbacks')
    }
    const ticket = makeTicket(input)
    const promise = new Promise((resolve, reject) => {
      ticket.resolve = resolve
      ticket.reject = reject
    })
    tickets.set(ticket.ticket_id, ticket)
    ensureUser(ticket.user_id).push(ticket)
    await persist(ticket)
    const initialStatus = statusView(ticket, positionOf(ticket), queueDepth())
    try {
      input.onTicket?.(initialStatus)
    } catch {}
    events.emit('changed', initialStatus)
    void pump()
    return { ticket, promise }
  }

  async function run(input = {}) {
    const { ticket, promise } = await enqueue(input)
    const onAbort = () => {
      void cancel(ticket.ticket_id, ticket.user_id, 'client_aborted')
    }
    if (input.signal) {
      if (input.signal.aborted) onAbort()
      else input.signal.addEventListener('abort', onAbort, { once: true })
    }
    try {
      return await promise
    } finally {
      input.signal?.removeEventListener?.('abort', onAbort)
    }
  }

  async function get(ticketId, userId = null) {
    const ticket = tickets.get(String(ticketId)) || null
    if (ticket && (!userId || ticket.user_id === userId)) return statusView(ticket, positionOf(ticket), queueDepth())
    const row = await pgQuery(
      `SELECT * FROM admission_tickets WHERE ticket_id = $1 ${userId ? 'AND user_id = $2' : ''}`,
      userId ? [ticketId, userId] : [ticketId],
    )
    const value = row?.rows?.[0] || null
    return value ? statusView(value, null, null) : null
  }

  async function listForUser(userId) {
    const local = [...tickets.values()]
      .filter((ticket) => ticket.user_id === userId && !['completed', 'failed', 'cancelled', 'expired'].includes(ticket.state))
      .map((ticket) => statusView(ticket, positionOf(ticket), queueDepth()))
    if (!pgPool) return local
    const result = await pgQuery(
      `SELECT * FROM admission_tickets
       WHERE user_id = $1 AND state IN ('queued','granting','admitted','claimed','running')
       ORDER BY enqueue_seq`,
      [userId],
    )
    const merged = new Map(local.map((ticket) => [ticket.ticket_id, ticket]))
    for (const row of result?.rows || []) {
      if (!merged.has(row.ticket_id)) merged.set(row.ticket_id, statusView(row, null, null))
    }
    return [...merged.values()]
  }

  async function createExternal(input = {}) {
    const ticket = makeTicket({ ...input, run: null })
    ticket.external = true
    tickets.set(ticket.ticket_id, ticket)
    ensureUser(ticket.user_id).push(ticket)
    await persist(ticket)
    events.emit('changed', statusView(ticket, positionOf(ticket), queueDepth()))
    void pump()
    return statusView(ticket, positionOf(ticket), queueDepth())
  }

  async function finishExternal(ticket, state = 'completed', errorCode = null, errorMessage = null) {
    if (!ticket) return
    try {
      await ticket.reservation?.release?.()
    } catch (err) {
      logger?.warn?.(`[admission] external slot release failed: ${err?.message || err}`)
    }
    ticket.reservation = null
    if (ticket.activeHeld) {
      ticket.activeHeld = false
      active = Math.max(0, active - 1)
      const current = Math.max(0, (activeByUser.get(ticket.user_id) || 1) - 1)
      if (current) activeByUser.set(ticket.user_id, current)
      else activeByUser.delete(ticket.user_id)
    }
    await update(ticket, {
      state,
      error_code: errorCode,
      error_message: errorMessage,
      finished_at: iso(Date.now()),
    })
  }

  async function cancel(ticketId, userId = null, reason = 'cancelled') {
    const ticket = tickets.get(String(ticketId))
    if (!ticket || (userId && ticket.user_id !== userId)) return false
    if (!['queued', 'granting', 'admitted', 'claimed'].includes(ticket.state)) return false
    const previousState = ticket.state
    ticket.cancelled = true
    if (ticket.external && ticket.activeHeld) await finishExternal(ticket, 'cancelled', reason, 'Cancelled by caller')
    removeTicketFromQueue(ticket)
    await update(ticket, {
      state: 'cancelled',
      error_code: reason,
      error_message: reason === 'client_aborted' ? 'Client disconnected' : 'Cancelled by caller',
      finished_at: iso(Date.now()),
    })
    if (['queued', 'granting'].includes(previousState) && ticket.reject) {
      ticket.reject(Object.assign(new Error(reason === 'client_aborted' ? 'Client disconnected' : 'Cancelled'), { code: reason }))
    }
    return true
  }

  async function claim(ticketId, userId, claimToken = null) {
    const ticket = tickets.get(String(ticketId))
    if (!ticket || !ticket.external || ticket.user_id !== userId) return null
    if (!['admitted', 'claimed'].includes(ticket.state)) return null
    const token = text(claimToken, crypto.randomUUID())
    ticket.claimToken = token
    await update(ticket, { state: 'claimed', claimed_at: iso(Date.now()), reason: 'claimed' })
    return { ...statusView(ticket, null, queueDepth()), claim_token: token }
  }

  async function takeExternal(ticketId, userId, claimToken) {
    const ticket = tickets.get(String(ticketId))
    if (!ticket || !ticket.external || ticket.user_id !== userId || ticket.state !== 'claimed') return null
    if (!claimToken || ticket.claimToken !== String(claimToken)) return null
    await update(ticket, { state: 'running', reason: 'claimed_running' })
    return {
      ticket: statusView(ticket, null, queueDepth()),
      release: async (state = 'completed', errorCode = null, errorMessage = null) =>
        finishExternal(ticket, state, errorCode, errorMessage),
    }
  }

  function subscribe(ticketId, userId, listener) {
    const eventName = `ticket:${ticketId}`
    const wrapped = (value) => {
      if (!userId || value?.user_id === userId) listener(value)
    }
    events.on(eventName, wrapped)
    return () => events.off(eventName, wrapped)
  }

  async function recover() {
    if (!pgPool) return
    try {
      await pgQuery(
        `UPDATE admission_tickets
         SET state = CASE WHEN state IN ('granting','admitted','claimed','running') THEN 'expired' ELSE state END,
             error_code = CASE WHEN state IN ('granting','admitted','claimed','running') THEN 'gateway_restarted' ELSE error_code END,
             error_message = CASE WHEN state IN ('granting','admitted','claimed','running') THEN 'Gateway restarted before the turn completed' ELSE error_message END,
             finished_at = CASE WHEN state IN ('granting','admitted','claimed','running') THEN $1 ELSE finished_at END,
             updated_at = $1
         WHERE state IN ('granting','admitted','claimed','running')`,
        [iso(Date.now())],
      )
    } catch (err) {
      logger?.warn?.(`[admission] recovery failed: ${err?.message || err}`)
    }
  }

  function start() {
    if (running) return
    running = true
    void recover()
    schedulePump()
  }

  function stop() {
    running = false
    if (pumpTimer) clearTimeout(pumpTimer)
    pumpTimer = null
  }

  return {
    start,
    stop,
    pump,
    run,
    enqueue,
    createExternal,
    get,
    listForUser,
    cancel,
    claim,
    takeExternal,
    subscribe,
    queueDepth,
    snapshot: () => ({ active, queue_depth: queueDepth(), users_waiting: waitingUsers().length }),
  }
}

export { statusView as admissionTicketView }
