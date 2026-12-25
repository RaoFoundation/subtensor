import { chainErrorFromDispatch } from '../chain-errors'
import { VIRTUAL_SHARES, tusdFromUnits, tusdUnits } from '../rails'
import { Balance } from '../balance'
import type { ScaleValue } from '../types'
import { type ReadView, type ReadDescriptor, integer, num, utf8Text } from './base'

/** Canonical rails reads: tUSD, the tUSD/TAO pool, the token registry, and bridge orders. */

const PRICE_SCALE = 1_000_000_000n
const RATE_SCALE = 10n ** 18n
const PPM = 1_000_000
const OUTCOMES: Record<string, string> = { Settled: 'settled', Refunded: 'refunded', Rejected: 'rejected', Skipped: 'skipped' }

const tusd = (item: string): ReadDescriptor => ['Tusd', item]
const book = (item: string): ReadDescriptor => ['LiquidityBook', item]
const rails = (item: string): ReadDescriptor => ['Rails', item]
const railsApi = (method: string): ReadDescriptor => ['RailsApi', method]
const bookApi = (method: string): ReadDescriptor => ['LiquidityBookApi', method]

const ratio = (value: bigint, scale: bigint): number => Number(value) / Number(scale)
const price = (value: unknown): number | null => value == null ? null : ratio(integer(value), PRICE_SCALE)
const rate = (value: unknown): number | null => value == null ? null : ratio(integer(value), RATE_SCALE)
const permill = (value: unknown): number => num(value) / PPM
const lastKey = (key: unknown): unknown => Array.isArray(key) ? key[key.length - 1] : key
const firstKey = (key: unknown): unknown => Array.isArray(key) ? key[0] : key
const text = (value: unknown): string => String(utf8Text(value))

/** A registry asset as its kind and, for an alpha or basket token, the netuid or the basket's id. */
function asset(value: unknown): [string, number | null] {
  if (value != null && typeof value === 'object') {
    const [kind, inner] = Object.entries(value as Record<string, unknown>)[0]
    return [kind.toLowerCase(), inner == null ? null : num(inner)]
  }
  return [String(value).toLowerCase(), null]
}

/** A status enum of the hub as snake case: `SalesOnly` -> `sales_only`. */
function status(value: unknown): string {
  const name = value != null && typeof value === 'object' ? Object.keys(value as Record<string, unknown>)[0] : String(value)
  return name.replace(/[A-Z]/g, c => `_${c.toLowerCase()}`).replace(/^_/, '')
}

/** An origin chain as the runtime takes it: `{ Evm: 8453 }`, or a bare variant as `{ Bittensor: null }`. */
function chain(origin: unknown): { [key: string]: ScaleValue } {
  return origin != null && typeof origin === 'object' ? origin as { [key: string]: ScaleValue } : { [String(origin)]: null }
}

/** An origin chain as text: `evm:8453`, `svm:1399811149`, `bittensor`. */
function chainName(origin: { [key: string]: ScaleValue }): string {
  const [kind, value] = Object.entries(origin)[0]
  return value == null ? kind.toLowerCase() : `${kind.toLowerCase()}:${value}`
}

async function dispatchErrorText(view: ReadView, error: unknown): Promise<string> {
  const module = (error as any)?.Module ?? (error as any)?.module
  let resolved: { name: string; docs: string[] } | undefined
  if (module && view.moduleError) {
    const raw = module.error
    const index = typeof raw === 'string' && /^0x[0-9a-f]{2}/i.test(raw) ? parseInt(raw.slice(2, 4), 16) : Number(Array.isArray(raw) || raw instanceof Uint8Array ? raw[0] : raw)
    try { resolved = await view.moduleError(Number(module.index), index) } catch { resolved = undefined }
  }
  const info = chainErrorFromDispatch(error, resolved ? () => resolved! : undefined)
  return info.name ? `${info.pallet ? `${info.pallet}.` : ''}${info.name}` : info.message
}

async function bridgeOrFirst(view: ReadView, bridge: number | undefined | null): Promise<number> {
  if (bridge != null) return bridge
  const ids = (await view.queryMap(tusd('Bridges'))).filter(([, record]) => record?.enabled).map(([key]) => num(firstKey(key))).sort((a, b) => a - b)
  if (!ids.length) throw new Error('no bridge is enabled')
  return ids[0]
}

async function positions(view: ReadView, coldkey: string): Promise<Array<{ bin: number; shares: bigint; tao: bigint; tusd: bigint }>> {
  const rows = await view.queryMap(book('Positions'), [coldkey])
  const out = []
  for (const [key, value] of rows) {
    const shares = integer(value)
    if (!shares) continue
    const bin = num(lastKey(key))
    const record = await view.query(book('Bins'), [bin])
    const total = record ? integer(record.shares) : 0n
    // The bin pays out as if its virtual shares were held too, as the chain does.
    const all = total + VIRTUAL_SHARES
    out.push({ bin, shares, tao: total ? integer(record.tao) * shares / all : 0n, tusd: total ? integer(record.tusd) * shares / all : 0n })
  }
  return out.sort((a, b) => a.bin - b.bin)
}

export interface RailsToken { bridge: number; asset: string; netuid: number | null; basket: number | null; symbol: string; name: string; address: string; rate: number | null; supply: string | null }

/** Reads run on the block-pinned ReadView selected by dispatchRead. */
export const railsReads = {
  tusd_balance: async (view: ReadView, p: { coldkey_ss58: string }): Promise<string> =>
    tusdFromUnits(integer(await view.query(tusd('Balances'), [p.coldkey_ss58]))),
  canonical_pool: async (view: ReadView) => {
    const [enabled, tao, tusdReserve, active, fees, caps, step, spot, twap] = await Promise.all([
      view.query(book('Enabled')), view.query(book('ReserveTao')), view.query(book('ReserveTusd')), view.query(book('ActiveId')),
      view.query(book('Fees')), view.query(book('Caps')), view.constant(book('BinStep')),
      view.runtime(bookApi('spot_price'), []), view.runtime(bookApi('twap_price'), []),
    ])
    const binStep = num(step)
    return {
      enabled: Boolean(enabled),
      reserve_tao: view.balance(integer(tao), 0),
      reserve_tusd: tusdFromUnits(integer(tusdReserve)),
      active_bin: num(active),
      bin_step: binStep / 10_000,
      price_usd: price(spot),
      twap_usd: price(twap),
      base_fee: num(fees.base_factor) * binStep / 100_000_000,
      max_swap_fraction: num(caps.per_swap) / PPM,
      window_fraction: num(caps.per_window) / PPM,
      window_blocks: num(caps.window),
    }
  },
  pool_shares: async (view: ReadView, p: { coldkey_ss58: string }) => {
    const held = await positions(view, p.coldkey_ss58)
    return {
      bins: held.map(item => item.bin),
      tao: view.balance(held.reduce((sum, item) => sum + item.tao, 0n), 0),
      tusd: tusdFromUnits(held.reduce((sum, item) => sum + item.tusd, 0n)),
    }
  },
  quote_pool_swap: async (view: ReadView, p: { sell: string; amount: number }) => {
    const sold = String(p.sell).trim().toLowerCase()
    let receive: string | Balance | null
    if (sold === 'tao') {
      const quote = await view.runtime(bookApi('quote_tao_for_tusd'), [Balance.fromTao(p.amount).rao])
      receive = quote == null ? null : tusdFromUnits(integer(quote))
    } else if (sold === 'tusd') {
      const quote = await view.runtime(bookApi('quote_tusd_for_tao'), [tusdUnits(p.amount)])
      receive = quote == null ? null : view.balance(integer(quote), 0)
    } else throw new RangeError(`sell is tusd or tao; got ${JSON.stringify(p.sell)}.`)
    if (receive == null) throw new Error('the pool cannot make this swap: it is empty, or pays nothing')
    return { sell: sold, amount: p.amount, receive }
  },
  bridges: async (view: ReadView) => {
    const records = []
    for (const [key, bridge] of await view.queryMap(tusd('Bridges'))) {
      const id = num(firstKey(key)), route = bridge.route
      const [outstanding, taoSupply, taoCap, nextOrder, orderLimit, maxSlots, waiting] = await Promise.all([
        view.query(tusd('BridgeOutstanding'), [id]), view.query(rails('TaoSupply'), [id]), view.query(rails('TaoCap'), [id]),
        view.query(rails('NextOrder'), [id]), view.query(rails('OrderLimit'), [id]), view.query(rails('MaxOrderSlots'), [id]),
        view.queryMap(rails('Outbox'), [id]),
      ])
      const next = num(nextOrder), limit = num(orderLimit)
      records.push({
        bridge: id,
        enabled: Boolean(bridge.enabled),
        origin: route.origin,
        domain: num(route.domain),
        portal: String(route.portal),
        stablecoin: String(route.asset),
        outstanding_tusd: tusdFromUnits(integer(outstanding)),
        mint_cap_tusd: tusdFromUnits(integer(bridge.mint_cap)),
        tao_supply: view.balance(integer(taoSupply), 0),
        tao_cap: view.balance(integer(taoCap), 0),
        next_order: next,
        order_limit: limit,
        order_slots: Math.max(limit - next, 0),
        max_order_slots: num(maxSlots),
        messages_waiting: waiting.length,
      })
    }
    return records.sort((a, b) => a.bridge - b.bridge)
  },
  rails_tokens: async (view: ReadView) => {
    const records: RailsToken[] = []
    for (const [key, token] of await view.queryMap(rails('Tokens'))) {
      const bridge = num(key[0]), [kind, number] = asset(key[1])
      const record: RailsToken = {
        bridge, asset: kind, netuid: kind === 'alpha' ? number : null, basket: kind === 'basket' ? number : null,
        symbol: text(token.symbol), name: text(token.name), address: String(token.address), rate: null, supply: null,
      }
      if (kind === 'alpha' || kind === 'basket') {
        const [value, supply] = kind === 'alpha'
          ? await Promise.all([view.runtime(railsApi('alpha_rate'), [number]), view.query(rails('AlphaSupply'), [number, bridge])])
          : await Promise.all([view.runtime(railsApi('basket_rate'), [number]), view.query(rails('BasketSupply'), [number, bridge])])
        record.rate = rate(value)
        record.supply = tusdFromUnits(integer(supply))
      }
      records.push(record)
    }
    const order = (r: RailsToken) => [r.bridge, r.asset, r.netuid ?? 0, r.basket ?? 0] as const
    return records.sort((a, b) => {
      const x = order(a), y = order(b)
      return x[0] - y[0] || (x[1] < y[1] ? -1 : x[1] > y[1] ? 1 : 0) || x[2] - y[2] || x[3] - y[3]
    })
  },
  rails_baskets: async (view: ReadView, p: { bridge?: number }) => {
    const bridge = await bridgeOrFirst(view, p.bridge)
    const views = (await view.runtime(railsApi('baskets'), [bridge])) ?? []
    return (views as any[]).map(b => ({
      bridge,
      basket: num(b.basket),
      name: text(b.name),
      symbol: text(b.symbol),
      token: b.token == null ? null : String(b.token),
      rate: rate(b.rate) as number,
      held: tusdFromUnits(integer(b.held)),
      cap: tusdFromUnits(integer(b.cap)),
      status: status(b.status),
      validators: (b.validators as any[]).map(v => ({ validator: String(v.validator), name: text(v.name), weight: permill(v.weight), staked: tusdFromUnits(integer(v.staked)) })),
    })).sort((a, b) => a.basket - b.basket)
  },
  rails_markets: async (view: ReadView, p: { bridge?: number }) => {
    const bridge = await bridgeOrFirst(view, p.bridge)
    const records: Array<{ bridge: number; netuid: number; subnet: number; symbol: string; name: string; token: string; rate: number | null; status: string }> = []
    for (const m of ((await view.runtime(railsApi('markets'), [bridge])) ?? []) as any[]) {
      const netuid = num(m.netuid), token = m.token
      records.push({
        bridge, netuid, subnet: m.subnet == null ? netuid : num(m.subnet), symbol: text(token.symbol), name: text(token.name), token: String(token.address),
        rate: rate(await view.runtime(railsApi('alpha_rate'), [netuid])), status: status(m.status),
      })
    }
    return records.sort((a, b) => a.netuid - b.netuid)
  },
  bridge_order: async (view: ReadView, p: { bridge: number; nonce: number }) => {
    const [nextOrder, receipt] = await Promise.all([view.query(rails('NextOrder'), [p.bridge]), view.query(rails('Receipts'), [p.bridge, p.nonce])])
    const record: { bridge: number; nonce: number; status: string; amount_out: string | null; error: string | null; block: number | null } = {
      bridge: p.bridge, nonce: p.nonce, status: p.nonce >= num(nextOrder) ? 'pending' : 'unknown', amount_out: null, error: null, block: null,
    }
    if (receipt == null) return record
    const outcome = receipt.outcome
    const [kind, value] = outcome != null && typeof outcome === 'object' ? Object.entries(outcome)[0] : [String(outcome), null]
    record.status = OUTCOMES[kind] ?? kind.toLowerCase()
    record.block = num(receipt.block)
    if (value != null && typeof value === 'object') {
      if ('amount_out' in value) record.amount_out = tusdFromUnits(integer((value as any).amount_out))
      if ('error' in value) record.error = await dispatchErrorText(view, (value as any).error)
    }
    return record
  },
  credits_spent: async (view: ReadView, p: { netuid: number; service_hotkey_ss58: string; chain_id: number; payer_address: string }): Promise<string> =>
    tusdFromUnits(integer(await view.query(['SubtensorModule', 'GammaSpentByPayer'], [p.netuid, p.service_hotkey_ss58, { Evm: { chain_id: p.chain_id, address: p.payer_address } }]))),
  bridge_limits: async (view: ReadView, p: { bridge: number; netuid?: number; basket?: number }) => {
    const record = await view.query(tusd('Bridges'), [p.bridge])
    if (record == null) throw new Error(`no bridge ${p.bridge}`)
    const origin = chain(record.route.origin)
    const [limits, version] = await view.runtime(railsApi('bridge_limits'), [origin])
    const room = async (subnet: number | null, direction: string) => tusdFromUnits(integer(await view.runtime(railsApi('bridge_limit_available'), [origin, subnet, direction])))
    const result: Record<string, unknown> = {
      bridge: p.bridge,
      chain: chainName(origin),
      version: num(version),
      escrow_cap: tusdFromUnits(integer(limits.escrow_cap)),
      escrow: tusdFromUnits(integer(await view.runtime(railsApi('chain_escrow'), [origin]))),
      min_deposit: tusdFromUnits(integer(limits.min_deposit)),
      per_message: tusdFromUnits(integer(limits.per_message)),
      chain_hourly: tusdFromUnits(integer(limits.chain_hourly)),
      netuid_hourly: tusdFromUnits(integer(limits.netuid_hourly)),
      basket_hourly: tusdFromUnits(integer(limits.basket_hourly)),
      basket_cap: tusdFromUnits(integer(limits.basket_cap)),
      room_in: await room(null, 'Inbound'),
      room_out: await room(null, 'Outbound'),
    }
    if (p.basket != null) {
      const basketRoom = async (direction: string) => tusdFromUnits(integer(await view.runtime(railsApi('basket_limit_available'), [origin, p.basket!, direction])))
      Object.assign(result, { basket: p.basket, basket_room_in: await basketRoom('Inbound'), basket_room_out: await basketRoom('Outbound') })
    }
    if (p.netuid != null) {
      const own = await view.query(rails('NetuidLimits'), [origin, p.netuid])
      Object.assign(result, {
        netuid: p.netuid,
        subnet_hourly: tusdFromUnits(integer(own == null ? limits.netuid_hourly : own)),
        subnet_has_own_rate: own != null,
        subnet_room_in: await room(p.netuid, 'Inbound'),
        subnet_room_out: await room(p.netuid, 'Outbound'),
      })
    }
    return result
  },
}
