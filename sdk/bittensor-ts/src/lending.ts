import { Balance, RAO_PER_TAO } from './balance'
import { missingMetadataFeature, withBigIntJson, type ChainRecord } from './reads/base'
import { unwrapLendingResult, type ModuleErrorProvider } from './reads/lending'
import { ChainError } from './transport'
import type { IntentContext, IntentDescriptor, IntentReader, IntentSpend } from './intents'

const U32_MAX = (1n << 32n) - 1n
const U64_MAX = (1n << 64n) - 1n
const NO_LENDING = 'Lending pallet runtime API is unavailable on this runtime'
const LONG_SIZE_ERRORS = new Set(['BelowMinNotional', 'LongInterestCapExceeded', 'InvalidAmount'])
const SHORT_FUNDING_KINDS: Readonly<Record<string, 'Lift' | 'Mint'>> = { lift: 'Lift', mint: 'Mint' }
const YIELD_MULTIPLIER_BOUNDS = [0n, 1000n] as const

const SHORT_PARAM_BOUNDS: Readonly<Record<string, readonly [bigint, bigint]>> = {
  cover_bps: [10_000n, 100_000n],
  max_short_share_bps: [1n, U32_MAX],
  max_short_duration_blocks: [7_200n, U32_MAX],
}

const LONG_PARAM_BOUNDS: Readonly<Record<string, readonly [bigint, bigint]>> = {
  dump_cover_bps: [0n, 100_000n],
  max_long_share_bps: [1n, 90_000n],
  max_long_duration_blocks: [7_200n, U32_MAX],
  apr_bps: [1n, 10_000n],
  rate_cap_bps: [1n, 10_000_000n],
}

const LENDING_PARAM_BOUNDS: Readonly<Record<string, readonly [bigint, bigint]>> = {
  min_notional: [RAO_PER_TAO / 10n, 10_000n * RAO_PER_TAO],
  apr_bps: [1n, 10_000n],
  yield_margin_bps: [0n, 10_000n],
  rate_cap_bps: [1n, 10_000_000n],
  charge_interval_blocks: [1n, 7_200n],
}

export interface LendingPlan {
  call: IntentDescriptor
  spendRao?: IntentSpend
  warnings: string[]
  violations: string[]
  effects: string[]
  requiredFreeByAccount?: Array<{ address: string; requiredRao: bigint; availableRao: bigint }>
  preview: Record<string, unknown>
}

interface Rational {
  readonly num: bigint
  readonly den: bigint
}

function parseDecimalRatio(value: number): Rational {
  const text = String(value).trim()
  const match = /^([+-]?)(\d+)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$/.exec(text)
  if (!match) throw new RangeError(`invalid rate tolerance ${value}`)
  const sign = match[1] === '-' ? -1n : 1n
  const whole = match[2] ?? '0'
  const frac = match[3] ?? ''
  const exp = Number.parseInt(match[4] ?? '0', 10)
  const digits = BigInt(whole + frac)
  const scale = exp - frac.length
  if (scale >= 0) return { num: sign * digits * (10n ** BigInt(scale)), den: 1n }
  return { num: sign * digits, den: 10n ** BigInt(-scale) }
}

function onePlusRatio(tolerance: number): Rational {
  const r = parseDecimalRatio(tolerance)
  return { num: r.den + r.num, den: r.den }
}

function oneMinusRatio(tolerance: number): Rational {
  const r = parseDecimalRatio(tolerance)
  return { num: r.den - r.num, den: r.den }
}

function ceilMulRatio(value: bigint, ratio: Rational): bigint {
  return (value * ratio.num + ratio.den - 1n) / ratio.den
}

function floorMulRatio(value: bigint, ratio: Rational): bigint {
  return (value * ratio.num) / ratio.den
}

function floorDivRatio(value: bigint, ratio: Rational): bigint {
  return (value * ratio.den) / ratio.num
}

function unsigned(value: unknown, name: string): bigint {
  if (typeof value === 'number') {
    if (!Number.isSafeInteger(value) || value < 0) throw new RangeError(`${name} must be a safe nonnegative integer`)
    return BigInt(value)
  }
  if (typeof value === 'bigint') {
    if (value < 0n) throw new RangeError(`${name} must be nonnegative`)
    return value
  }
  if (typeof value === 'string' && /^\d+$/.test(value)) return BigInt(value)
  throw new TypeError(`${name} must be a nonnegative integer`)
}

function u64(value: unknown, name: string): bigint {
  const out = unsigned(value, name)
  if (out > U64_MAX) throw new RangeError(`${name} exceeds u64`)
  return out
}

function dec(rao: bigint, netuid = 0): string {
  return Balance.fromRao(rao, netuid).amountString
}

async function lendingRuntime(reader: IntentReader, method: string, params: unknown[], block?: string): Promise<unknown> {
  try {
    return await reader.runtimeCall('LendingRuntimeApi', method, params, block)
  } catch (error) {
    if (missingMetadataFeature(error)) throw new Error(NO_LENDING)
    throw error
  }
}

function errorProvider(reader: IntentReader, block?: string): ModuleErrorProvider {
  return { moduleError: reader.moduleError ? (pallet, error) => reader.moduleError!(pallet, error, block) : undefined }
}

async function quoteLending(reader: IntentReader, method: string, params: unknown[], block?: string): Promise<ChainRecord> {
  return unwrapLendingResult<ChainRecord>(errorProvider(reader, block), await lendingRuntime(reader, method, params, block))
}

async function longQuoteOrSizeError(reader: IntentReader, method: string, netuid: number, liftedTao: bigint, collateral: bigint, block?: string): Promise<ChainRecord | ChainError> {
  try {
    return await quoteLending(reader, method, [netuid, liftedTao, collateral], block)
  } catch (error) {
    const chainErrorName = error instanceof ChainError
      ? (error.chainError?.name ?? (error.details as { name?: string } | undefined)?.name ?? error.name)
      : undefined
    if (error instanceof ChainError && chainErrorName && LONG_SIZE_ERRORS.has(chainErrorName)) return error
    throw error
  }
}

function longCovered(quote: ChainRecord | ChainError, collateral: bigint): boolean {
  if (quote instanceof ChainError) return false
  const required = unsigned(quote.required_alpha, 'required_alpha')
  if (required >= U64_MAX) return false
  return collateral + unsigned(quote.lifted_alpha, 'lifted_alpha') >= required
}

async function leastLongCollateral(reader: IntentReader, method: string, netuid: number, liftedTao: bigint, block?: string): Promise<bigint | null> {
  const quote = await quoteLending(reader, method, [netuid, liftedTao, 0n], block)
  const initialReq = unsigned(quote.required_alpha, 'required_alpha')
  if (initialReq === 0n) return 0n
  if (!longCovered(quote, 0n) && initialReq >= U64_MAX) return null
  let high = initialReq > 1n ? initialReq : 1n
  let coveredHigh = false
  for (let step = 0; step < 16; step += 1) {
    const probe = await longQuoteOrSizeError(reader, method, netuid, liftedTao, high, block)
    if (longCovered(probe, high)) {
      coveredHigh = true
      break
    }
    if (probe instanceof ChainError) throw probe
    const nextReq = unsigned(probe.required_alpha, 'required_alpha')
    if (nextReq >= U64_MAX) return null
    high = nextReq > high + 1n ? nextReq : high + 1n
  }
  if (!coveredHigh) return null
  let low = 0n, best = high
  while (low <= high) {
    const mid = (low + high) / 2n
    const probe = await longQuoteOrSizeError(reader, method, netuid, liftedTao, mid, block)
    if (longCovered(probe, mid)) {
      best = mid
      high = mid - 1n
    } else {
      low = mid + 1n
    }
  }
  return best
}

async function mostBorrowableTao(reader: IntentReader, method: string, netuid: number, collateral: bigint, block?: string): Promise<bigint> {
  const market = await lendingRuntime(reader, 'market', [netuid], block) as ChainRecord | null
  if (!market) throw new RangeError(`netuid ${netuid} does not exist`)
  const room = unsigned(market.long_cap_room ?? 0n, 'long_cap_room')
  if (room <= 0n || collateral <= 0n) return 0n
  let low = 1n, high = room, best = 0n
  while (low <= high) {
    const mid = (low + high) / 2n
    const probe = await longQuoteOrSizeError(reader, method, netuid, mid, collateral, block)
    if (longCovered(probe, collateral)) {
      best = mid
      low = mid + 1n
    } else {
      high = mid - 1n
    }
  }
  return best
}

async function freeRao(reader: IntentReader, address: string, block?: string): Promise<bigint> {
  const account = await reader.query('System', 'Account', [address], block) as ChainRecord | null
  return unsigned(account?.data?.free ?? 0n, 'free balance')
}

async function stakedRao(reader: IntentReader, hotkey: string, coldkey: string, netuid: number, block?: string): Promise<bigint> {
  const info = await reader.runtimeCall('StakeInfoRuntimeApi', 'get_stake_info_for_hotkey_coldkey_netuid', [hotkey, coldkey, netuid], block) as ChainRecord | null
  return unsigned(info?.stake ?? 0n, 'stake')
}

async function baseRateEffect(reader: IntentReader, netuid: number, side: 'short' | 'long', block?: string): Promise<string[]> {
  try {
    const market = await lendingRuntime(reader, 'market', [netuid], block) as ChainRecord | null
    if (!market) return []
    const bps = Number(unsigned(market[side === 'short' ? 'base_rate_bps' : 'long_base_rate_bps'], 'rate bps'))
    return [`interest from ${(bps / 100).toFixed(2)}% a year`]
  } catch {
    return []
  }
}

function checkBounds(group: Record<string, bigint>, bounds: Readonly<Record<string, readonly [bigint, bigint]>>, checkRateOrder = false): void {
  for (const [name, [low, high]] of Object.entries(bounds)) {
    const value = group[name]!
    if (value < low || value > high) throw new RangeError(`${name} must be from ${low} to ${high}, got ${value}`)
  }
  if (checkRateOrder && group.rate_cap_bps! < group.apr_bps!) {
    throw new RangeError(`rate_cap_bps (${group.rate_cap_bps}) must be at least apr_bps (${group.apr_bps})`)
  }
}

function numericValues(raw: Record<string, unknown>, keys: string[]): Record<string, bigint> {
  return Object.fromEntries(keys.map(name => [name, unsigned(raw[name], name)]))
}

function numberSafe(value: bigint): number | bigint {
  return value <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(value) : value
}

function serializeGroup(group: Record<string, bigint>): Record<string, number | bigint> {
  return Object.fromEntries(Object.entries(group).map(([key, value]) => [key, key === 'min_notional' ? value : numberSafe(value)]))
}

/** Validate Lending-specific cross-field arguments synchronously before RPC calls. */
export function normalizeLendingArguments(op: string, args: Record<string, any>): void {
  if (op === 'open_long' || op === 'open_buy_long') {
    if ((args.tao == null) === (args.alpha == null)) throw new RangeError('pass --tao or --alpha, not both')
    if (args.collateral != null && args.alpha != null) throw new RangeError('pass --alpha or --collateral, not both: --alpha already names the alpha to lock')
  } else if (op === 'set_short_funding') {
    const kind = String(args.kind ?? '').trim().toLowerCase()
    if (!(kind in SHORT_FUNDING_KINDS)) throw new RangeError(`${op}: kind must be one of lift, mint, got ${kind}`)
    args.kind = kind
  } else if (op === 'set_short_yield_per_root_proportion' || op === 'set_long_yield_per_root_proportion') {
    const mult = unsigned(args.multiplier, 'multiplier')
    if (mult < YIELD_MULTIPLIER_BOUNDS[0] || mult > YIELD_MULTIPLIER_BOUNDS[1]) {
      throw new RangeError(`${op}: multiplier must be from ${YIELD_MULTIPLIER_BOUNDS[0]} to ${YIELD_MULTIPLIER_BOUNDS[1]}, got ${mult}`)
    }
    args.multiplier = Number(mult)
  } else if (op === 'set_short_params' || op === 'set_long_params' || op === 'set_lending_params') {
    const keys = op === 'set_short_params'
      ? Object.keys(SHORT_PARAM_BOUNDS)
      : op === 'set_long_params'
        ? Object.keys(LONG_PARAM_BOUNDS)
        : ['min_notional_tao', 'apr_bps', 'yield_margin_bps', 'rate_cap_bps', 'charge_interval_blocks']
    if (!keys.some(key => args[key] != null)) {
      throw new RangeError(`${op}: pass at least one parameter to change; the others keep their value`)
    }
  }
}

async function prepareOpenLong(op: 'open_long' | 'open_buy_long', a: Record<string, any>, reader: IntentReader, context: IntentContext, block?: string): Promise<LendingPlan> {
  const quoteMethod = op === 'open_buy_long' ? 'quote_open_buy_long' : 'quote_open_long'
  const tol = a.rate_tolerance ?? 0.05
  const warnings: string[] = []
  const violations: string[] = []
  let liftedTao: bigint
  let collateralRao: bigint

  if (a.tao != null) {
    liftedTao = (a.tao as Balance).rao
    const least = await leastLongCollateral(reader, quoteMethod, a.netuid, liftedTao, block)
    if (least == null) throw new RangeError(`no collateral covers a loan of ${a.tao} on netuid ${a.netuid}`)
    collateralRao = a.collateral != null ? (a.collateral as Balance).rao : ceilMulRatio(least, onePlusRatio(tol))
  } else {
    collateralRao = (a.alpha as Balance).rao
    liftedTao = await mostBorrowableTao(reader, quoteMethod, a.netuid, floorDivRatio(collateralRao, onePlusRatio(tol)), block)
    if (liftedTao <= 0n) throw new RangeError(`${a.alpha} on netuid ${a.netuid} cannot borrow: the cover or the lift cap leaves no loan`)
  }

  const [quote, stake, rateEffects] = await Promise.all([
    quoteLending(reader, quoteMethod, [a.netuid, liftedTao, collateralRao], block),
    stakedRao(reader, a.hotkey_ss58, context.coldkey, a.netuid, block),
    baseRateEffect(reader, a.netuid, 'long', block),
  ])
  if (stake < collateralRao) {
    violations.push(`the stake on ${a.hotkey_ss58} on netuid ${a.netuid} is ${Balance.fromRao(stake, a.netuid)}; it cannot lock ${Balance.fromRao(collateralRao, a.netuid)}`)
  }
  if (!longCovered(quote, collateralRao)) {
    violations.push(`the collateral ${Balance.fromRao(collateralRao, a.netuid)} does not meet the cover of this loan now`)
  }

  const liftedAlpha = unsigned(quote.lifted_alpha, 'lifted_alpha')
  const commonParams = { netuid: a.netuid, lifted_tao: liftedTao, collateral_alpha: collateralRao, hotkey: a.hotkey_ss58 }
  if (op === 'open_buy_long') {
    const boughtAlpha = unsigned(quote.alpha_bought, 'alpha_bought')
    const minAlphaOut = floorMulRatio(boughtAlpha, oneMinusRatio(tol))
    return {
      call: { pallet: 'Lending', call: 'open_buy_long', params: { ...commonParams, min_alpha_out: minAlphaOut } },
      spendRao: 'unbounded',
      warnings,
      violations,
      effects: [`borrow ${Balance.fromRao(liftedTao)} to buy ~${Balance.fromRao(boughtAlpha, a.netuid)} against ${Balance.fromRao(collateralRao, a.netuid)}`, ...rateEffects],
      preview: withBigIntJson({
        borrowed_tao: dec(liftedTao),
        borrowed_rao: liftedTao,
        collateral_alpha: dec(collateralRao, a.netuid),
        collateral_rao: collateralRao,
        bought_alpha: dec(boughtAlpha, a.netuid),
        bought_alpha_rao: boughtAlpha,
        min_alpha_out: dec(minAlphaOut, a.netuid),
        min_alpha_out_rao: minAlphaOut,
        lifted_alpha: dec(liftedAlpha, a.netuid),
        lifted_alpha_rao: liftedAlpha,
      }),
    }
  }
  return {
    call: { pallet: 'Lending', call: 'open_long', params: commonParams },
    spendRao: 'unbounded',
    warnings,
    violations,
    effects: [`borrow ${Balance.fromRao(liftedTao)} against ${Balance.fromRao(collateralRao, a.netuid)} on ${a.hotkey_ss58}`, ...rateEffects],
    preview: withBigIntJson({
      borrowed_tao: dec(liftedTao),
      borrowed_rao: liftedTao,
      collateral_alpha: dec(collateralRao, a.netuid),
      collateral_rao: collateralRao,
      lifted_alpha: dec(liftedAlpha, a.netuid),
      lifted_alpha_rao: liftedAlpha,
    }),
  }
}

/** Prepare any Lending user or root-admin intent against a consistent chain snapshot. */
export async function prepareLendingIntent(op: string, a: Record<string, any>, reader: IntentReader, context: IntentContext): Promise<LendingPlan> {
  const block = await reader.blockHash?.() ?? await reader.finalizedHead?.()
  const tol = a.rate_tolerance ?? 0.05

  switch (op) {
    case 'open_short': {
      const q = (a.alpha as Balance).rao
      const [quote, free, rateEffects] = await Promise.all([
        quoteLending(reader, 'quote_open_short', [a.netuid, q], block),
        freeRao(reader, context.coldkey, block),
        baseRateEffect(reader, a.netuid, 'short', block),
      ])
      const proceeds = unsigned(quote.proceeds, 'proceeds')
      const cover = unsigned(quote.cover, 'cover')
      const least = unsigned(quote.min_collateral, 'min_collateral')
      const minTaoOut = floorMulRatio(proceeds, oneMinusRatio(tol))
      let collateralRao: bigint
      if (a.collateral != null) {
        collateralRao = (a.collateral as Balance).rao
      } else {
        const cushioned = ceilMulRatio(cover, onePlusRatio(tol))
        collateralRao = cushioned > minTaoOut ? cushioned - minTaoOut : 0n
      }
      const violations: string[] = []
      if (collateralRao < least) violations.push(`the collateral ${Balance.fromRao(collateralRao)} is below the ${Balance.fromRao(least)} the cover needs now`)
      if (free < collateralRao) violations.push(`the free balance ${Balance.fromRao(free)} cannot pay the ${Balance.fromRao(collateralRao)} of collateral this short locks`)
      return {
        call: { pallet: 'Lending', call: 'open_short', params: { netuid: a.netuid, q, collateral: collateralRao, min_tao_out: minTaoOut } },
        spendRao: collateralRao,
        warnings: [],
        violations,
        effects: [`short ${Balance.fromRao(q, a.netuid)} on netuid ${a.netuid} locking ${Balance.fromRao(collateralRao)} collateral`, ...rateEffects],
        requiredFreeByAccount: [{ address: context.coldkey, requiredRao: collateralRao, availableRao: free }],
        preview: withBigIntJson({
          proceeds_tao: dec(proceeds),
          proceeds_rao: proceeds,
          min_tao_out: dec(minTaoOut),
          min_tao_out_rao: minTaoOut,
          cover_tao: dec(cover),
          cover_rao: cover,
          min_collateral_tao: dec(least),
          min_collateral_rao: least,
          collateral_tao: dec(collateralRao),
          collateral_rao: collateralRao,
        }),
      }
    }
    case 'open_short_with_root_stake': {
      const q = (a.alpha as Balance).rao
      const hotkey = String(a.hotkey_ss58)
      const [quote, freeRoot, rateEffects] = await Promise.all([
        quoteLending(reader, 'quote_open_short', [a.netuid, q], block),
        stakedRao(reader, hotkey, context.coldkey, 0, block),
        baseRateEffect(reader, a.netuid, 'short', block),
      ])
      const proceeds = unsigned(quote.proceeds, 'proceeds')
      const cover = unsigned(quote.cover, 'cover')
      const least = unsigned(quote.min_collateral, 'min_collateral')
      const minTaoOut = floorMulRatio(proceeds, oneMinusRatio(tol))
      let collateralRao: bigint
      if (a.collateral != null) {
        collateralRao = (a.collateral as Balance).rao
      } else {
        const cushioned = ceilMulRatio(cover, onePlusRatio(tol))
        collateralRao = cushioned > minTaoOut ? cushioned - minTaoOut : 0n
      }
      const violations: string[] = []
      if (collateralRao < least) violations.push(`the collateral ${Balance.fromRao(collateralRao)} is below the ${Balance.fromRao(least)} the cover needs now`)
      if (freeRoot < collateralRao) {
        violations.push(
          `the free root stake on ${hotkey} is ${Balance.fromRao(freeRoot)}; it cannot lock ${Balance.fromRao(collateralRao)} of short collateral`,
        )
      }
      return {
        call: {
          pallet: 'Lending',
          call: 'open_short_with_root_stake',
          params: { netuid: a.netuid, q, collateral: collateralRao, min_tao_out: minTaoOut, hotkey },
        },
        spendRao: 'unbounded',
        warnings: [],
        violations,
        effects: [
          `short ${Balance.fromRao(q, a.netuid)} on netuid ${a.netuid} locking ${Balance.fromRao(collateralRao)} of root stake on ${hotkey}`,
          ...rateEffects,
        ],
        preview: withBigIntJson({
          proceeds_tao: dec(proceeds),
          proceeds_rao: proceeds,
          min_tao_out: dec(minTaoOut),
          min_tao_out_rao: minTaoOut,
          cover_tao: dec(cover),
          cover_rao: cover,
          min_collateral_tao: dec(least),
          min_collateral_rao: least,
          collateral_tao: dec(collateralRao),
          collateral_rao: collateralRao,
          hotkey,
        }),
      }
    }
    case 'close_short': {
      const quote = await quoteLending(reader, 'quote_close_short', [context.coldkey, a.netuid], block)
      const interest = unsigned(quote.interest, 'interest')
      const cost = unsigned(quote.cost, 'cost')
      const refund = unsigned(quote.refund, 'refund')
      const maxTaoIn = ceilMulRatio(cost, onePlusRatio(tol))
      return {
        call: { pallet: 'Lending', call: 'close_short', params: { netuid: a.netuid, max_tao_in: maxTaoIn } },
        warnings: [],
        violations: [],
        effects: [`close short on netuid ${a.netuid}; estimated refund ${Balance.fromRao(refund)}`],
        preview: withBigIntJson({
          interest_tao: dec(interest),
          interest_rao: interest,
          buyback_cost_tao: dec(cost),
          buyback_cost_rao: cost,
          max_tao_in: dec(maxTaoIn),
          max_tao_in_rao: maxTaoIn,
          refund_tao: dec(refund),
          refund_rao: refund,
        }),
      }
    }
    case 'open_long':
    case 'open_buy_long':
      return prepareOpenLong(op, a, reader, context, block)
    case 'close_long': {
      const [quote, free] = await Promise.all([
        quoteLending(reader, 'quote_close_long', [context.coldkey, a.netuid], block),
        freeRao(reader, context.coldkey, block),
      ])
      const interest = unsigned(quote.interest_burned, 'interest_burned')
      const sold = unsigned(quote.alpha_sold, 'alpha_sold')
      const repay = unsigned(quote.lifted_tao, 'lifted_tao')
      const returned = unsigned(quote.collateral_returned, 'collateral_returned')
      const violations: string[] = []
      if (free < repay) violations.push(`you need ${Balance.fromRao(repay - free)} more TAO: the close repays ${Balance.fromRao(repay)} and the free balance is ${Balance.fromRao(free)}`)
      return {
        call: { pallet: 'Lending', call: 'close_long', params: { netuid: a.netuid } },
        warnings: [],
        violations,
        effects: [`repay ${Balance.fromRao(repay)} and return ~${Balance.fromRao(returned, a.netuid)} to stake`],
        requiredFreeByAccount: [{ address: context.coldkey, requiredRao: repay, availableRao: free }],
        preview: withBigIntJson({
          interest_tao: dec(interest),
          interest_rao: interest,
          interest_alpha_sold: dec(sold, a.netuid),
          interest_alpha_sold_rao: sold,
          repay_tao: dec(repay),
          repay_rao: repay,
          collateral_returned_alpha: dec(returned, a.netuid),
          collateral_returned_rao: returned,
        }),
      }
    }
    case 'close_buy_long': {
      const quote = await quoteLending(reader, 'quote_close_buy_long', [context.coldkey, a.netuid], block)
      const interest = unsigned(quote.interest_burned, 'interest_burned')
      const interestSold = unsigned(quote.interest_alpha_sold, 'interest_alpha_sold')
      const repay = unsigned(quote.lifted_tao, 'lifted_tao')
      const repaySold = unsigned(quote.alpha_sold, 'alpha_sold')
      const returned = unsigned(quote.collateral_returned, 'collateral_returned')
      return {
        call: { pallet: 'Lending', call: 'close_buy_long', params: { netuid: a.netuid } },
        warnings: [],
        violations: [],
        effects: [`close buying long on netuid ${a.netuid}; estimated return ~${Balance.fromRao(returned, a.netuid)}`],
        preview: withBigIntJson({
          interest_tao: dec(interest),
          interest_rao: interest,
          interest_alpha_sold: dec(interestSold, a.netuid),
          interest_alpha_sold_rao: interestSold,
          repay_tao: dec(repay),
          repay_rao: repay,
          repay_alpha_sold: dec(repaySold, a.netuid),
          repay_alpha_sold_rao: repaySold,
          collateral_returned_alpha: dec(returned, a.netuid),
          collateral_returned_rao: returned,
        }),
      }
    }
    case 'set_shorting_enabled':
      return { call: { pallet: 'Lending', call: 'set_is_shorting_enabled', params: { enabled: a.enabled } }, warnings: [], violations: [], effects: [`${a.enabled ? 'allow' : 'stop'} the opening of shorts`], preview: {} }
    case 'set_longing_enabled':
      return { call: { pallet: 'Lending', call: 'set_is_longing_enabled', params: { enabled: a.enabled } }, warnings: [], violations: [], effects: [`${a.enabled ? 'allow' : 'stop'} the opening of longs`], preview: {} }
    case 'set_buy_longing_enabled':
      return { call: { pallet: 'Lending', call: 'set_is_buy_longing_enabled', params: { enabled: a.enabled } }, warnings: [], violations: [], effects: [`${a.enabled ? 'allow' : 'stop'} the opening of buying longs`], preview: {} }
    case 'set_short_funding':
      return { call: { pallet: 'Lending', call: 'set_short_funding', params: { kind: SHORT_FUNDING_KINDS[a.kind]! } }, warnings: [], violations: [], effects: [`fund new shorts by ${a.kind === 'lift' ? 'lifting from the pool' : 'minting'}`], preview: {} }
    case 'set_short_yield_per_root_proportion':
    case 'set_long_yield_per_root_proportion':
      return { call: { pallet: 'Lending', call: op, params: { multiplier: Number(a.multiplier) } }, warnings: [], violations: [], effects: [`set ${op === 'set_short_yield_per_root_proportion' ? 'short' : 'long'} yield multiplier to ${a.multiplier}`], preview: {} }
    case 'set_short_params': {
      const current = await lendingRuntime(reader, 'params', [], block) as ChainRecord
      const keys = Object.keys(SHORT_PARAM_BOUNDS)
      const live = numericValues(current.short as Record<string, unknown>, keys)
      const given = Object.fromEntries(keys.filter(key => a[key] != null).map(key => [key, unsigned(a[key], key)]))
      const updated = { ...live, ...given }
      checkBounds(updated, SHORT_PARAM_BOUNDS)
      const params = serializeGroup(updated)
      return {
        call: { pallet: 'Lending', call: 'set_short_params', params: { params } },
        warnings: [],
        violations: [],
        effects: Object.keys(given).map(key => `set short.${key} to ${updated[key]}`),
        preview: { in_force: serializeGroup(live), new: params },
      }
    }
    case 'set_long_params': {
      const current = await lendingRuntime(reader, 'long_params', [], block) as ChainRecord
      const keys = Object.keys(LONG_PARAM_BOUNDS)
      const live = numericValues(current.long as Record<string, unknown>, keys)
      const given = Object.fromEntries(keys.filter(key => a[key] != null).map(key => [key, unsigned(a[key], key)]))
      const updated = { ...live, ...given }
      checkBounds(updated, LONG_PARAM_BOUNDS, true)
      const params = serializeGroup(updated)
      return {
        call: { pallet: 'Lending', call: 'set_long_params', params: { params } },
        warnings: [],
        violations: [],
        effects: Object.keys(given).map(key => `set long.${key} to ${updated[key]}`),
        preview: { in_force: serializeGroup(live), new: params },
      }
    }
    case 'set_lending_params': {
      const current = await lendingRuntime(reader, 'params', [], block) as ChainRecord
      const keys = Object.keys(LENDING_PARAM_BOUNDS)
      const live = numericValues(current.lending as Record<string, unknown>, keys)
      const given: Record<string, bigint> = {}
      for (const key of ['apr_bps', 'yield_margin_bps', 'rate_cap_bps', 'charge_interval_blocks']) {
        if (a[key] != null) given[key] = unsigned(a[key], key)
      }
      if (a.min_notional_tao != null) given.min_notional = (a.min_notional_tao as Balance).rao
      const updated = { ...live, ...given }
      checkBounds(updated, LENDING_PARAM_BOUNDS, true)
      const raised = (['apr_bps', 'rate_cap_bps'] as const).filter(key => updated[key]! > live[key]!)
      const params = serializeGroup(updated)
      return {
        call: { pallet: 'Lending', call: 'set_lending_params', params: { params } },
        warnings: raised.length ? [`this change raises ${raised.join(', ')}: it is live at once, and open positions pay the higher rate from the next block`] : [],
        violations: [],
        effects: Object.keys(given).map(key => `set lending.${key} to ${key === 'min_notional' ? Balance.fromRao(updated[key]!) : updated[key]}`),
        preview: { in_force: serializeGroup(live), new: params },
      }
    }
    default:
      throw new RangeError(`unknown Lending operation ${op}`)
  }
}
