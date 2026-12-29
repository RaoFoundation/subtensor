/**
 * Orders, as the portal sends them to the hub. The page builds one only to ask the hub
 * for a quote; the contracts build the ones that count.
 */

import {AbiCoder, ZeroAddress, zeroPadValue} from 'ethers';
import {formatUnits9, percentOf, ZERO} from './units';

/** What an order pays with. */
export type Source =
  | {kind: 'stable'}
  | {kind: 'tao'}
  | {kind: 'alpha'; netuid: number}
  | {kind: 'basket'; basket: number};

/** What an order asks for. */
export type Target =
  /**
   * The stablecoin, in `coin`: its place in the vault's list, from 1. Zero or none: the
   * coin that the recipient chose at the vault.
   */
  | {kind: 'stable'; to: string; coin?: number}
  | {kind: 'tao'; to: string}
  | {kind: 'alpha'; netuid: number; to: string}
  | {kind: 'credits'; netuid: number; service: string; beneficiary: string}
  /** tUSD at an account on Bittensor: 32 bytes, hex. */
  | {kind: 'tusd'; account: string}
  | {kind: 'basket'; basket: number; to: string};

/**
 * The bridge fee of an order, as the page shows it. Of the orders of this page the hub
 * charges one: the stablecoin for tUSD (`Rails.TusdFee`, which the admin can change). Such
 * an order is one for one but for the fee, so the fee is what the quote leaves out.
 *
 * @param amount What is paid, in the hub's 9 decimals.
 * @param amountOut What the hub would deliver now, in the same decimals.
 */
export function bridgeFee(
  source: Source,
  target: Target,
  amount: bigint,
  amountOut: bigint,
): string {
  if (source.kind !== 'stable' || target.kind !== 'tusd') return 'None';
  const fee = amount > amountOut ? amount - amountOut : ZERO;
  if (fee === ZERO) return 'None';
  return `${formatUnits9(fee, 6)} tUSD (${percentOf(fee, amount)})`;
}

/** The `Wire.Destination` struct of the contracts. */
export type Destination = {kind: number; netuid: number; recipient: string; beneficiary: string};

const ORDER_VERSION = 1;

function sourceCode(source: Source): [number, number] {
  switch (source.kind) {
    case 'stable':
      return [0, 0];
    case 'tao':
      return [1, 0];
    case 'alpha':
      return [2, source.netuid];
    case 'basket':
      return [3, source.basket];
    default: {
      const unknown: never = source;
      throw new Error(`unknown source ${JSON.stringify(unknown)}`);
    }
  }
}

export function destinationOf(target: Target): Destination {
  switch (target.kind) {
    case 'stable':
      // The netuid field names the coin to pay in.
      return {
        kind: 0,
        netuid: target.coin ?? 0,
        recipient: zeroPadValue(target.to, 32),
        beneficiary: ZeroAddress,
      };
    case 'tao':
      return {kind: 1, netuid: 0, recipient: zeroPadValue(target.to, 32), beneficiary: ZeroAddress};
    case 'alpha':
      return {
        kind: 2,
        netuid: target.netuid,
        recipient: zeroPadValue(target.to, 32),
        beneficiary: ZeroAddress,
      };
    case 'credits':
      return {
        kind: 3,
        netuid: target.netuid,
        recipient: target.service,
        beneficiary: target.beneficiary,
      };
    case 'tusd':
      return {kind: 4, netuid: 0, recipient: target.account, beneficiary: ZeroAddress};
    case 'basket':
      return {
        kind: 6,
        netuid: target.basket,
        recipient: zeroPadValue(target.to, 32),
        beneficiary: ZeroAddress,
      };
    default: {
      const unknown: never = target;
      throw new Error(`unknown target ${JSON.stringify(unknown)}`);
    }
  }
}

/** The twelve words of an order of `amount` (9 decimals), for the hub's `quote`. */
export function encodeOrder(source: Source, amount: bigint, target: Target): string {
  const [sourceKind, sourceNetuid] = sourceCode(source);
  const destination = destinationOf(target);
  return AbiCoder.defaultAbiCoder().encode(
    [
      'uint8',
      'uint64',
      'address',
      'uint8',
      'uint16',
      'uint64',
      'uint8',
      'uint16',
      'bytes32',
      'address',
      'uint64',
      'uint64',
    ],
    [
      ORDER_VERSION,
      0,
      ZeroAddress,
      sourceKind,
      sourceNetuid,
      amount,
      destination.kind,
      destination.netuid,
      destination.recipient,
      destination.beneficiary,
      0,
      0,
    ],
  );
}

/** The hub has not set aside what it needs to answer one more order from this chain. */
const BUSY = 'The bridge is busy: Bittensor cannot answer another order yet. Try again soon.';

/** Why the hub would refund an order, or why the portal would not take it, in words. */
export function explainRefusal(reason: string): string {
  const reasons: Record<string, string> = {
    AmountTooLow: 'The amount is too small to settle.',
    SlippageExceeded: 'The price moved past your limit.',
    SlippageTooHigh: 'The amount is too large for the subnet pool right now.',
    InvalidRoute: 'This order cannot be made: check the address that receives.',
    MarketCapExceeded: 'This token is at its cap for now.',
    TaoCapExceeded: 'Canonical TAO on this chain is at its cap for now.',
    MarketClosed: 'This subnet was dissolved. Its token can be sold, not bought.',
    MarketSettling: 'This subnet is being dissolved. Try again when that is done.',
    MarketUnknown: 'This subnet has no token.',
    TokenNotRegistered: 'This token is not listed on this chain.',
    TwapUnavailable: 'The pool is too new to price credits. Try again later.',
    SwapTooLarge: 'The amount is too large for the pool right now.',
    SwapRateLimited: 'The pool has reached its flow limit. Try again in a few minutes.',
    PoolDisabled: 'The pool is paused.',
    ReserveTooLow: 'The pool cannot fill this amount.',
    NoLiquidity: 'The pool has no liquidity yet.',
    Unbacked: 'There is not that much of this token on this chain.',
    BridgeDisabled: 'The bridge is paused.',
    NoOrderSlot: BUSY,
    MessagesNotFunded: BUSY,
    OutboxFull: BUSY,
    MintCapExceeded: 'The bridge is at its cap for now.',
    MintRateLimited: 'The bridge has reached its rate limit. Try again in a few minutes.',
    BelowMinimumDeposit: 'The amount is below the smallest deposit that the bridge takes.',
    DepositLimit:
      'The amount is above what the bridge takes now. Its hourly limits refill over an hour: try less, or later.',
    AboveMessageLimit: 'The amount is above what the bridge carries in one order. Try less.',
    RateLimited:
      'The bridge has reached its hourly limit. It refills over an hour: try less, or later.',
    EscrowCapExceeded: 'The bridge holds as much as it may for now. Try less, or later.',
    PriceUnavailable: 'Bittensor has no TAO price to count this order with yet. Try again later.',
    ServiceDoesNotExist: 'This service does not take credits.',
    BasketUnknown: 'This basket has no token.',
    BasketCapExceeded: 'This basket is at its cap for now.',
    BasketFull: 'The validators of this basket hold as much as they may for now.',
    BasketImpaired:
      'This basket takes no order now: its validator moved to a new hotkey, and the bridge follows it within a few blocks.',
    BasketClosed:
      'This basket takes sales only: its validator left the root network or is kept out of the bridge.',
    TaoUsdPriceUnavailable: 'The TAO price feed is stale. Try again in a few minutes.',
    InsufficientLiquidity: 'The subnet pool cannot fill this amount.',
  };
  return reasons[reason] ?? `The hub would refund this order (${reason || 'no reason given'}).`;
}
