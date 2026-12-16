import { evaluatePolicy } from '../policy'
import { gammaFromUnits, gammaUnits, resolveGammaQuote } from '../gamma'
import { type ReadView, missingMetadataFeature, api, st, integer, num, blockOf, withBigIntJson } from './base'

export interface GammaBalanceRecord {
  netuid: number
  balance_gamma: string
}
export interface GammaDepositRecord {
  netuid: number
  hotkey: string
  coldkey: string
  balance_gamma: string
  daily_spend_cap_gamma: string | null
  spendable_gamma: string
}
export interface GammaMintQuote {
  netuid: number
  alpha_burned: ReturnType<ReadView['balance']>
  alpha_burned_rao: bigint
  tao_value: ReturnType<ReadView['balance']>
  tao_value_rao: bigint
  gamma: string
}
export interface TaoUsdPrice {
  oracle: string | null
  /** Display values; use the decimal string companions for exact arithmetic. */
  accepted_usd: number | null
  feed_usd: number | null
  accepted_usd_string: string | null
  feed_usd_string: string | null
  fed_at: number | null
  blocks_since_last_feed: number | null
  stale: boolean
}

function depositRecord(info: any): GammaDepositRecord {
  if (!info?.deposit) throw new TypeError('invalid Gamma deposit record')
  const deposit = info.deposit
  return { netuid: num(info.netuid), hotkey: String(info.hotkey), coldkey: String(deposit.coldkey), balance_gamma: gammaFromUnits(deposit.balance), daily_spend_cap_gamma: deposit.daily_spend_cap == null ? null : gammaFromUnits(deposit.daily_spend_cap.cap), spendable_gamma: gammaFromUnits(info.spendable) }
}
async function mintQuote(view: ReadView, method: string, netuid: number, amount: number | string): Promise<GammaMintQuote> {
  const result = await view.runtime(api('GammaRuntimeApi', method), [netuid, gammaUnits(amount)])
  const [alpha, tao, gamma] = await resolveGammaQuote(result, view.moduleError?.bind(view))
  return withBigIntJson({ netuid, alpha_burned: view.balance(alpha, netuid), alpha_burned_rao: alpha, tao_value: view.balance(tao, 0), tao_value_rao: tao, gamma: gammaFromUnits(gamma) })
}

/** Reads run on the block-pinned ReadView selected by dispatchRead. */
export const gammaReads = {
  gamma_balances: async (view: ReadView, p: { coldkey_ss58: string }): Promise<GammaBalanceRecord[]> => {
    let rows: unknown
    try {
      rows = await view.runtime(api('GammaRuntimeApi', 'get_gamma_balances'), [p.coldkey_ss58])
    } catch (error) {
      if (missingMetadataFeature(error)) return []
      throw error
    }
    if (rows != null && !Array.isArray(rows)) throw new TypeError('invalid Gamma balance list')
    return (rows ?? []).map((row: any) => {
      const netuid = Array.isArray(row) ? row[0] : row?.netuid
      const amount = Array.isArray(row) ? row[1] : row?.balance
      return { netuid: num(netuid), balance_gamma: gammaFromUnits(amount) }
    })
  },
  gamma_spent: async (view: ReadView, p: { netuid: number; service_hotkey_ss58: string; hotkey_ss58: string }) =>
    gammaFromUnits(integer(await view.query(st('GammaSpent'), [p.netuid, p.service_hotkey_ss58, p.hotkey_ss58]))),
  gamma_deposit: async (view: ReadView, p: { netuid: number; hotkey_ss58: string }): Promise<GammaDepositRecord | null> => {
    const info = await view.runtime(api('GammaRuntimeApi', 'get_gamma_deposit'), [p.netuid, p.hotkey_ss58])
    return info == null ? null : depositRecord(info)
  },
  gamma_deposits: async (view: ReadView, p: { coldkey_ss58: string }): Promise<GammaDepositRecord[]> => {
    const infos = await view.runtime(api('GammaRuntimeApi', 'get_gamma_deposits_for_coldkey'), [p.coldkey_ss58])
    if (infos != null && !Array.isArray(infos)) throw new TypeError('invalid Gamma deposit list')
    return (infos ?? []).map(depositRecord)
  },
  quote_mint_gamma: (view: ReadView, p: { netuid: number; amount_tao: number | string }) => mintQuote(view, 'sim_mint_gamma', p.netuid, p.amount_tao),
  quote_mint_gamma_with_stake: (view: ReadView, p: { netuid: number; amount_alpha: number | string }) => mintQuote(view, 'sim_mint_gamma_with_stake', p.netuid, p.amount_alpha),
  tao_usd_price: async (view: ReadView): Promise<TaoUsdPrice> => {
    const [oracle, state] = await Promise.all([view.query(st('TaoUsdPriceOracle')), view.query(st('TaoUsdPrice'))])
    if (state == null) return { oracle: oracle == null ? null : String(oracle), accepted_usd: null, feed_usd: null, accepted_usd_string: null, feed_usd_string: null, fed_at: null, blocks_since_last_feed: null, stale: true }
    const fedAt = num(state.fed_at), blocks = Math.max(0, blockOf(view) - fedAt)
    const accepted = integer(state.accepted), feed = integer(state.feed)
    const raised = evaluatePolicy<string>('financial.reads.gamma_price', { accepted, feed, blocks })
    const acceptedText = gammaFromUnits(BigInt(raised)), feedText = gammaFromUnits(feed)
    return { oracle: oracle == null ? null : String(oracle), accepted_usd: Number(acceptedText), feed_usd: Number(feedText), accepted_usd_string: acceptedText, feed_usd_string: feedText, fed_at: fedAt, blocks_since_last_feed: blocks, stale: blocks > 300 }
  },
}
