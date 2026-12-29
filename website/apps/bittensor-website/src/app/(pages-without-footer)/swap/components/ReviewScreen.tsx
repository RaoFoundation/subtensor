'use client';

import {ORDER_TTL_SECONDS, TYPICAL_ETA_SECONDS, type RailsConfig} from '../config';
import {formatUnits9} from '../rails/units';
import styles from '../page.module.css';

export type ReviewData = {
  payLabel: string;
  receiveAbout: string;
  receiveMin: string;
  rate: string;
  priceImpact: string | null;
  gasEstimate: string;
  eta: string;
  quoteAgeSeconds: number;
  /** Exact destination that will be encoded in the signed order. */
  recipient: string;
  /** Short label for the destination kind, e.g. "Bittensor account" or "Your wallet". */
  recipientKind: string;
  route: string;
  /** What the hub keeps of the order. `receiveAbout` is net of it. */
  bridgeFee: string;
  contracts: {portal: string; vault: string};
};

export function buildReview(args: {
  payAmount: string;
  payUnit: string;
  receiveOut: bigint;
  receiveMin: bigint;
  receiveUnit: string;
  receiveDigits: number;
  route: string;
  bridgeFee: string;
  recipient: string;
  recipientKind: string;
  quoteAgeSeconds: number;
  config: RailsConfig;
}): ReviewData {
  const receiveAbout = formatUnits9(args.receiveOut, args.receiveDigits);
  const receiveMin = formatUnits9(args.receiveMin, args.receiveDigits);
  return {
    payLabel: `${args.payAmount} ${args.payUnit}`,
    receiveAbout: `${receiveAbout} ${args.receiveUnit}`,
    receiveMin: `${receiveMin} ${args.receiveUnit}`,
    rate: `1 ${args.payUnit} → ~${receiveAbout} ${args.receiveUnit} (for this size)`,
    priceImpact: null,
    gasEstimate: 'About $0.01–$0.05 of ETH on Base (you pay)',
    eta: `About ${Math.round(TYPICAL_ETA_SECONDS.min / 60)}–${Math.round(TYPICAL_ETA_SECONDS.max / 60)} minutes through ${args.config.signers.threshold}-of-${args.config.signers.count} signers`,
    quoteAgeSeconds: args.quoteAgeSeconds,
    recipient: args.recipient,
    recipientKind: args.recipientKind,
    route: args.route,
    bridgeFee: args.bridgeFee,
    contracts: {
      portal: args.config.contracts?.portal ?? '—',
      vault: args.config.contracts?.vault ?? '—',
    },
  };
}

function formatRecipient(value: string): string {
  if (value.length <= 20) return value;
  // SS58 starts with a digit; keep more of the start for recognition.
  if (/^[1-9A-HJ-NP-Za-km-z]{40,}$/.test(value)) {
    return `${value.slice(0, 10)}…${value.slice(-8)}`;
  }
  return `${value.slice(0, 8)}…${value.slice(-6)}`;
}

export function ReviewScreen({
  review,
  onBack,
  onConfirm,
  busy,
}: {
  review: ReviewData;
  onBack: () => void;
  onConfirm: () => void;
  busy: string | null;
}) {
  const stale = review.quoteAgeSeconds > 20;
  return (
    <section className={styles.panel} aria-label='Review order'>
      <div className={styles.bar}>
        <span>Review</span>
        <span className={styles.value}>Before you sign</span>
      </div>
      <div className={styles.body}>
        <p className={styles.row}>
          <span className={styles.label}>You pay</span>
          <span className={styles.value}>{review.payLabel}</span>
        </p>
        <p className={styles.row}>
          <span className={styles.label}>You receive</span>
          <span className={styles.value}>about {review.receiveAbout}</span>
        </p>
        <p className={styles.row}>
          <span className={styles.label}>Minimum</span>
          <span className={styles.value}>{review.receiveMin}</span>
        </p>
        <p className={styles.row}>
          <span className={styles.label}>ETA</span>
          <span className={styles.value}>{review.eta}</span>
        </p>
        <p className={styles.row}>
          <span className={styles.label}>Network gas</span>
          <span className={styles.value}>{review.gasEstimate}</span>
        </p>
        <p className={styles.row}>
          <span className={styles.label}>Bridge fee</span>
          <span className={styles.value}>{review.bridgeFee}</span>
        </p>
        <p className={styles.row}>
          <span className={styles.label}>Route</span>
          <span className={styles.value}>{review.route}</span>
        </p>
        <p className={styles.row}>
          <span className={styles.label}>{review.recipientKind}</span>
          <span className={styles.value} title={review.recipient}>
            {formatRecipient(review.recipient)}
          </span>
        </p>
        <p className={styles.note}>
          Full destination:{' '}
          <code className={styles.fullAddress}>{review.recipient}</code>
        </p>
        <p className={styles.row}>
          <span className={styles.label}>Quote</span>
          <span className={styles.value}>
            {stale ? 'Stale — go back and refresh' : `Updated ${review.quoteAgeSeconds}s ago`}
          </span>
        </p>
        <p className={styles.note}>
          If the hub settles past your minimum, it undoes the trade and returns what you paid —
          once that refund message is signed and delivered back to Base. The order carries a{' '}
          {Math.round(ORDER_TTL_SECONDS / 60)}-minute deadline the hub checks when it processes
          the message; a refund still needs the message path and Base delivery. It is not an
          automatic timeout on this page.
        </p>
        <div className={styles.reviewActions}>
          <button type='button' className={styles.ghost} onClick={onBack} disabled={busy !== null}>
            Back
          </button>
          <button
            type='button'
            className={styles.primary}
            onClick={onConfirm}
            disabled={busy !== null || stale}
          >
            {busy ?? 'Confirm and sign'}
          </button>
        </div>
      </div>
    </section>
  );
}
