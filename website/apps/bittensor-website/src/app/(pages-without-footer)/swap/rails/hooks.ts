'use client';

import {useCallback, useEffect, useRef, useState} from 'react';
import {
  creditsOf,
  findAnswer,
  loadHoldings,
  loadTokens,
  orderStatus,
  quote,
  stableBalance,
  stableOwed,
  tusdBalance,
  type Answer,
  type Holding,
  type OrderStatus,
  type Quote,
  type Rails,
  type Sent,
  type Token,
} from './client';
import type {Source, Target} from './orders';
import {ZERO} from './units';
import {describe} from './useWallet';

const REFRESH_MS = 6_000;
const QUOTE_DELAY_MS = 350;
/** How long the page waits before it asks again for a quote that failed. */
const QUOTE_RETRY_MS = 1_500;
/** How often the page asks again for the quote of an order that has not changed. */
const QUOTE_REFRESH_MS = 10_000;
const ORDER_POLL_MS = 2_500;

/** The canonical tokens on the spoke. `null` while they load. */
export function useTokens(rails: Rails | null): Token[] | null {
  const [tokens, setTokens] = useState<Token[] | null>(null);
  useEffect(() => {
    if (!rails) return;
    let cancelled = false;
    const load = () =>
      loadTokens(rails)
        .then((loaded) => !cancelled && setTokens(loaded))
        .catch(() => undefined);
    load();
    // A market that is listed later appears without a reload.
    const timer = setInterval(load, 5 * REFRESH_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [rails]);
  return tokens;
}

export type Portfolio = {
  stable: bigint | null;
  /** The stablecoin that the vault still owes the account. */
  owed: bigint;
  holdings: Record<string, Holding>;
  /** Credits bought for the account, by service account. */
  credits: Record<string, bigint>;
  refresh: () => void;
};

/** What the account holds, refreshed while the page is open. */
export function usePortfolio(rails: Rails | null, account: string | null, tokens: Token[] | null) {
  const [stable, setStable] = useState<bigint | null>(null);
  const [owed, setOwed] = useState<bigint>(ZERO);
  const [holdings, setHoldings] = useState<Record<string, Holding>>({});
  const [credits, setCredits] = useState<Record<string, bigint>>({});
  const [tick, setTick] = useState(0);
  const refresh = useCallback(() => setTick((value) => value + 1), []);

  useEffect(() => {
    if (!rails || !account) {
      setStable(null);
      setOwed(ZERO);
      setHoldings({});
      setCredits({});
      return;
    }
    let cancelled = false;
    const load = async () => {
      const [balance, stillOwed, held, spent] = await Promise.all([
        stableBalance(rails, account),
        stableOwed(rails, account).catch(() => ZERO),
        loadHoldings(rails, tokens ?? [], account),
        Promise.all(
          rails.config.services.map((service) =>
            creditsOf(rails, service.netuid, service.account, account).catch(() => ZERO),
          ),
        ),
      ]);
      if (cancelled) return;
      setStable(balance);
      setOwed(stillOwed);
      setHoldings(held);
      setCredits(
        Object.fromEntries(rails.config.services.map((service, i) => [service.account, spent[i]])),
      );
    };
    load().catch(() => undefined);
    const timer = setInterval(() => load().catch(() => undefined), REFRESH_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [rails, account, tokens, tick]);

  return {stable, owed, holdings, credits, refresh} satisfies Portfolio;
}

/**
 * The tUSD at an account on Bittensor (32 bytes, hex), or `null` while it is not known.
 * It is read again when `refresh` changes.
 */
export function useTusdBalance(
  rails: Rails | null,
  account: string | null,
  refresh: unknown,
): bigint | null {
  const [balance, setBalance] = useState<bigint | null>(null);
  useEffect(() => {
    if (!rails || !account) {
      setBalance(null);
      return;
    }
    let cancelled = false;
    tusdBalance(rails, account)
      .then((held) => !cancelled && setBalance(held))
      .catch(() => undefined);
    const timer = setInterval(
      () =>
        tusdBalance(rails, account)
          .then((held) => !cancelled && setBalance(held))
          .catch(() => undefined),
      REFRESH_MS,
    );
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [rails, account, refresh]);
  return balance;
}

export type QuoteState =
  | {state: 'idle'}
  | {state: 'loading'}
  | {state: 'ready'; amountOut: bigint}
  | {state: 'refused'; reason: string}
  | {state: 'error'; message: string};

/** The hub's quote for an order, asked again a moment after the order changes. */
export function useQuote(
  rails: Rails | null,
  source: Source | null,
  amount: bigint | null,
  target: Target | null,
): QuoteState {
  const [state, setState] = useState<QuoteState>({state: 'idle'});
  // The order as text: an effect compares its dependencies by identity.
  const key =
    source && target && amount ? JSON.stringify([source, amount.toString(), target]) : null;

  useEffect(() => {
    if (!rails || !key || !source || !target || !amount) {
      setState({state: 'idle'});
      return;
    }
    let cancelled = false;
    setState({state: 'loading'});
    // A public endpoint drops a read now and then: a quote is asked again twice before the
    // page shows that it failed.
    const ask = (tries: number): Promise<Quote> =>
      quote(rails, source, amount, target).catch((cause) =>
        tries > 0 && !cancelled
          ? new Promise<Quote>((resolve) => setTimeout(resolve, QUOTE_RETRY_MS)).then(() =>
              ask(tries - 1),
            )
          : Promise.reject(cause),
      );
    const show = (result: Quote) => {
      if (cancelled) return;
      setState(
        result.ok
          ? {state: 'ready', amountOut: result.amountOut}
          : {state: 'refused', reason: result.reason},
      );
    };
    const timer = setTimeout(() => {
      ask(2)
        .then(show)
        .catch((cause) => !cancelled && setState({state: 'error', message: describe(cause)}));
    }, QUOTE_DELAY_MS);
    // The quote is asked again while the order stays the same, so that it never goes
    // stale on the review screen. A failed refresh keeps the last answer.
    const again = setInterval(() => {
      quote(rails, source, amount, target).then(show, () => undefined);
    }, QUOTE_REFRESH_MS);
    return () => {
      cancelled = true;
      clearTimeout(timer);
      clearInterval(again);
    };
    // `key` stands for source, amount and target.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [rails, key]);

  return state;
}

/** Where an order is on its way. */
export type OrderProgress = {
  sent: Sent;
  /**
   * What a settled order leaves on Bittensor and does not pay out on the spoke: "credits"
   * or "tUSD". `null` for an order that ends with a payment on the spoke.
   */
  stays: string | null;
  status: OrderStatus;
  /** What the hub delivered, once it settled the order. */
  amountOut: bigint | null;
  /** The portal's payment, once it arrived. */
  answer: Answer | null;
  startedAt: number;
  finishedAt: number | null;
};

/** Follows one order from the wallet to the hub and back. */
export function useOrder(rails: Rails | null, onFinished: () => void) {
  const [progress, setProgress] = useState<OrderProgress | null>(null);
  const finished = useRef(onFinished);
  finished.current = onFinished;

  const track = useCallback((sent: Sent, stays: string | null) => {
    setProgress({
      sent,
      stays,
      status: 'pending',
      amountOut: null,
      answer: null,
      startedAt: Date.now(),
      finishedAt: null,
    });
  }, []);

  const nonce = progress?.sent.nonce ?? null;
  const done = progress?.finishedAt != null;

  useEffect(() => {
    if (!rails || nonce === null || done) return;
    let cancelled = false;
    const poll = async () => {
      const current = await orderStatus(rails, nonce);
      if (cancelled) return;
      setProgress((previous) => {
        if (!previous || previous.sent.nonce !== nonce) return previous;
        return {...previous, status: current.status, amountOut: current.amountOut};
      });
      if (current.status === 'pending') return;
      // A settled order that pays out, and a refund, both end with a payment on the spoke.
      const awaitsPayment =
        current.status === 'refunded' || (current.status === 'settled' && !progress?.stays);
      const answer = awaitsPayment
        ? await findAnswer(rails, nonce, progress?.sent.block ?? 0)
        : null;
      if (cancelled || (awaitsPayment && !answer)) return;
      setProgress((previous) =>
        previous && previous.sent.nonce === nonce
          ? {...previous, answer, finishedAt: Date.now()}
          : previous,
      );
      finished.current();
    };
    poll().catch(() => undefined);
    const timer = setInterval(() => poll().catch(() => undefined), ORDER_POLL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
    // The order's own fields are read through `progress` but do not restart the polling.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [rails, nonce, done]);

  return {progress, track, clear: useCallback(() => setProgress(null), [])};
}

/** Seconds since `since`, counted once a second until `until`. */
export function useElapsed(since: number | null, until: number | null): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (since === null || until !== null) return;
    const timer = setInterval(() => setNow(Date.now()), 1_000);
    return () => clearInterval(timer);
  }, [since, until]);
  if (since === null) return 0;
  return Math.max(0, Math.round(((until ?? now) - since) / 1_000));
}
