/**
 * What the swap form trades: the stablecoin on one side, one asset of the rails on the
 * other. This file reads the form into the order that the hub is asked for.
 */

import type {Service} from './config';
import {toHubUnits, type Token} from './rails/client';
import type {Source, Target} from './rails/orders';
import {parseAmount, STABLE_DECIMALS, ZERO} from './rails/units';

/** The stablecoin that the form pays with, and sells for. */
export const STABLE = 'USDC';

/** `buy`: the stablecoin pays for the asset. `sell`: the asset is sold for the stablecoin. */
export type Side = 'buy' | 'sell';

/**
 * What the stablecoin is traded for. A token arrives in the wallet and can be sold again.
 * Credits and tUSD stay on Bittensor: they are bought here, and not sold here.
 */
export type Asset =
  | {kind: 'token'; token: Token}
  | {kind: 'credits'; service: Service}
  | {kind: 'tusd'};

/** A name for an asset that stays the same while the page is open. */
export function assetKey(asset: Asset): string {
  switch (asset.kind) {
    case 'token':
      return `token:${asset.token.address}`;
    case 'credits':
      return `credits:${asset.service.netuid}:${asset.service.account}`;
    case 'tusd':
      return 'tusd';
    default: {
      const unknown: never = asset;
      return unknown;
    }
  }
}

/** What the form calls an asset. */
export function assetName(asset: Asset): string {
  switch (asset.kind) {
    case 'token':
      return asset.token.symbol;
    case 'credits':
      return `${asset.service.name} credits`;
    case 'tusd':
      return 'tUSD';
    default: {
      const unknown: never = asset;
      return unknown;
    }
  }
}

/** Whether a purchase of the asset arrives in the wallet. If not, it stays on Bittensor. */
export const arrivesInWallet = (asset: Asset) => asset.kind === 'token';

/** One trade, as the form describes it: what is paid, and what the hub is asked for. */
export type Trade = {
  source: Source;
  target: Target;
  /** What is paid, in the hub's 9 decimals. */
  amountHub: bigint;
  /** What is paid, in the units the wallet moves. */
  amountWallet: bigint;
  payUnit: string;
  receiveUnit: string;
  /** How to show what is received: the hub answers in 9 decimals. */
  receiveDigits: number;
  route: string;
  /**
   * What the order leaves on Bittensor and does not pay out to the wallet: "credits" or
   * "tUSD". `null` for a trade that ends with a payment to the wallet.
   */
  stays: string | null;
};

/** One unit in the hub's 9 decimals. */
const HUB_UNIT = BigInt(10) ** BigInt(9);

/** What one unit of what is paid buys, in the hub's 9 decimals. */
export const rateOf = (trade: Trade, amountOut: bigint) => (amountOut * HUB_UNIT) / trade.amountHub;

/**
 * Reads the form into a trade, or `null` while it does not describe one.
 *
 * @param tusdAccount The account on Bittensor that receives tUSD: 32 bytes, hex.
 * @param recipient The address on the wallet's chain that receives, and that pays.
 */
export function describeTrade(
  side: Side,
  asset: Asset,
  tusdAccount: string | null,
  recipient: string,
  amountText: string,
): Trade | null {
  const paysStable = side === 'buy' || asset.kind !== 'token';
  const amount = parseAmount(amountText, paysStable ? STABLE_DECIMALS : 9);
  if (amount === null || amount === ZERO) return null;
  const paid = {amountHub: paysStable ? toHubUnits(amount) : amount, amountWallet: amount};

  switch (asset.kind) {
    case 'credits':
      return {
        ...paid,
        source: {kind: 'stable'},
        target: {
          kind: 'credits',
          netuid: asset.service.netuid,
          service: asset.service.account,
          beneficiary: recipient,
        },
        payUnit: STABLE,
        receiveUnit: 'credits',
        receiveDigits: 2,
        route: `${STABLE} → tUSD → TAO → alpha → credits`,
        stays: 'credits',
      };
    case 'tusd':
      if (!tusdAccount) return null;
      return {
        ...paid,
        source: {kind: 'stable'},
        target: {kind: 'tusd', account: tusdAccount},
        payUnit: STABLE,
        receiveUnit: 'tUSD',
        receiveDigits: 2,
        route: `${STABLE} → tUSD`,
        stays: 'tUSD',
      };
    case 'token':
      if (!paysStable) {
        return {
          ...paid,
          source: sourceOf(asset.token),
          target: {kind: 'stable', to: recipient},
          payUnit: asset.token.symbol,
          receiveUnit: STABLE,
          receiveDigits: 2,
          route: routeFrom(asset.token),
          stays: null,
        };
      }
      return {
        ...paid,
        source: {kind: 'stable'},
        target: targetOf(asset.token, recipient),
        payUnit: STABLE,
        receiveUnit: asset.token.symbol,
        receiveDigits: 4,
        route: routeTo(asset.token),
        stays: null,
      };
    default: {
      const unknown: never = asset;
      return unknown;
    }
  }
}

/** How an order for `token` goes through the hub, from the stablecoin. */
function routeTo(token: Token): string {
  switch (token.kind) {
    case 'tao':
      return `${STABLE} → tUSD → TAO`;
    case 'alpha':
      return `${STABLE} → tUSD → TAO → alpha`;
    case 'basket':
      return `${STABLE} → tUSD → TAO → stake with the basket's validators`;
    default: {
      const unknown: never = token.kind;
      return unknown;
    }
  }
}

function routeFrom(token: Token): string {
  switch (token.kind) {
    case 'tao':
      return `TAO → tUSD → ${STABLE}`;
    case 'alpha':
      return `alpha → TAO → tUSD → ${STABLE}`;
    case 'basket':
      return `stake → TAO → tUSD → ${STABLE}`;
    default: {
      const unknown: never = token.kind;
      return unknown;
    }
  }
}

function sourceOf(token: Token): Source {
  switch (token.kind) {
    case 'tao':
      return {kind: 'tao'};
    case 'alpha':
      return {kind: 'alpha', netuid: token.netuid};
    case 'basket':
      return {kind: 'basket', basket: token.netuid};
    default: {
      const unknown: never = token.kind;
      return unknown;
    }
  }
}

function targetOf(token: Token, to: string): Target {
  switch (token.kind) {
    case 'tao':
      return {kind: 'tao', to};
    case 'alpha':
      return {kind: 'alpha', netuid: token.netuid, to};
    case 'basket':
      return {kind: 'basket', basket: token.netuid, to};
    default: {
      const unknown: never = token.kind;
      return unknown;
    }
  }
}
