/**
 * The hub's own reads, through the node's JSON-RPC: the `RailsApi` runtime API
 * (`state_call`) and the pallet's storage (`state_getStorage`). Values are SCALE: this
 * file encodes the few that the page sends and decodes the few that it reads.
 */

import {getBytes, hexlify} from 'ethers';

import type {Hub} from './hub';
import type {Source, Target} from './orders';

const ZERO = BigInt(0);

// ---------------------------------------------------------------- SCALE

class Writer {
  private bytes: number[] = [];
  u8(value: number) {
    this.bytes.push(value & 0xff);
    return this;
  }
  uint(value: bigint | number, size: number) {
    let v = BigInt(value);
    for (let i = 0; i < size; i++) {
      this.bytes.push(Number(v & BigInt(0xff)));
      v >>= BigInt(8);
    }
    return this;
  }
  raw(hex: string, size: number) {
    const bytes = getBytes(hex);
    if (bytes.length !== size) throw new Error(`expected ${size} bytes, got ${bytes.length}`);
    this.bytes.push(...bytes);
    return this;
  }
  hex(): string {
    return hexlify(Uint8Array.from(this.bytes));
  }
}

function readUint(bytes: Uint8Array, at: number, size: number): bigint {
  let value = ZERO;
  for (let i = size - 1; i >= 0; i--) value = (value << BigInt(8)) | BigInt(bytes[at + i] ?? 0);
  return value;
}

function encodeSource(w: Writer, source: Source) {
  switch (source.kind) {
    case 'stable':
      return w.u8(0);
    case 'tao':
      return w.u8(1);
    case 'alpha':
      return w.u8(2).uint(source.netuid, 2);
    case 'basket':
      return w.u8(3).uint(source.basket, 2);
  }
}

/** `Destination<AccountId32>` of the pallet: the variant, then its fields in order. */
function encodeDestination(w: Writer, target: Target) {
  switch (target.kind) {
    case 'stable':
      return w.u8(0).raw(target.to, 20).uint(target.coin ?? 0, 2);
    case 'tao':
      return w.u8(1).raw(target.to, 20);
    case 'alpha':
      return w.u8(2).uint(target.netuid, 2).raw(target.to, 20);
    case 'credits':
      return w.u8(3).uint(target.netuid, 2).raw(target.service, 32).raw(target.beneficiary, 20);
    case 'tusd':
      return w.u8(4).raw(target.account, 32);
    case 'basket':
      return w.u8(6).uint(target.basket, 2).raw(target.to, 20);
  }
}

/**
 * The name of a `DispatchError`, as far as the page knows it: a module's error by the
 * names in `errors` (pallet index -> names in order), else the variant.
 */
function dispatchError(
  bytes: Uint8Array,
  at: number,
  errors: Record<string, string[]> | undefined,
): string {
  const variant = bytes[at];
  const names = [
    'Other',
    'CannotLookup',
    'BadOrigin',
    'Module',
    'ConsumerRemaining',
    'NoProviders',
    'TooManyConsumers',
    'Token',
    'Arithmetic',
    'Transactional',
    'Exhausted',
    'Corruption',
    'Unavailable',
    'RootNotAllowed',
    'Trie',
  ];
  if (variant === 3) {
    const pallet = bytes[at + 1];
    const index = bytes[at + 2];
    return errors?.[String(pallet)]?.[index] ?? `Module(${pallet}, ${index})`;
  }
  return names[variant] ?? 'Unknown';
}

// ---------------------------------------------------------------- twox

const P1 = BigInt('0x9E3779B185EBCA87');
const P2 = BigInt('0xC2B2AE3D27D4EB4F');
const P3 = BigInt('0x165667B19E3779F9');
const P4 = BigInt('0x85EBCA77C2B2AE63');
const P5 = BigInt('0x27D4EB2F165667C5');
const MASK = (BigInt(1) << BigInt(64)) - BigInt(1);

const rotl = (x: bigint, r: number) =>
  ((x << BigInt(r)) | (x >> BigInt(64 - r))) & MASK;
const mul = (a: bigint, b: bigint) => (a * b) & MASK;
const round = (acc: bigint, input: bigint) => mul(rotl((acc + mul(input, P2)) & MASK, 31), P1);
const merge = (acc: bigint, val: bigint) => ((acc ^ round(ZERO, val)) * P1 + P4) & MASK;

/** xxHash64 of `data` with `seed`. */
export function xxh64(data: Uint8Array, seed: bigint): bigint {
  const len = data.length;
  let i = 0;
  let h: bigint;
  if (len >= 32) {
    let v1 = (seed + P1 + P2) & MASK;
    let v2 = (seed + P2) & MASK;
    let v3 = seed;
    let v4 = (seed - P1) & MASK;
    for (; i + 32 <= len; i += 32) {
      v1 = round(v1, readUint(data, i, 8));
      v2 = round(v2, readUint(data, i + 8, 8));
      v3 = round(v3, readUint(data, i + 16, 8));
      v4 = round(v4, readUint(data, i + 24, 8));
    }
    h = (rotl(v1, 1) + rotl(v2, 7) + rotl(v3, 12) + rotl(v4, 18)) & MASK;
    h = merge(h, v1);
    h = merge(h, v2);
    h = merge(h, v3);
    h = merge(h, v4);
  } else {
    h = (seed + P5) & MASK;
  }
  h = (h + BigInt(len)) & MASK;
  for (; i + 8 <= len; i += 8) {
    h ^= round(ZERO, readUint(data, i, 8));
    h = (mul(rotl(h, 27), P1) + P4) & MASK;
  }
  if (i + 4 <= len) {
    h ^= mul(readUint(data, i, 4), P1);
    h = (mul(rotl(h, 23), P2) + P3) & MASK;
    i += 4;
  }
  for (; i < len; i++) {
    h ^= mul(BigInt(data[i]), P5);
    h = mul(rotl(h, 11), P1);
  }
  h ^= h >> BigInt(33);
  h = mul(h, P2);
  h ^= h >> BigInt(29);
  h = mul(h, P3);
  h ^= h >> BigInt(32);
  return h;
}

function le64(value: bigint): string {
  return new Writer().uint(value, 8).hex().slice(2);
}

/** `twox128` of a text, as hex without `0x`. */
export function twox128(text: string): string {
  const data = new TextEncoder().encode(text);
  return le64(xxh64(data, ZERO)) + le64(xxh64(data, BigInt(1)));
}

/** `Twox64Concat` of SCALE bytes, as hex without `0x`. */
function twox64Concat(hex: string): string {
  return le64(xxh64(getBytes(hex), ZERO)) + hex.slice(2);
}

// ---------------------------------------------------------------- the reads

export type HubQuote = {ok: true; amountOut: bigint} | {ok: false; reason: string};

/** `RailsApi.quote_order`: what the order would deliver now, or why the hub would refund it. */
export async function quoteOrder(
  hub: Hub,
  bridge: number,
  source: Source,
  amount: bigint,
  target: Target,
  errors?: Record<string, string[]>,
): Promise<HubQuote> {
  const w = new Writer().uint(bridge, 4);
  encodeSource(w, source);
  w.uint(amount, 8);
  encodeDestination(w, target);
  const result = getBytes((await hub.send('state_call', ['RailsApi_quote_order', w.hex()])) as string);
  if (result[0] === 0) return {ok: true, amountOut: readUint(result, 1, 8)};
  return {ok: false, reason: dispatchError(result, 1, errors)};
}

/** `RailsApi.alpha_rate`: one share of the vault of `netuid` in alpha, times 1e18. */
export async function alphaRate(hub: Hub, netuid: number): Promise<bigint> {
  const args = new Writer().uint(netuid, 2).hex();
  const result = getBytes((await hub.send('state_call', ['RailsApi_alpha_rate', args])) as string);
  return result[0] === 1 ? readUint(result, 1, 16) : ZERO;
}

export type HubReceipt = {status: number; amountOut: bigint};

/**
 * What the hub did with order `nonce` of `bridge`: `Rails.Receipts`. The status counts as
 * the precompile counted: 0 pending, 1 settled, 2 refunded, 3 rejected, 4 skipped.
 */
export async function receipt(hub: Hub, bridge: number, nonce: bigint): Promise<HubReceipt> {
  const key =
    '0x' +
    twox128('Rails') +
    twox128('Receipts') +
    twox64Concat(new Writer().uint(bridge, 4).hex()) +
    twox64Concat(new Writer().uint(nonce, 8).hex());
  const value = (await hub.send('state_getStorage', [key])) as string | null;
  if (!value) return {status: 0, amountOut: ZERO};
  const bytes = getBytes(value);
  // `Receipt { block: u32, outcome }`.
  const outcome = bytes[4];
  return {
    status: outcome + 1,
    amountOut: outcome === 0 ? readUint(bytes, 5, 8) : ZERO,
  };
}

/** SCALE compact integer at `at`: its value and its length in bytes. */
function readCompact(bytes: Uint8Array, at: number): [number, number] {
  const mode = bytes[at] & 3;
  if (mode === 0) return [bytes[at] >> 2, 1];
  if (mode === 1) return [(bytes[at] | (bytes[at + 1] << 8)) >> 2, 2];
  if (mode === 2) return [Number(readUint(bytes, at, 4) >> BigInt(2)), 4];
  throw new Error('A list too long for the page.');
}

export type HubMarket = {
  /** The id that the spokes know the market by; the netuid of its subnet's first market. */
  netuid: number;
  /** The netuid of the subnet that the market was opened for. */
  subnet: number;
  token: string;
  name: string;
  symbol: string;
  status: 'open' | 'salesOnly' | 'windingDown';
};

const MARKET_STATUSES: HubMarket['status'][] = ['open', 'salesOnly', 'windingDown'];

/**
 * `RailsApi.markets`: the alpha tokens listed on `bridge`, with what their markets take.
 * `Vec<MarketView { netuid: u16, token: TokenInfo { address, name, symbol }, status, subnet: u16 }>`.
 */
export async function markets(hub: Hub, bridge: number): Promise<HubMarket[]> {
  const args = new Writer().uint(bridge, 4).hex();
  const bytes = getBytes((await hub.send('state_call', ['RailsApi_markets', args])) as string);
  const decoder = new TextDecoder();
  const [count, head] = readCompact(bytes, 0);
  let at = head;
  const text = () => {
    const [length, size] = readCompact(bytes, at);
    at += size;
    const value = decoder.decode(bytes.slice(at, at + length));
    at += length;
    return value;
  };
  const list: HubMarket[] = [];
  for (let i = 0; i < count; i++) {
    const netuid = Number(readUint(bytes, at, 2));
    at += 2;
    const token = '0x' + Array.from(bytes.slice(at, at + 20), (b) => b.toString(16).padStart(2, '0')).join('');
    at += 20;
    const name = text();
    const symbol = text();
    const status = MARKET_STATUSES[bytes[at]] ?? 'windingDown';
    at += 1;
    const subnet = Number(readUint(bytes, at, 2));
    at += 2;
    list.push({netuid, subnet, token, name, symbol, status});
  }
  return list;
}

export type HubBasketValidator = {
  /** The validator's hotkey, 32 bytes as hex. */
  hotkey: string;
  /** The name in the on-chain identity of the validator's owner; empty if none. */
  name: string;
  /** Its part of the basket, from 0 to 1. */
  weight: number;
  /** What the basket has staked there, in rao. */
  staked: bigint;
};

export type HubBasket = {
  basket: number;
  name: string;
  symbol: string;
  /** The basket's token on this bridge's spoke, or null if it is not listed there. */
  token: string | null;
  /** The most TAO the basket may hold, in rao. */
  cap: bigint;
  /** What it holds now, in rao. */
  held: bigint;
  /** The TAO one share is worth, times 1e18. */
  rate: bigint;
  status: 'open' | 'full' | 'impaired' | 'notListed' | 'salesOnly';
  validators: HubBasketValidator[];
};

const BASKET_STATUSES: HubBasket['status'][] = [
  'open',
  'full',
  'impaired',
  'notListed',
  'salesOnly',
];

const hex = (bytes: Uint8Array) =>
  '0x' + Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');

/**
 * `RailsApi.baskets`: every validator basket, as a client of `bridge` shows it, with the
 * names of its validators' on-chain identities. `Vec<BasketView<AccountId32>>`.
 */
export async function baskets(hub: Hub, bridge: number): Promise<HubBasket[]> {
  const args = new Writer().uint(bridge, 4).hex();
  const bytes = getBytes((await hub.send('state_call', ['RailsApi_baskets', args])) as string);
  const decoder = new TextDecoder();
  let at = 0;
  const compact = () => {
    const [value, size] = readCompact(bytes, at);
    at += size;
    return value;
  };
  const text = () => {
    const length = compact();
    const value = decoder.decode(bytes.slice(at, at + length));
    at += length;
    return value;
  };
  const uint = (size: number) => {
    const value = readUint(bytes, at, size);
    at += size;
    return value;
  };
  const list: HubBasket[] = [];
  for (let count = compact(), i = 0; i < count; i++) {
    const basket = Number(uint(2));
    const name = text();
    const symbol = text();
    const listed = bytes[at] === 1;
    at += 1;
    const token = listed ? hex(bytes.slice(at, at + 20)) : null;
    if (listed) at += 20;
    const cap = uint(8);
    const held = uint(8);
    const rate = uint(16);
    const status = BASKET_STATUSES[bytes[at]] ?? 'impaired';
    at += 1;
    const validators: HubBasketValidator[] = [];
    for (let n = compact(), j = 0; j < n; j++) {
      const hotkey = hex(bytes.slice(at, at + 32));
      at += 32;
      const validatorName = text();
      const weight = Number(uint(4)) / 1_000_000;
      const staked = uint(8);
      validators.push({hotkey, name: validatorName, weight, staked});
    }
    list.push({basket, name, symbol, token, cap, held, rate, status, validators});
  }
  return list;
}

/** `RailsApi.tao_vault`: what the shares of canonical TAO divide, the shares, the rate. */
export async function taoVault(
  hub: Hub,
): Promise<{index: bigint; shares: bigint; rate: bigint}> {
  const bytes = getBytes((await hub.send('state_call', ['RailsApi_tao_vault', '0x'])) as string);
  return {
    index: readUint(bytes, 0, 8),
    shares: readUint(bytes, 8, 8),
    rate: readUint(bytes, 16, 16),
  };
}

/**
 * Whether the hub serves orders of `address` now: while its beta allowlist is on, only
 * the payers on the list (`Rails.BetaAllowlistEnabled`, `Rails.BetaAllowlist`). The hub
 * refunds the orders of the others; the portals take them all.
 */
export async function betaAllowed(hub: Hub, address: string): Promise<boolean> {
  const prefix = '0x' + twox128('Rails');
  const enabled = (await hub.send('state_getStorage', [
    prefix + twox128('BetaAllowlistEnabled'),
  ])) as string | null;
  if (!enabled || enabled === '0x00') return true;
  const listed = (await hub.send('state_getStorage', [
    prefix + twox128('BetaAllowlist') + twox64Concat(address.toLowerCase()),
  ])) as string | null;
  return listed !== null;
}

/** The TAO and the alpha in the pool of `netuid`: its spot price is `tao / alpha`. */
export async function subnetSpot(hub: Hub, netuid: number): Promise<{tao: bigint; alpha: bigint}> {
  const key = (item: string) =>
    '0x' + twox128('SubtensorModule') + twox128(item) + new Writer().uint(netuid, 2).hex().slice(2);
  const [tao, alpha] = (await Promise.all([
    hub.send('state_getStorage', [key('SubnetTAO')]),
    hub.send('state_getStorage', [key('SubnetAlphaIn')]),
  ])) as (string | null)[];
  const value = (hexValue: string | null) =>
    hexValue ? readUint(getBytes(hexValue), 0, 8) : ZERO;
  return {tao: value(tao), alpha: value(alpha)};
}

export type HubService = {
  netuid: number;
  /** The service's hotkey on Bittensor: 32 bytes, hex. */
  account: `0x${string}`;
  /** The document that describes what the service sells. */
  url: string;
};

/**
 * The services that sell credits now: each `SubtensorModule.Services` entry of a subnet
 * where gamma can be minted (`GammaEnabled` and `SubnetGammaEnabled`), as the hub checks
 * it when it buys credits. Keys: the prefix, the netuid (`Identity`), then the hotkey
 * (`Blake2_128Concat`: 16 bytes of hash, then the 32 bytes).
 */
export async function gammaServices(hub: Hub): Promise<HubService[]> {
  const module = twox128('SubtensorModule');
  const enabled = (await hub.send('state_getStorage', ['0x' + module + twox128('GammaEnabled')])) as
    | string
    | null;
  if (enabled !== '0x01') return [];
  const prefix = '0x' + module + twox128('Services');
  const keys: string[] = [];
  for (let start: string | null = null; ; ) {
    const page = (await hub.send('state_getKeysPaged', [prefix, 1000, start ?? prefix])) as string[];
    keys.push(...page);
    if (page.length < 1000) break;
    start = page[page.length - 1];
  }
  const found = keys.map((key) => {
    const bytes = getBytes(key);
    const netuid = Number(readUint(bytes, 32, 2));
    const account = hexlify(bytes.slice(bytes.length - 32)) as `0x${string}`;
    return {key, netuid, account};
  });
  const netuids = [...new Set(found.map((s) => s.netuid))];
  const gamma = (await Promise.all(
    netuids.map((netuid) =>
      hub.send('state_getStorage', [
        '0x' + module + twox128('SubnetGammaEnabled') + new Writer().uint(netuid, 2).hex().slice(2),
      ]),
    ),
  )) as (string | null)[];
  const open = new Set(netuids.filter((_, i) => gamma[i] === '0x01'));
  const chosen = found.filter((s) => open.has(s.netuid));
  const values = (await Promise.all(
    chosen.map((s) => hub.send('state_getStorage', [s.key])),
  )) as (string | null)[];
  const decoder = new TextDecoder();
  return chosen
    .map((s, i) => {
      // `ServiceInfo { url: BoundedVec<u8> }`: a compact length, then the bytes.
      const value = values[i];
      let url = '';
      if (value) {
        const bytes = getBytes(value);
        const [length, size] = readCompact(bytes, 0);
        url = decoder.decode(bytes.slice(size, size + length));
      }
      return {netuid: s.netuid, account: s.account, url};
    })
    .sort((a, b) => a.netuid - b.netuid);
}
