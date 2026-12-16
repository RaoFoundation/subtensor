import { Balance } from '../balance'
import { chainErrorFromDispatch, type ChainErrorInfo } from '../chain-errors'
import { ChainError } from '../transport'
import type { ScaleValue } from '../types'
import { type ChainRecord, type ReadView, missingMetadataFeature, api, bal, fixed, integer, num, withBigIntJson } from './base'

const LENDING_API = 'LendingRuntimeApi'

function shortKind(kind: unknown): 'lift' | 'mint' {
  if (kind === 'Lift' || (kind != null && typeof kind === 'object' && 'Lift' in (kind as Record<string, unknown>))) return 'lift'
  return 'mint'
}

function shortRecord(view: ReadView, coldkey: string, info: ChainRecord) {
  const pos = info.position ?? {}
  const netuid = num(info.netuid)
  return {
    netuid,
    coldkey,
    kind: shortKind(pos.kind),
    amount_alpha: bal(view, pos.q, netuid),
    proceeds_tao: bal(view, pos.proceeds),
    collateral_tao: bal(view, pos.collateral),
    lifted_tao: bal(view, pos.lifted_tao ?? 0),
    debt_value_tao: bal(view, info.notional),
    rate_bps: num(info.rate_bps),
    opened_at: num(pos.opened_at),
    charge_by: num(pos.charge_by),
    ends_from: num(info.ends_from),
    ends_by: num(info.ends_by),
    custody: String(info.custody ?? ''),
  }
}

function longRecord(view: ReadView, coldkey: string, info: ChainRecord) {
  const pos = info.position ?? {}
  const netuid = num(info.netuid)
  return {
    netuid,
    coldkey,
    hotkey: String(pos.hotkey ?? ''),
    amount_tao: bal(view, pos.lifted_tao),
    lifted_alpha: bal(view, pos.lifted_alpha, netuid),
    collateral_alpha: bal(view, pos.collateral, netuid),
    collateral_value_tao: bal(view, info.sale_value),
    rate_bps: num(info.rate_bps),
    opened_at: num(pos.opened_at),
    charge_by: num(pos.charge_by),
    ends_from: num(info.ends_from),
    ends_by: num(info.ends_by),
  }
}

export interface ModuleErrorProvider {
  moduleError?: (pallet: number, error: number) => Promise<{ name: string; docs: readonly string[] }>
}

async function resolveModuleError(view: ModuleErrorProvider, err: unknown): Promise<ChainErrorInfo> {
  let info = chainErrorFromDispatch(err)
  const mod = (err as { Module?: { index?: unknown; error?: unknown } })?.Module
  if (mod && view.moduleError && mod.index != null && mod.error != null) {
    const idx = num(mod.index)
    const rawErr = Array.isArray(mod.error) ? mod.error[0] : mod.error instanceof Uint8Array ? mod.error[0] : mod.error
    const errIdx = typeof rawErr === 'string' && rawErr.startsWith('0x') ? Number.parseInt(rawErr.slice(2, 4), 16) : num(rawErr)
    try {
      const resolved = await view.moduleError(idx, errIdx)
      info = chainErrorFromDispatch(err, () => resolved)
    } catch { /* keep generic dispatch classification when metadata is unavailable */ }
  }
  return info
}

export async function unwrapLendingResult<T = ChainRecord>(view: ModuleErrorProvider, value: unknown): Promise<T> {
  if (value != null && typeof value === 'object') {
    const obj = value as Record<string, unknown>
    if ('Err' in obj || 'err' in obj) {
      const info = await resolveModuleError(view, obj.Err ?? obj.err)
      throw new ChainError(info.name ? `${info.name}: ${info.message}` : info.message, info)
    }
    if ('Ok' in obj) return obj.Ok as T
    if ('ok' in obj) return obj.ok as T
  }
  return value as T
}

async function queryOptional(view: ReadView, item: string): Promise<unknown> {
  try {
    return await view.query(['Lending', item], [])
  } catch (error) {
    if (missingMetadataFeature(error)) return undefined
    throw error
  }
}

async function runtimeOptional(view: ReadView, method: string, params: ScaleValue[]): Promise<unknown> {
  try {
    return await view.runtime(api(LENDING_API, method), params)
  } catch (error) {
    if (missingMetadataFeature(error)) return undefined
    throw error
  }
}

function yieldMultiplier(raw: unknown): number {
  return raw == null ? 2 : num(raw)
}

function shortFundingKind(raw: unknown): 'lift' | 'mint' {
  if (raw === undefined) return 'mint'
  if (raw === null) return 'lift'
  return shortKind(raw)
}

export const lendingReads = {
  lending_params: async (view: ReadView) => {
    view = await view.at()
    const [p, lp, fundingRaw, shortYieldRaw, longYieldRaw] = await Promise.all([
      view.runtime(api(LENDING_API, 'params'), []),
      runtimeOptional(view, 'long_params', []),
      queryOptional(view, 'ShortFunding'),
      queryOptional(view, 'ShortYieldPerRootProportion'),
      queryOptional(view, 'LongYieldPerRootProportion'),
    ])
    const lpObj = lp as ChainRecord | undefined
    return {
      shorting_enabled: Boolean(p?.is_shorting_enabled),
      longing_enabled: Boolean(lpObj?.is_longing_enabled),
      buy_longing_enabled: Boolean(lpObj?.is_buy_longing_enabled),
      short_funding: shortFundingKind(fundingRaw),
      short_yield_per_root_proportion: yieldMultiplier(shortYieldRaw),
      long_yield_per_root_proportion: yieldMultiplier(longYieldRaw),
      short: {
        cover_bps: num(p?.short?.cover_bps),
        max_short_share_bps: num(p?.short?.max_short_share_bps),
        max_short_duration_blocks: num(p?.short?.max_short_duration_blocks),
      },
      long: {
        dump_cover_bps: num(lpObj?.long?.dump_cover_bps),
        max_long_share_bps: num(lpObj?.long?.max_long_share_bps),
        max_long_duration_blocks: num(lpObj?.long?.max_long_duration_blocks),
        apr_bps: num(lpObj?.long?.apr_bps),
        rate_cap_bps: num(lpObj?.long?.rate_cap_bps),
      },
      lending: {
        min_notional_tao: bal(view, p?.lending?.min_notional),
        apr_bps: num(p?.lending?.apr_bps),
        yield_margin_bps: num(p?.lending?.yield_margin_bps),
        rate_cap_bps: num(p?.lending?.rate_cap_bps),
        charge_interval_blocks: num(p?.lending?.charge_interval_blocks),
      },
    }
  },
  lending_market: async (view: ReadView, p: { netuid: number }) => {
    let raw: ChainRecord | null | undefined
    try {
      raw = await view.runtime(api(LENDING_API, 'market_v2'), [p.netuid])
    } catch (error) {
      if (!missingMetadataFeature(error)) throw error
      raw = await view.runtime(api(LENDING_API, 'market'), [p.netuid])
    }
    if (raw == null) return null
    const stakerYield = num(raw.staker_yield_bps)
    return {
      netuid: num(p.netuid),
      pool_tao: bal(view, raw.pool_tao),
      pool_alpha: bal(view, raw.pool_alpha, p.netuid),
      spot_price: fixed(raw.spot_price, 64),
      short_alpha_owed: bal(view, raw.synthetic_outstanding, p.netuid),
      residual_alpha: bal(view, raw.residual_alpha, p.netuid),
      short_proceeds_tao: bal(view, raw.short_proceeds_total),
      short_room_tao: bal(view, raw.cap_room),
      staker_yield_bps: stakerYield,
      long_staker_yield_bps: num(raw.long_staker_yield_bps ?? stakerYield),
      short_base_rate_bps: num(raw.base_rate_bps),
      long_borrowed_tao: bal(view, raw.long_lift_total ?? 0),
      long_room_tao: bal(view, raw.long_cap_room ?? 0),
      long_base_rate_bps: num(raw.long_base_rate_bps ?? 0),
      in_emission_set: Boolean(raw.in_emission_set),
      is_dissolving: Boolean(raw.is_dissolving),
    }
  },
  short_position: async (view: ReadView, p: { netuid: number; coldkey_ss58: string }) => {
    const info = await view.runtime(api(LENDING_API, 'position'), [p.coldkey_ss58, p.netuid])
    return info == null ? null : shortRecord(view, p.coldkey_ss58, info)
  },
  short_positions: async (view: ReadView, p: { coldkey_ss58: string }) => {
    const rows = await view.runtime(api(LENDING_API, 'positions_of'), [p.coldkey_ss58]) ?? []
    return (rows as ChainRecord[]).map(info => shortRecord(view, p.coldkey_ss58, info))
  },
  long_position: async (view: ReadView, p: { netuid: number; coldkey_ss58: string }) => {
    const info = await view.runtime(api(LENDING_API, 'long_position'), [p.coldkey_ss58, p.netuid])
    return info == null ? null : longRecord(view, p.coldkey_ss58, info)
  },
  long_positions: async (view: ReadView, p: { coldkey_ss58: string }) => {
    const rows = await view.runtime(api(LENDING_API, 'longs_of'), [p.coldkey_ss58]) ?? []
    return (rows as ChainRecord[]).map(info => longRecord(view, p.coldkey_ss58, info))
  },
  buy_long_position: async (view: ReadView, p: { netuid: number; coldkey_ss58: string }) => {
    const info = await view.runtime(api(LENDING_API, 'buy_long_position'), [p.coldkey_ss58, p.netuid])
    return info == null ? null : longRecord(view, p.coldkey_ss58, info)
  },
  buy_long_positions: async (view: ReadView, p: { coldkey_ss58: string }) => {
    const rows = await view.runtime(api(LENDING_API, 'buy_longs_of'), [p.coldkey_ss58]) ?? []
    return (rows as ChainRecord[]).map(info => longRecord(view, p.coldkey_ss58, info))
  },
  quote_open_short: async (view: ReadView, p: { netuid: number; amount_alpha: number | string }) => {
    const q = Balance.fromAmount(p.amount_alpha, p.netuid).rao
    const out = await unwrapLendingResult(view, await view.runtime(api(LENDING_API, 'quote_open_short'), [p.netuid, q]))
    const proceedsRao = integer(out.proceeds)
    const notionalRao = integer(out.notional)
    const coverRao = integer(out.cover)
    const minCollateralRao = integer(out.min_collateral)
    return withBigIntJson({
      netuid: num(p.netuid),
      amount_alpha: bal(view, q, p.netuid),
      amount_rao: q,
      proceeds_tao: bal(view, proceedsRao),
      proceeds_rao: proceedsRao,
      notional_tao: bal(view, notionalRao),
      notional_rao: notionalRao,
      cover_tao: bal(view, coverRao),
      cover_rao: coverRao,
      min_collateral_tao: bal(view, minCollateralRao),
      min_collateral_rao: minCollateralRao,
    })
  },
  quote_close_short: async (view: ReadView, p: { netuid: number; coldkey_ss58: string }) => {
    const out = await unwrapLendingResult(view, await view.runtime(api(LENDING_API, 'quote_close_short'), [p.coldkey_ss58, p.netuid]))
    const interestRao = integer(out.interest)
    const buybackCostRao = integer(out.cost)
    const refundRao = integer(out.refund)
    return withBigIntJson({
      netuid: num(p.netuid),
      coldkey: p.coldkey_ss58,
      interest_tao: bal(view, interestRao),
      interest_rao: interestRao,
      buyback_cost_tao: bal(view, buybackCostRao),
      buyback_cost_rao: buybackCostRao,
      refund_tao: bal(view, refundRao),
      refund_rao: refundRao,
    })
  },
  quote_open_long: async (view: ReadView, p: { netuid: number; amount_tao: number | string; collateral_alpha?: number | string }) => {
    const lifted = Balance.fromTao(p.amount_tao).rao
    const collateral = Balance.fromAmount(p.collateral_alpha ?? 0, p.netuid).rao
    const out = await unwrapLendingResult(view, await view.runtime(api(LENDING_API, 'quote_open_long'), [p.netuid, lifted, collateral]))
    const liftedAlphaRao = integer(out.lifted_alpha)
    const requiredAlphaRao = integer(out.required_alpha)
    return withBigIntJson({
      netuid: num(p.netuid),
      amount_tao: bal(view, lifted),
      amount_rao: lifted,
      collateral_alpha: bal(view, collateral, p.netuid),
      collateral_rao: collateral,
      lifted_alpha: bal(view, liftedAlphaRao, p.netuid),
      lifted_alpha_rao: liftedAlphaRao,
      required_alpha: bal(view, requiredAlphaRao, p.netuid),
      required_alpha_rao: requiredAlphaRao,
    })
  },
  quote_close_long: async (view: ReadView, p: { netuid: number; coldkey_ss58: string }) => {
    const out = await unwrapLendingResult(view, await view.runtime(api(LENDING_API, 'quote_close_long'), [p.coldkey_ss58, p.netuid]))
    const interestRao = integer(out.interest_burned)
    const alphaSoldRao = integer(out.alpha_sold)
    const repayRao = integer(out.lifted_tao)
    const liftedAlphaRao = integer(out.lifted_alpha)
    const collateralReturnedRao = integer(out.collateral_returned)
    return withBigIntJson({
      netuid: num(p.netuid),
      coldkey: p.coldkey_ss58,
      interest_tao: bal(view, interestRao),
      interest_rao: interestRao,
      alpha_sold: bal(view, alphaSoldRao, p.netuid),
      alpha_sold_rao: alphaSoldRao,
      repay_tao: bal(view, repayRao),
      repay_rao: repayRao,
      lifted_alpha: bal(view, liftedAlphaRao, p.netuid),
      lifted_alpha_rao: liftedAlphaRao,
      collateral_returned_alpha: bal(view, collateralReturnedRao, p.netuid),
      collateral_returned_rao: collateralReturnedRao,
    })
  },
  quote_open_buy_long: async (view: ReadView, p: { netuid: number; amount_tao: number | string; collateral_alpha?: number | string }) => {
    const lifted = Balance.fromTao(p.amount_tao).rao
    const collateral = Balance.fromAmount(p.collateral_alpha ?? 0, p.netuid).rao
    const out = await unwrapLendingResult(view, await view.runtime(api(LENDING_API, 'quote_open_buy_long'), [p.netuid, lifted, collateral]))
    const liftedAlphaRao = integer(out.lifted_alpha)
    const requiredAlphaRao = integer(out.required_alpha)
    const boughtAlphaRao = integer(out.alpha_bought)
    return withBigIntJson({
      netuid: num(p.netuid),
      amount_tao: bal(view, lifted),
      amount_rao: lifted,
      collateral_alpha: bal(view, collateral, p.netuid),
      collateral_rao: collateral,
      lifted_alpha: bal(view, liftedAlphaRao, p.netuid),
      lifted_alpha_rao: liftedAlphaRao,
      required_alpha: bal(view, requiredAlphaRao, p.netuid),
      required_alpha_rao: requiredAlphaRao,
      bought_alpha: bal(view, boughtAlphaRao, p.netuid),
      bought_alpha_rao: boughtAlphaRao,
    })
  },
  quote_close_buy_long: async (view: ReadView, p: { netuid: number; coldkey_ss58: string }) => {
    const out = await unwrapLendingResult(view, await view.runtime(api(LENDING_API, 'quote_close_buy_long'), [p.coldkey_ss58, p.netuid]))
    const interestRao = integer(out.interest_burned)
    const interestAlphaSoldRao = integer(out.interest_alpha_sold)
    const repayRao = integer(out.lifted_tao)
    const repayAlphaSoldRao = integer(out.alpha_sold)
    const liftedAlphaRao = integer(out.lifted_alpha)
    const collateralReturnedRao = integer(out.collateral_returned)
    return withBigIntJson({
      netuid: num(p.netuid),
      coldkey: p.coldkey_ss58,
      interest_tao: bal(view, interestRao),
      interest_rao: interestRao,
      interest_alpha_sold: bal(view, interestAlphaSoldRao, p.netuid),
      interest_alpha_sold_rao: interestAlphaSoldRao,
      repay_tao: bal(view, repayRao),
      repay_rao: repayRao,
      repay_alpha_sold: bal(view, repayAlphaSoldRao, p.netuid),
      repay_alpha_sold_rao: repayAlphaSoldRao,
      lifted_alpha: bal(view, liftedAlphaRao, p.netuid),
      lifted_alpha_rao: liftedAlphaRao,
      collateral_returned_alpha: bal(view, collateralReturnedRao, p.netuid),
      collateral_returned_rao: collateralReturnedRao,
    })
  },
}
