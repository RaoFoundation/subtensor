'use client';

import clsx from 'clsx';
import {useState} from 'react';
import {useAccount, useWatchAsset} from 'wagmi';
import {useElapsed} from '../rails/hooks';
import type {MockOrderRecord, PipelineStep, StepState} from '../rails/mock/store';
import {TYPICAL_ETA_SECONDS} from '../config';
import styles from '../page.module.css';

const LABELS: Record<PipelineStep, string> = {
  baseTx: 'Deposit on Base',
  confirmations: 'Base confirmations',
  messageId: 'Message to Bittensor',
  signerQuorum: 'Signer quorum',
  hubSettlement: 'Hub settlement',
  returnMessage: 'Return message',
  payoutTx: 'Payout on Base',
};

function StepMark({state}: {state: StepState}) {
  const stroke = {
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth: 1.6,
    strokeLinecap: 'square' as const,
  };
  return (
    <svg className={styles.glyph} viewBox='0 0 12 12' aria-hidden='true'>
      {state === 'done' && <path d='M2 6.5 5 9.5 10 3' {...stroke} />}
      {state === 'failed' && <path d='M3 3 9 9M9 3 3 9' {...stroke} />}
      {(state === 'active' || state === 'waiting' || state === 'skipped') && (
        <circle cx='6' cy='6' r='2.5' fill='currentColor' />
      )}
    </svg>
  );
}

function detailFor(order: MockOrderRecord, step: PipelineStep): string | null {
  const {proofs} = order;
  switch (step) {
    case 'baseTx':
      return proofs.baseTx?.hash ? `${proofs.baseTx.hash.slice(0, 10)}…` : null;
    case 'confirmations':
      return order.steps.confirmations === 'done' ? 'final enough' : null;
    case 'messageId':
      return proofs.messageId ? `${proofs.messageId.slice(0, 10)}…` : null;
    case 'signerQuorum': {
      const q = proofs.signerQuorum;
      if (!q) return null;
      return `${q.collected} of ${q.threshold}${q.stuck ? ' · waiting on signers' : ''}`;
    }
    case 'hubSettlement':
      return proofs.hubSettlement?.detail ?? null;
    case 'returnMessage':
      return proofs.returnMessage?.hash ? `${proofs.returnMessage.hash.slice(0, 10)}…` : null;
    case 'payoutTx':
      if (proofs.payoutTx?.label?.includes('claimable')) return proofs.payoutTx.label;
      return proofs.payoutTx?.hash ? `${proofs.payoutTx.hash.slice(0, 10)}…` : null;
    default: {
      const _exhaustive: never = step;
      return _exhaustive;
    }
  }
}

function hrefFor(order: MockOrderRecord, step: PipelineStep): string | null {
  switch (step) {
    case 'baseTx':
      return order.proofs.baseTx?.url ?? null;
    case 'messageId':
      return null; // Hyperlane explorer would go here when wired
    case 'returnMessage':
      return order.proofs.returnMessage?.url ?? null;
    case 'payoutTx':
      return order.proofs.payoutTx?.url ?? null;
    default:
      return null;
  }
}

const ORDERED: PipelineStep[] = [
  'baseTx',
  'confirmations',
  'messageId',
  'signerQuorum',
  'hubSettlement',
  'returnMessage',
  'payoutTx',
];

/** The order's number on the portal, which names it in the portal's and the hub's events. */
function orderLabel(id: string): string {
  if (!id) return '';
  const live = /^live-(\d+)$/.exec(id);
  return `Bridge order ID: ${live ? live[1] : id}`;
}

/** Asks the connected wallet to show the token that the order bought (EIP-747). */
function WatchToken({token}: {token: {address: string; symbol: string}}) {
  const {isConnected} = useAccount();
  const {watchAssetAsync, isPending} = useWatchAsset();
  const [added, setAdded] = useState(false);
  if (!isConnected) return null;
  return (
    <button
      type='button'
      className={styles.ghost}
      disabled={isPending || added}
      onClick={() =>
        watchAssetAsync({
          type: 'ERC20',
          options: {address: token.address as `0x${string}`, symbol: token.symbol, decimals: 9},
        })
          .then((ok) => setAdded(ok))
          .catch(() => undefined)
      }
    >
      {added ? `${token.symbol} is in your wallet` : `Add ${token.symbol} to wallet`}
    </button>
  );
}

export function OrderStepper({
  order,
  onClose,
}: {
  order: MockOrderRecord;
  onClose: () => void;
}) {
  const elapsed = useElapsed(order.startedAt, order.finishedAt);
  const typical = `${Math.round(TYPICAL_ETA_SECONDS.min / 60)}–${Math.round(TYPICAL_ETA_SECONDS.max / 60)} min`;
  const done = order.finishedAt !== null;

  return (
    <section className={styles.panel} aria-live='polite' aria-label='Order progress'>
      <div className={styles.bar}>
        <span>{order.nonce ? `Order ${order.nonce}` : 'New order: confirm in your wallet'}</span>
        <span className={styles.value}>
          {elapsed}s · typical {typical}
          {done && (
            <button type='button' className={styles.close} onClick={onClose}>
              Close
            </button>
          )}
        </span>
      </div>
      <div className={styles.body}>
        <p className={styles.note}>
          {order.payLabel} → {order.receiveLabel}
          {order.status !== 'pending' && ` · ${order.status}`}
        </p>
        <ol className={styles.steps}>
          {ORDERED.map((step) => {
            const state = order.steps[step];
            if (state === 'skipped') return null;
            const detail = detailFor(order, step);
            const href = hrefFor(order, step);
            return (
              <li key={step} className={clsx(styles.step, styles[state])}>
                <StepMark state={state} />
                <span className={styles.stepLabel}>{LABELS[step]}</span>
                {detail &&
                  (href ? (
                    <a
                      className={styles.stepDetail}
                      href={href}
                      target='_blank'
                      rel='noreferrer'
                    >
                      {detail}
                    </a>
                  ) : (
                    <span className={styles.stepDetail}>{detail}</span>
                  ))}
              </li>
            );
          })}
        </ol>
        {!done && (
          <p className={styles.note}>
            Messages take a minute or two. You can leave this page — the order is saved and
            resumes when you return.
          </p>
        )}
        {!done && order.steps.payoutTx === 'active' && (
          <p className={styles.note}>
            Base recorded a credit. Any USDC the vault has not released yet stays claimable —
            use Collect from the vault. {orderLabel(order.supportId)}
          </p>
        )}
        {done && order.status === 'settled' && (
          <>
            <p className={styles.good}>Done. {orderLabel(order.supportId)}</p>
            {order.receiveToken && <WatchToken token={order.receiveToken} />}
          </>
        )}
        {done && order.status === 'refunded' && (
          <p className={styles.bad}>
            Refunded on the hub. Base credit released with nothing left to claim.{' '}
            {orderLabel(order.supportId)}
          </p>
        )}
      </div>
    </section>
  );
}

export function OrderHistoryList({
  orders,
  onSelect,
}: {
  orders: MockOrderRecord[];
  onSelect: (order: MockOrderRecord) => void;
}) {
  if (orders.length === 0) return null;
  return (
    <section className={styles.panel}>
      <div className={styles.bar}>
        <span>History</span>
        <span className={styles.value}>{orders.length}</span>
      </div>
      <div className={styles.body}>
        <ul className={styles.historyList}>
          {orders.slice(0, 8).map((order) => (
            <li key={order.nonce}>
              <button type='button' className={styles.historyItem} onClick={() => onSelect(order)}>
                <span>
                  #{order.nonce} · {order.status}
                </span>
                <span className={styles.stepDetail}>
                  {order.payLabel} → {order.receiveLabel}
                </span>
              </button>
            </li>
          ))}
        </ul>
      </div>
    </section>
  );
}
