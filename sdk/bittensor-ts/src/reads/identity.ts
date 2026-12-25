import { type ReadView, type ChainRecord, st, num, bal, textRecord, fixedBits } from './base'
import { fetchCommitments, decodeCommitmentFields, decodeRevealedEntryValue } from '../metagraph'
import { bytesHex } from '../portable'
function ageText(value: number): string {
  let seconds = Math.trunc(value)
  if (seconds < 60) return '<1m'
  const parts: string[] = []
  for (const [suffix, size] of [['d', 86400], ['h', 3600], ['m', 60]] as const) { if (seconds >= size) { parts.push(`${Math.floor(seconds / size)}${suffix}`); seconds %= size }; if (parts.length === 2) break }
  return parts.join(' ')
}
export const identityReads = {
  channel_commitment: async (view: ReadView, p: { netuid: number; mechid: number; channel: number; hotkey_ss58: string }) => {
    if (!p.hotkey_ss58 || p.channel > 255) throw new RangeError('provide a hotkey and a channel in 0..255')
    const key = [p.mechid * 4096 + p.netuid, p.hotkey_ss58, p.channel]
    if (view.hasStorage && !await view.hasStorage(['Commitments', 'ChannelCommitmentOf'])) return null
    const [record, reveals] = await Promise.all([
      view.query(['Commitments', 'ChannelCommitmentOf'], key),
      view.query(['Commitments', 'ChannelRevealedCommitments'], key),
    ])
    if (!record && !reveals?.length) return null
    const fields = record?.info?.fields ?? []
    return { block: num(record?.block), deposit: bal(view, record?.deposit), data: decodeCommitmentFields(fields, false), fields,
      revealed: (reveals ?? []).map(([data, block]: [unknown, unknown]) => ({ data: decodeRevealedEntryValue(data, 'raw'), block: num(block) })) }
  },
  mech_weight_delegate: async (view: ReadView, p: { netuid: number; mechid: number; hotkey_ss58: string }): Promise<string | null> => {
    if (!p.hotkey_ss58) throw new TypeError('hotkey_ss58 is required')
    const delegate = await view.runtime(['SubnetRegistrationRuntimeApi', 'get_mech_weight_delegate'], [p.netuid, p.mechid, p.hotkey_ss58])
    return delegate == null ? null : String(delegate)
  },
  commit_burn: async (view: ReadView, p: { netuid: number; mechid: number; channel: number }) => {
    if (p.channel > 255) throw new RangeError('channel must be in 0..255')
    const live = await view.runtime(['SubnetRegistrationRuntimeApi', 'get_commit_burn'], [p.netuid, p.mechid, p.channel])
    const config = live ?? await view.query(['Commitments', 'CommitBurnConfig'], [[p.mechid * 4096 + p.netuid, p.channel]])
    if (config == null) return null
    const tao = (value: any) => bal(view, value?.amount ?? value?.value ?? value)
    const bits = fixedBits(config.increase_mult)
    const fraction = ((bits % (1n << 64n)) * (5n ** 64n)).toString().padStart(64, '0').replace(/0+$/, '')
    return { enabled: Boolean(config.enabled), burn: live != null || config.enabled ? tao(config.burn) : null,
      stored_burn: tao(config.burn), min_burn: tao(config.min_burn), max_burn: tao(config.max_burn),
      half_life: num(config.half_life), increase_mult: (bits >> 64n).toString() + (fraction ? '.' + fraction : ''),
      last_update_block: num(config.last_update_block), price_is_decayed: live != null }
  },
  identity: async (view: ReadView, p: { coldkey_ss58: string }) => textRecord(await view.query(st('IdentitiesV2'), [p.coldkey_ss58])),
  hotkey_identities: async (view: ReadView, p: { hotkey_ss58s: string[] }): Promise<Record<string, ChainRecord>> => {
    const hotkeys = [...new Set(p.hotkey_ss58s)], owners = await view.queryBatch(st('Owner'), hotkeys.map(key => [key]))
    const coldkeys: string[] = [...new Set(owners.filter(Boolean).map(String))]
    const values = await view.queryBatch(st('IdentitiesV2'), coldkeys.map(key => [key]))
    const identities = Object.fromEntries(coldkeys.map((key, i) => [key, textRecord(values[i])]))
    return Object.fromEntries(hotkeys.flatMap((key, i) => owners[i] && identities[String(owners[i])] ? [[key, identities[String(owners[i])]!]] : []))
  },
  commitment: async (view: ReadView, p: { netuid: number; hotkey_ss58: string }) => {
    const value = await view.query(['Commitments', 'CommitmentOf'], [p.netuid, p.hotkey_ss58])
    if (!value) return null
    const fields = value.info?.fields ?? []
    return { block: num(value.block), deposit: bal(view, value.deposit), data: decodeCommitmentFields(fields, false), fields: fields as any[] }
  },
  revealed_commitment: (view: ReadView, p: { netuid: number; hotkey_ss58: string }): Promise<unknown> => view.query(['Commitments', 'RevealedCommitments'], [p.netuid, p.hotkey_ss58]),
  commitments: async (view: ReadView, p: { netuid: number; revealed_encoding?: 'raw' | 'scale' }) => Object.values(await fetchCommitments(view, p.netuid, { revealedEncoding: p.revealed_encoding ?? 'raw' })).map(c => ({ hotkey: c.hotkey, uid: c.uid, commitment: c.value, block: c.block, duration: ageText(c.duration), is_revealed: c.is_revealed, status: c.status, reveals_at: c.reveals_at?.toISOString().replace('.000Z', '+00:00') ?? null })),
  messaging_spaces: async (view: ReadView) => {
    const rows = (await view.runtime(['MessagingRuntimeApi', 'messaging_spaces'], [])) as any[] ?? []
    const toHex = (v: unknown) => typeof v === 'string' ? (v.startsWith('0x') ? v : `0x${v}`) : bytesHex(v instanceof Uint8Array ? v : Uint8Array.from(v as number[]))
    const toText = (v: unknown) => typeof v === 'string' ? v : new TextDecoder().decode(v instanceof Uint8Array ? v : Uint8Array.from(v as number[]))
    return rows.map((row: any) => ({
      netuid: row.netuid == null ? null : num(row.netuid),
      id: toHex(row.id),
      owner: row.owner == null ? null : String(row.owner),
      channels: (row.channels ?? []).map((ch: any) => ({ id: num(ch.id), name: toText(ch.name), post: ch.post })),
      moderators: (row.moderators ?? []).map(String),
    }))
  },
  messaging_can_sign: async (view: ReadView, p: { author_ss58: string; signer_ss58: string }): Promise<boolean> => {
    const value = await view.runtime(['MessagingRuntimeApi', 'messaging_can_sign'], [p.author_ss58, p.signer_ss58])
    return Boolean(value)
  },
  messaging_budget: async (view: ReadView, p: { account_ss58: string }): Promise<number> => {
    const value = await view.runtime(['MessagingRuntimeApi', 'messaging_budget'], [p.account_ss58])
    return num(value ?? 0)
  },
  messaging_can_post: async (view: ReadView, p: { account_ss58: string; netuid?: number | null; channel_id?: number }): Promise<boolean> => {
    const value = await view.runtime(['MessagingRuntimeApi', 'messaging_can_post'], [p.account_ss58, p.netuid ?? null, p.channel_id ?? 0])
    return Boolean(value)
  },
}
