import { Balance, UnitMismatchError } from './balance'
import { chainErrorFromDispatch } from './chain-errors'
import { gammaFromUnits, gammaUnits } from './gamma'
import type { IntentContext, IntentDescriptor, IntentReader, IntentSpend } from './intents'

/**
 * tUSD is the chain's dollar: like gamma, 9 decimals, and not a Balance unit. A Balance is
 * TAO or a subnet's alpha: it is refused, so that no amount of another unit passes for
 * dollars.
 */
export function tusdUnits(value: number | string | Balance): bigint {
  if (value instanceof Balance) throw new UnitMismatchError('tUSD is not a Balance: give the dollars as a number or a string')
  return gammaUnits(value)
}
/** The chain's tUSD units as an exact decimal string, the inverse of {@link tusdUnits}. */
export function tusdFromUnits(value: bigint | number | string): string { return gammaFromUnits(value) }

const TAO = 'tao', TUSD = 'tusd'
const STABLE = 'stable', ALPHA = 'alpha', BASKET = 'basket'
const MAX_REMOVED_BINS = 64

function choice(value: unknown, label: string, allowed: readonly string[]): string {
  const asset = String(value).trim().toLowerCase()
  if (!allowed.includes(asset)) throw new RangeError(`${label} is one of ${allowed.join(', ')}; got ${JSON.stringify(value)}.`)
  return asset
}
/** An amount above 0, of TAO if `tao`, else of tUSD. A Balance counts only as TAO. */
function positive(value: unknown, label: string, tao = false): bigint {
  if (value instanceof Balance && (!tao || value.netuid !== 0)) {
    throw new UnitMismatchError(`${label}: ${tao ? 'a TAO amount, not alpha' : 'a tUSD amount is not a Balance'}`)
  }
  const units = value instanceof Balance ? value.rao : gammaUnits(value as number | string)
  if (units <= 0n) throw new RangeError(`${label}: the amount must be above 0`)
  return units
}
function less(amount: bigint, tolerance: number): bigint {
  // In whole trillionths, with the tolerance rounded up: a float of `1 - tolerance` can
  // land above the true value and raise the minimum past what the caller allowed.
  const [whole, fraction = ''] = Number(tolerance).toFixed(15).split('.')
  const tolerance15 = BigInt(whole) * 10n ** 15n + BigInt(fraction.padEnd(15, '0'))
  const tolerance12 = (tolerance15 + 999n) / 1000n
  const keep = 1_000_000_000_000n - tolerance12
  return keep <= 0n ? 0n : amount * keep / 1_000_000_000_000n
}
/** The virtual shares of every bin of the pool. */
export const VIRTUAL_SHARES = 1_000_000n
/** The least a position in a bin is worth, in tUSD units (`pallet_liquidity_book::MIN_BIN_VALUE`). */
const MIN_BIN_VALUE = 10_000_000_000n
const tusdText = (units: bigint) => `${tusdFromUnits(units)} tUSD`
const integerOf = (value: unknown): bigint => value == null ? 0n : BigInt(value as bigint | number | string)

/**
 * Whether `key` of the rails intent `op` is an amount of tUSD. Such an amount is not
 * made a Balance, which is TAO or alpha: {@link normalizeRailsArguments} reads it as
 * dollars, and refuses a Balance.
 */
export function isTusdField(op: string, key: string, args: Record<string, any>): boolean {
  if (key === 'amount_tusd') return true
  if (key !== 'amount') return false
  if (op === 'swap_pool') return String(args.sell ?? '').trim().toLowerCase() === TUSD
  if (op === 'bridge_out') return String(args.pay_with ?? '').trim().toLowerCase() === TUSD
  return false
}

/** Validate the arguments of the rails intents before any RPC calls. */
export function normalizeRailsArguments(op: string, args: Record<string, any>): void {
  if (op === 'transfer_tusd') positive(args.amount_tusd, op)
  if (op === 'swap_pool') { args.sell = choice(args.sell, 'sell', [TUSD, TAO]); positive(args.amount, op, args.sell === TAO) }
  if (op === 'add_pool_liquidity') {
    positive(args.amount_tao, op, true); positive(args.amount_tusd, op)
    const bins = Number(args.bins)
    if (!Number.isInteger(bins) || bins < 1 || bins > 32) throw new RangeError(`bins is from 1 to 32; got ${JSON.stringify(args.bins)}.`)
  }
  if (op === 'remove_pool_liquidity') {
    const part = String(args.part ?? 'all').trim().toLowerCase()
    if (part !== 'all') {
      const value = Number(part)
      if (!(value > 0 && value <= 1)) throw new RangeError(`part is 'all' or a fraction above 0 up to 1; got ${JSON.stringify(part)}.`)
    }
    args.part = part
  }
  if (op === 'bridge_out') {
    args.pay_with = choice(args.pay_with, 'pay_with', [TUSD, TAO])
    args.receive = choice(args.receive, 'receive', [STABLE, TAO, ALPHA, BASKET])
    positive(args.amount, op, args.pay_with === TAO)
    if ((args.receive === ALPHA) !== (args.netuid != null)) throw new TypeError('bridge_out: give netuid with receive=alpha, and only then')
    if ((args.receive === BASKET) !== (args.basket != null)) throw new TypeError('bridge_out: give basket with receive=basket, and only then')
    const address = String(args.to_address).trim()
    if (!/^0x[0-9a-fA-F]{40}$/.test(address)) throw new TypeError(`to_address is a 0x address of 20 bytes; got ${JSON.stringify(address)}.`)
    if (/^0x0{40}$/.test(address)) throw new TypeError('to_address is the zero address: nothing can be paid to it.')
    args.to_address = address.toLowerCase()
  }
}

interface RailsPlan {
  call: IntentDescriptor
  spendRao: IntentSpend
  warnings: string[]
  violations: string[]
  preview: Record<string, unknown>
}

/** Prepare the canonical rails intents against one selected block; the runtime rechecks the terms. */
export async function prepareRailsIntent(op: string, args: Record<string, any>, reader: IntentReader, context: IntentContext): Promise<RailsPlan> {
  const block = await reader.blockHash?.() ?? await reader.finalizedHead?.() ?? null
  const query = (pallet: string, item: string, params: unknown[] = []) => reader.query(pallet, item, params, block)
  const runtime = (api: string, method: string, params: unknown[]) => reader.runtimeCall(api, method, params, block)
  const plan: RailsPlan = { call: { pallet: '', call: '', params: {} }, spendRao: null, warnings: [], violations: [], preview: {} }
  const holds = async (account: string, amount: bigint) => {
    const held = integerOf(await query('Tusd', 'Balances', [account]))
    if (amount > held) plan.violations.push(`the account holds ${tusdText(held)}`)
  }
  const positions = async (holder: string) => {
    if (!reader.queryMap) throw new Error(`${op} needs a reader that can list storage maps`)
    // In whole 1e-18ths, not a float of the shares: a float rounds a large count up past
    // what is held.
    const scaled = args.part === 'all' ? null : BigInt(Number(args.part).toFixed(18).replace('.', ''))
    const out: Array<[number, bigint, bigint, bigint]> = []
    for (const [key, value] of await reader.queryMap('LiquidityBook', 'Positions', [holder])) {
      const shares = integerOf(value)
      if (!shares) continue
      const bin = Number(Array.isArray(key) ? key[key.length - 1] : key)
      const part = scaled == null ? shares : shares * scaled / 10n ** 18n
      const take = part < shares ? part : shares
      const record = await query('LiquidityBook', 'Bins', [bin]) as Record<string, unknown> | null
      const total = record ? integerOf(record.shares) : 0n
      if (!take || !total) continue
      // A bin pays out as if its virtual shares were held too.
      const all = total + VIRTUAL_SHARES
      out.push([bin, take, integerOf(record!.tao) * take / all, integerOf(record!.tusd) * take / all])
    }
    return out
  }
  switch (op) {
    case 'transfer_tusd': {
      const amount = positive(args.amount_tusd, op)
      plan.call = { pallet: 'Tusd', call: 'transfer', params: { dest: args.dest_ss58, amount } }
      plan.spendRao = 'unbounded'
      await holds(context.coldkey, amount)
      break
    }
    case 'swap_pool': {
      const sellsTao = args.sell === TAO, amount = positive(args.amount, op, sellsTao)
      const quote = await runtime('LiquidityBookApi', sellsTao ? 'quote_tao_for_tusd' : 'quote_tusd_for_tao', [amount])
      if (quote == null) throw new Error('the pool cannot make this swap: it is empty, or pays nothing')
      const received = integerOf(quote), minimum = less(received, args.rate_tolerance)
      plan.call = { pallet: 'LiquidityBook', call: sellsTao ? 'swap_tao_for_tusd' : 'swap_tusd_for_tao', params: { amount_in: amount, min_out: minimum } }
      plan.spendRao = sellsTao ? amount : 'unbounded'
      const show = (units: bigint) => sellsTao ? tusdFromUnits(units) : Balance.fromRao(units).taoString
      plan.preview = { receive: show(received), minimum: show(minimum) }
      // The chain refuses a swap while the pool is stopped; its quote does not say so.
      if (!await query('LiquidityBook', 'Enabled')) plan.violations.push('the pool is disabled')
      break
    }
    case 'add_pool_liquidity': {
      const tao = positive(args.amount_tao, op, true), tusd = positive(args.amount_tusd, op), n = Number(args.bins)
      const active = Number(integerOf(await query('LiquidityBook', 'ActiveId')))
      if (!active) throw new Error("the pool is empty: its first deposit opens it at the oracle's price; make it with a raw LiquidityBook.add_liquidity call")
      const share = (total: bigint, i: number) => total / BigInt(n) + (BigInt(i) < total % BigInt(n) ? 1n : 0n)
      const bins = [
        ...Array.from({ length: n }, (_, i) => ({ id: active - n + i, tao: 0n, tusd: share(tusd, i) })),
        ...Array.from({ length: n }, (_, i) => ({ id: active + 1 + i, tao: share(tao, i), tusd: 0n })),
      ].filter(bin => bin.tao || bin.tusd)
      plan.call = { pallet: 'LiquidityBook', call: 'add_liquidity', params: { bins, expected_active: active, max_drift: 0 } }
      // tUSD leaves the signer too: a TAO spend cap cannot bound it.
      plan.spendRao = tusd ? 'unbounded' : tao
      if (!await query('LiquidityBook', 'Enabled')) plan.violations.push('the pool is disabled')
      else await holds(context.coldkey, tusd)
      // The chain refuses a bin worth less than $10; TAO above the price counts at the
      // market's price, which the planner does not read: the tUSD side is checked here.
      // A top-up of a position that is worth $10 already is fine: a warning, not a block.
      if (tusd && tusd / BigInt(n) < MIN_BIN_VALUE) plan.warnings.push(`each tUSD bin gets ${tusdText(tusd / BigInt(n))}: the chain refuses it unless the position in the bin is worth $10 with it`)
      break
    }
    case 'remove_pool_liquidity': {
      const held = await positions(context.coldkey)
      if (!held.length) throw new Error('there is no liquidity to redeem')
      // One call redeems at most MAX_REMOVED_BINS bins: more go as several calls in one
      // batch, all or none, so that no position is left behind.
      // A call pays its tUSD only if the account then holds at least `Tusd.MinBalance`;
      // below that the pool keeps it, and a tUSD minimum would fail the call every time.
      // Such a call asks for no tUSD. The calls run in order, so each counts what the
      // earlier ones surely paid.
      let tusdHeld = integerOf(await query('Tusd', 'Balances', [context.coldkey]))
      if (!reader.constant) throw new Error(`${op} needs a reader that can read constants`)
      const least = integerOf(await reader.constant('Tusd', 'MinBalance', block ?? undefined))
      const removals: IntentDescriptor[] = []
      let kept = 0n
      for (let start = 0; start < held.length; start += MAX_REMOVED_BINS) {
        const chunk = held.slice(start, start + MAX_REMOVED_BINS)
        const sum = (i: 2 | 3) => chunk.reduce((total, row) => total + row[i], 0n)
        const tusd = sum(3)
        let minTusd = less(tusd, args.rate_tolerance)
        // Any payout of at least `minTusd` arrives only if held + minTusd reaches the
        // minimum; else a payout between the two would stay in the pool.
        if (minTusd && tusdHeld + minTusd < least) minTusd = 0n
        if (tusd && !minTusd) kept += tusd
        tusdHeld += minTusd
        removals.push({ pallet: 'LiquidityBook', call: 'remove_liquidity', params: { bins: chunk.map(([bin, shares]) => [bin, shares]), min_tao: less(sum(2), args.rate_tolerance), min_tusd: minTusd } })
      }
      plan.call = removals.length === 1 ? removals[0] : { pallet: 'Utility', call: 'batch_all', params: { calls: removals } }
      plan.spendRao = null
      if (kept) plan.warnings.push(`~${tusdText(kept)} of the payout may stay in the pool: the pool pays no tUSD that would leave the account below the tUSD minimum balance (Tusd.MinBalance), so no tUSD minimum is set for it`)
      break
    }
    case 'bridge_out': {
      const paysTao = args.pay_with === TAO, amount = positive(args.amount, op, paysTao)
      const to = args.to_address
      const destination = args.receive === STABLE ? { Stable: { to, coin: Number(args.coin ?? 0) } }
        : args.receive === TAO ? { Tao: { to } }
        : args.receive === BASKET ? { Basket: { basket: args.basket, to } }
        : { Alpha: { netuid: args.netuid, to } }
      const source = paysTao ? 'Tao' : 'Tusd'
      const quote = await runtime('RailsApi', 'quote_bridge_out', [context.coldkey, args.bridge, source, amount, destination]) as Record<string, unknown> | null
      if (quote == null || 'Err' in quote) {
        const error = chainErrorFromDispatch(quote?.Err ?? 'Unknown dispatch error')
        throw new Error(`the hub would refuse this payment: ${error.name ?? error.message}`)
      }
      const received = integerOf(quote.Ok), minimum = less(received, args.rate_tolerance)
      plan.call = { pallet: 'Rails', call: 'bridge_out', params: { bridge: args.bridge, source, amount, destination, min_out: minimum } }
      plan.spendRao = paysTao ? amount : 'unbounded'
      plan.preview = { receive: tusdFromUnits(received), minimum: tusdFromUnits(minimum), to }
      break
    }
    default: throw new RangeError(`not a rails intent: ${op}`)
  }
  return plan
}
