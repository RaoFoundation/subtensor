import {isUnauthorized} from './authorize';
/**
 * Plain-language errors with a recovery action. Maps wallet, RPC, revert and cap
 * failures to copy the user can act on, plus a copyable support id.
 */

import {explainRefusal} from './orders';

export type ErrorAction = {
  label: string;
  kind: 'retry' | 'switch-network' | 'connect' | 'top-up' | 'dismiss';
};

export type AppError = {
  title: string;
  detail: string;
  action: ErrorAction | null;
  supportId: string;
  /** Original code or reason, for support. */
  code: string | null;
};

let supportSeq = 0;

export function supportId(prefix = 'err'): string {
  supportSeq += 1;
  return `${prefix}-${Date.now().toString(36)}-${supportSeq.toString(36)}`;
}

export function toAppError(cause: unknown, fallbackAction: ErrorAction | null = {label: 'Try again', kind: 'retry'}): AppError {
  const error = cause as {
    shortMessage?: string;
    reason?: string;
    message?: string;
    code?: unknown;
    action?: string;
    data?: {message?: string};
    info?: {error?: {code?: unknown; message?: string}};
  };
  const code =
    error.code !== undefined && error.code !== null ? String(error.code) : null;
  const message =
    error.shortMessage ?? error.reason ?? error.data?.message ?? error.message ?? '';

  if (isUnauthorized(error) || isUnauthorized(error.info?.error)) {
    return {
      title: 'Your wallet has not let this page use the account',
      detail:
        'Open the wallet, allow this site to use your account on Base (or disconnect here and connect again), then try again.',
      action: {label: 'Try again', kind: 'retry'},
      supportId: supportId('auth'),
      code,
    };
  }
  if (code === '4001' || code === 'ACTION_REJECTED' || /user rejected|declined/i.test(message)) {
    return {
      title: 'You closed the wallet prompt',
      detail: 'Nothing was sent. You can try again when you are ready.',
      action: {label: 'Try again', kind: 'retry'},
      supportId: supportId('reject'),
      code,
    };
  }
  if (code === 'WRONG_NETWORK' || /wrong network|chain/i.test(message)) {
    return {
      title: 'Wrong network',
      detail: 'This bridge runs on Base. Switch your wallet to Base to continue.',
      action: {label: 'Switch to Base', kind: 'switch-network'},
      supportId: supportId('net'),
      code,
    };
  }
  if (code === 'NO_WALLET') {
    return {
      title: 'Wallet not connected',
      detail: 'Connect a wallet to sign. You can still browse markets and quotes.',
      action: {label: 'Connect wallet', kind: 'connect'},
      supportId: supportId('wallet'),
      code,
    };
  }
  if (code === 'SESSION_CHANGED' || /wallet (account|network) changed/i.test(message)) {
    return {
      title: 'Wallet changed',
      detail: 'Your account or network changed while you were reviewing. Check the order and confirm again.',
      action: {label: 'Review again', kind: 'retry'},
      supportId: supportId('session'),
      code,
    };
  }
  if (
    code === 'INSUFFICIENT_USDC' ||
    /insufficient.*(usdc|balance|funds(?! for gas))/i.test(message)
  ) {
    return {
      title: 'Not enough USDC',
      detail:
        'You need USDC on Base for this amount. Bridge USDC to Base, or lower the amount.',
      action: {label: 'Dismiss', kind: 'dismiss'},
      supportId: supportId('usdc'),
      code,
    };
  }
  if (
    code === 'INSUFFICIENT_FUNDS' ||
    /insufficient funds for gas|gas required exceeds/i.test(message)
  ) {
    return {
      title: 'Not enough ETH for gas',
      detail:
        'You need a little ETH on Base (about a few cents) to pay for your own transaction. The bridge fee is still zero.',
      action: {label: 'Dismiss', kind: 'dismiss'},
      supportId: supportId('gas'),
      code,
    };
  }
  // A public endpoint that limits requests answers a read with an error that ethers reports
  // as a revert without data: it is the endpoint, not the contract.
  const inner = error.info?.error;
  // The portal's views do not revert: a read that fails without data is the endpoint's.
  const limited =
    (code === 'CALL_EXCEPTION' && error.action === 'call' && /missing revert data/i.test(message)) ||
    String(inner?.code) === '-32007' ||
    String(inner?.code) === '-32005' ||
    /\/sec|rate.?limit|too many requests/i.test(inner?.message ?? '');
  if (
    limited ||
    code === 'RPC_DOWN' ||
    /rpc|network error|failed to fetch|429|503/i.test(message)
  ) {
    return {
      code: limited ? 'RPC_DOWN' : code,
      title: 'Network hiccup',
      detail: 'The chain or hub RPC did not answer, or asked the page to slow down. We retry.',
      action: {label: 'Retry', kind: 'retry'},
      supportId: supportId('rpc'),
    };
  }
  if (code === '-32002' || /already pending|request.*pending/i.test(message)) {
    return {
      title: 'Wallet is waiting on you',
      detail: 'Open your wallet: a previous request is still open there.',
      action: {label: 'Dismiss', kind: 'dismiss'},
      supportId: supportId('pending'),
      code,
    };
  }

  // Cap / hub refusal reasons often arrive as the reason string alone.
  const refusal = explainRefusal(message) !== message || /^[A-Z][A-Za-z0-9]+$/.test(message);
  if (refusal && /^[A-Z]/.test(message) && !message.includes(' ')) {
    return {
      title: 'This order cannot go through',
      detail: explainRefusal(message),
      action: fallbackAction,
      supportId: supportId('refuse'),
      code: message,
    };
  }

  return {
    title: 'Something went wrong',
    detail: message || 'The request failed. You can try again.',
    action: fallbackAction,
    supportId: supportId('gen'),
    code,
  };
}

/** Older helper kept for log lines. */
export function describe(cause: unknown): string {
  const mapped = toAppError(cause, null);
  return mapped.detail;
}
