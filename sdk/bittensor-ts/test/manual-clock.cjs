'use strict'
const timers = require('node:timers/promises')
const nextTurn = timers.setImmediate
const realSetTimeout = setTimeout, realClearTimeout = clearTimeout, realNow = performance.now.bind(performance)
// Against hangs only. Below every default limit of the SDK, so that none of them can hide a missing one.
const HANG_GUARD_MS = 20_000

// For tests of time limits. setTimeout, AbortSignal.timeout, performance.now and
// Date.now stand still until the test moves them: a slow or busy machine cannot
// use up a limit, and code that sleeps, retries or backs off where it should act
// at once never gets there. I/O keeps running in real time. This is not
// node:test's mock.timers because Node 22's drops a pending timer when a handle
// from an earlier test is cleared, which its own fetch() does.
function manualClock(t, byItself = () => 0) {
  const start = Math.ceil(performance.now()) // Whole milliseconds, so that sums and differences are exact.
  const startDate = Date.now()
  const pending = new Set()
  let elapsed = 0
  const passed = () => { elapsed = Math.max(elapsed, byItself()); return elapsed }
  const later = (callback, delay, ...args) => {
    const timer = { due: passed() + Math.max(Number(delay) || 0, 0), run: () => callback(...args), ref: () => timer, unref: () => timer, hasRef: () => true, refresh: () => timer }
    pending.add(timer)
    return timer
  }
  const cancel = timer => { if (!pending.delete(timer)) realClearTimeout(timer) }
  t.mock.method(performance, 'now', () => start + passed())
  t.mock.method(Date, 'now', () => startDate + passed())
  t.mock.method(globalThis, 'setTimeout', later)
  t.mock.method(globalThis, 'clearTimeout', cancel)
  t.mock.method(AbortSignal, 'timeout', delay => {
    const controller = new AbortController()
    later(() => controller.abort(new DOMException('The operation was aborted due to timeout', 'TimeoutError')), delay)
    return controller.signal
  })
  t.mock.method(timers, 'setTimeout', (delay, value, { signal } = {}) => new Promise((resolve, reject) => {
    signal?.throwIfAborted()
    const abort = () => { cancel(timer); reject(signal.reason) }
    const timer = later(() => { signal?.removeEventListener('abort', abort); resolve(value) }, delay)
    signal?.addEventListener('abort', abort, { once: true })
  }))
  const tick = ms => {
    elapsed = passed() + ms
    for (const timer of [...pending].sort((one, other) => one.due - other.due)) {
      if (timer.due <= elapsed && pending.delete(timer)) timer.run()
    }
  }
  return {
    /** Milliseconds passed so far. */
    elapsed: passed,
    /** Move on by `ms`, letting promise callbacks run before and after every `step`. */
    async advance(ms, step = 1) {
      await nextTurn()
      let left = ms
      do {
        const by = Math.min(step, left)
        left -= by
        tick(by)
        await nextTurn()
      } while (left > 0)
    },
    /** Wait for real I/O while no time passes: of all timers, only those without a delay run. */
    async atOnce(promise) {
      const over = promise.then(() => true, () => true), giveUp = realNow() + HANG_GUARD_MS
      while (!await Promise.race([over, nextTurn()])) {
        if (realNow() > giveUp) throw new Error('operation did not settle')
        tick(0)
      }
      return promise
    },
    tick,
  }
}

/**
 * A manual clock that moves by itself: 1 ms with every turn of the event loop,
 * plus the CPU time of this thread. For tests whose other side is a fake in this
 * process: limits, retries and polls run as written and still catch code that
 * blocks for too long, but waiting for a busy CPU does not count. Limits of a few
 * milliseconds need `freeCpuMs`: compiling and collecting garbage takes that long.
 */
function turnClock(t, freeCpuMs = 0) {
  const start = process.threadCpuUsage()
  let running = true, turns = 0
  const clock = manualClock(t, () => {
    const { user, system } = process.threadCpuUsage(start)
    return turns + Math.max(0, Math.floor((user + system) / 1000) - freeCpuMs)
  })
  t.after(() => { running = false })
  const turn = () => { if (running) { turns++; clock.tick(0); setImmediate(turn) } }
  setImmediate(turn)
  return clock
}

/** Whether a promise that needs no I/O has settled by now. */
async function isSettled(promise) {
  let settled = false
  promise.then(() => { settled = true }, () => { settled = true })
  await nextTurn()
  return settled
}

/** Fail instead of hanging, in real time. */
async function withoutHanging(promise, message = 'operation did not settle') {
  let timer
  try {
    return await Promise.race([promise, new Promise((_, reject) => { timer = realSetTimeout(() => reject(new Error(message)), HANG_GUARD_MS) })])
  } finally { realClearTimeout(timer) }
}

module.exports = { manualClock, turnClock, isSettled, withoutHanging, nextTurn }
