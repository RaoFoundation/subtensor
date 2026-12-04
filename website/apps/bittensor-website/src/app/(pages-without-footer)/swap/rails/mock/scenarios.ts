/**
 * Scripted paths the mock backend can run. Each one exercises a different UI state
 * so Jacob can review the page without a chain or funds.
 */

export type MockScenarioId =
  | 'happy-tao'
  | 'happy-alpha'
  | 'happy-basket'
  | 'happy-credits'
  | 'happy-tusd'
  | 'slow-relay'
  | 'signer-quorum-stuck'
  | 'refund-slippage'
  | 'cap-exceeded-before-send'
  | 'cap-hit-mid-flight'
  | 'rpc-down-recovering'
  | 'reject-signature'
  | 'insufficient-usdc'
  | 'insufficient-gas'
  | 'reload-mid-order';

export type SwapMode = 'token' | 'tao' | 'basket' | 'credits' | 'tusd';

export type MockScenario = {
  id: MockScenarioId;
  label: string;
  group: 'happy' | 'relay' | 'limits' | 'wallet' | 'network';
  /** Which form mode best exercises this path. */
  suggestedMode: SwapMode;
  description: string;
};

export const MOCK_SCENARIOS: readonly MockScenario[] = [
  {
    id: 'happy-tao',
    label: 'Happy · TAO',
    group: 'happy',
    suggestedMode: 'tao',
    description: 'Buy TEST-TAO end to end in about two minutes.',
  },
  {
    id: 'happy-alpha',
    label: 'Happy · alpha',
    group: 'happy',
    suggestedMode: 'token',
    description: 'Buy a subnet token (TEST-CHUTES) with a normal settle.',
  },
  {
    id: 'happy-basket',
    label: 'Happy · basket',
    group: 'happy',
    suggestedMode: 'basket',
    description: 'Buy the validator basket token end to end.',
  },
  {
    id: 'happy-credits',
    label: 'Happy · credits',
    group: 'happy',
    suggestedMode: 'credits',
    description: 'Buy service credits that stay on Bittensor.',
  },
  {
    id: 'happy-tusd',
    label: 'Happy · tUSD',
    group: 'happy',
    suggestedMode: 'tusd',
    description: 'Mint tUSD to a pasted SS58 account.',
  },
  {
    id: 'slow-relay',
    label: 'Slow relay',
    group: 'relay',
    suggestedMode: 'token',
    description: 'Each leg takes longer. ETA copy and patience matter.',
  },
  {
    id: 'signer-quorum-stuck',
    label: 'Signer quorum stuck',
    group: 'relay',
    suggestedMode: 'token',
    description: 'Signers stall at 2 of 3. Stepper stays on quorum.',
  },
  {
    id: 'refund-slippage',
    label: 'Refund on slippage',
    group: 'relay',
    suggestedMode: 'token',
    description: 'Hub refunds after price moves past the minimum.',
  },
  {
    id: 'cap-exceeded-before-send',
    label: 'Cap before send',
    group: 'limits',
    suggestedMode: 'token',
    description: 'Pre-flight blocks an amount above the per-message cap.',
  },
  {
    id: 'cap-hit-mid-flight',
    label: 'Cap mid-flight',
    group: 'limits',
    suggestedMode: 'token',
    description: 'Order is accepted, then refunded for an escrow/hourly cap.',
  },
  {
    id: 'rpc-down-recovering',
    label: 'RPC down → recover',
    group: 'network',
    suggestedMode: 'token',
    description: 'Reads fail for a few seconds, then the fallback recovers.',
  },
  {
    id: 'reject-signature',
    label: 'User rejects sign',
    group: 'wallet',
    suggestedMode: 'token',
    description: 'Wallet popup is closed. Plain error with Retry.',
  },
  {
    id: 'insufficient-usdc',
    label: 'Insufficient USDC',
    group: 'wallet',
    suggestedMode: 'token',
    description: 'Balance is below the amount. Form blocks with a next step.',
  },
  {
    id: 'insufficient-gas',
    label: 'Insufficient gas',
    group: 'wallet',
    suggestedMode: 'token',
    description: 'ETH on Base is too low. Block before the wallet prompt.',
  },
  {
    id: 'reload-mid-order',
    label: 'Reload mid-order',
    group: 'relay',
    suggestedMode: 'token',
    description: 'Persists an in-flight order so a reload resumes the stepper.',
  },
];

export function scenarioById(id: string | null | undefined): MockScenario {
  return MOCK_SCENARIOS.find((s) => s.id === id) ?? MOCK_SCENARIOS[0];
}

/** Milliseconds between pipeline legs for each scenario. */
export function scenarioTimings(id: MockScenarioId): {
  approveMs: number;
  depositMs: number;
  confirmationsMs: number;
  messageMs: number;
  quorumMs: number;
  settleMs: number;
  returnMs: number;
  payoutMs: number;
  /** After this many quorum ticks without progress, stay stuck. */
  stuckAfterQuorum?: boolean;
  /** Hub outcome once settle finishes. */
  outcome: 'settled' | 'refunded';
  refundReason?: string;
} {
  const normal = {
    approveMs: 600,
    depositMs: 900,
    confirmationsMs: 1_200,
    messageMs: 1_500,
    quorumMs: 1_800,
    settleMs: 2_000,
    returnMs: 1_500,
    payoutMs: 1_200,
    outcome: 'settled' as const,
  };
  switch (id) {
    case 'slow-relay':
      return {
        ...normal,
        confirmationsMs: 3_000,
        messageMs: 4_000,
        quorumMs: 5_000,
        settleMs: 6_000,
        returnMs: 4_000,
        payoutMs: 3_000,
      };
    case 'signer-quorum-stuck':
      return {...normal, quorumMs: 2_500, stuckAfterQuorum: true};
    case 'refund-slippage':
      return {...normal, outcome: 'refunded', refundReason: 'SlippageExceeded'};
    case 'cap-hit-mid-flight':
      return {...normal, outcome: 'refunded', refundReason: 'EscrowCapExceeded'};
    case 'reload-mid-order':
      return {...normal, messageMs: 4_000, quorumMs: 4_000, settleMs: 4_000};
    default:
      return normal;
  }
}
