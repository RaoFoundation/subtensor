/**
 * Pre-flight cap checks. Live mode reads depositBounds / limits / escrowed / paused
 * on-chain. Mock mode uses the mock backend's caps.
 */

import type {Rails} from './client';
import {depositBounds} from './client';
import type {Target} from './orders';
import {STABLE_DECIMALS, ZERO} from './units';
import type {MockBackend} from './mock/backend';
import type {MockCaps} from './mock/store';

export type CapsSnapshot = {
  /** Max USDC (6 decimals) you can send now for this target. */
  maxNow: bigint;
  minDeposit: bigint;
  escrowUsedUsd: number;
  escrowCapUsd: number;
  /** What the hourly window took in the last hour; `null` where the page does not know. */
  hourlyUsedUsd: number | null;
  hourlyCapUsd: number;
  messageCapUsd: number;
  paused: boolean;
  orderSlots: number;
  /** Plain reason when the amount is not allowed, else null. */
  blockReason: string | null;
};

export function capsFromMock(caps: MockCaps, amountWallet: bigint | null): CapsSnapshot {
  const maxNow = BigInt(Math.floor(caps.messageCapUsd * 10 ** STABLE_DECIMALS));
  const hourlyRoom = BigInt(
    Math.max(0, Math.floor((caps.hourlyCapUsd - (caps.hourlyUsedUsd ?? 0)) * 1e6)),
  );
  const escrowRoom = BigInt(
    Math.max(0, Math.floor((caps.escrowCapUsd - caps.escrowUsedUsd) * 1e6)),
  );
  let room = maxNow;
  if (hourlyRoom < room) room = hourlyRoom;
  if (escrowRoom < room) room = escrowRoom;
  if (caps.paused || caps.orderSlots === 0) room = ZERO;

  let blockReason: string | null = null;
  if (caps.paused) blockReason = 'The bridge is paused.';
  else if (caps.orderSlots === 0)
    blockReason = 'The bridge is busy: Bittensor cannot answer another order yet.';
  else if (amountWallet !== null && amountWallet > room) {
    if (amountWallet > maxNow)
      blockReason = `Above the per-message cap of $${caps.messageCapUsd}. Try a smaller amount.`;
    else if (amountWallet > hourlyRoom)
      blockReason = `Above what is left of this hour's $${caps.hourlyCapUsd} cap. Try less, or later.`;
    else if (amountWallet > escrowRoom)
      blockReason = `The bridge's escrow is nearly full ($${caps.escrowUsedUsd} of $${caps.escrowCapUsd}). Try less, or later.`;
  }

  return {
    maxNow: room,
    minDeposit: BigInt(Math.floor(caps.minDepositUsd * 1e6)),
    escrowUsedUsd: caps.escrowUsedUsd,
    escrowCapUsd: caps.escrowCapUsd,
    hourlyUsedUsd: caps.hourlyUsedUsd,
    hourlyCapUsd: caps.hourlyCapUsd,
    messageCapUsd: caps.messageCapUsd,
    paused: caps.paused,
    orderSlots: caps.orderSlots,
    blockReason,
  };
}

/** Live on-chain pre-flight using depositBounds plus portal view getters. */
export async function loadLiveCaps(
  rails: Rails,
  target: Target,
  amountWallet: bigint | null,
  displayCaps: {escrow: number; message: number; hourly: number; minDeposit: number},
): Promise<CapsSnapshot> {
  const [bounds, paused, slots, escrowed] = await Promise.all([
    depositBounds(rails, target),
    rails.portal.paused?.().catch(() => false) as Promise<boolean>,
    rails.portal.orderSlots().catch(() => BigInt(0)) as Promise<bigint>,
    rails.portal.escrowed?.().catch(() => BigInt(0)) as Promise<bigint>,
  ]);

  const escrowUsedUsd = Number(escrowed) / 1e9;
  let blockReason: string | null = null;
  if (paused) blockReason = 'The bridge is paused.';
  else if (slots === ZERO)
    blockReason = 'The bridge is busy: Bittensor cannot answer another order yet.';
  else if (amountWallet !== null && bounds.most === ZERO)
    blockReason = 'No room under the current caps. Try a smaller amount, or later.';
  else if (amountWallet !== null && amountWallet > bounds.most)
    blockReason = `Above what you can send now (max ${Number(bounds.most) / 1e6} USDC).`;
  else if (amountWallet !== null && amountWallet < bounds.least)
    blockReason = `Below the minimum deposit of ${Number(bounds.least) / 1e6} USDC.`;

  return {
    maxNow: bounds.most,
    minDeposit: bounds.least,
    escrowUsedUsd,
    escrowCapUsd: displayCaps.escrow,
    // The page does not read the window; the deposit bounds already apply it.
    hourlyUsedUsd: null,
    hourlyCapUsd: displayCaps.hourly,
    messageCapUsd: displayCaps.message,
    paused: Boolean(paused),
    orderSlots: Number(slots),
    blockReason,
  };
}

export async function loadMockCaps(
  mock: MockBackend,
  amountWallet: bigint | null,
): Promise<CapsSnapshot> {
  const caps = await mock.loadCaps();
  return capsFromMock(caps, amountWallet);
}
