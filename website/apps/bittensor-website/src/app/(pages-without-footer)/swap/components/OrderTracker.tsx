'use client';

import clsx from 'clsx';
import styles from '../page.module.css';
import {useElapsed, type OrderProgress} from '../rails/hooks';
import {formatUnits9} from '../rails/units';
import {StepMark, type StepState} from './icons';

type Props = {
  progress: OrderProgress;
  onClose: () => void;
  /** The token that the order bought, if the wallet can be asked to show it. */
  watch: {symbol: string; run: () => void} | null;
};

/** Where one order is on its way: from the wallet to Bittensor, and back. */
export function OrderTracker({progress, onClose, watch}: Props) {
  const elapsed = useElapsed(progress.startedAt, progress.finishedAt);
  const {status, answer, stays} = progress;
  const hubDone = status !== 'pending';
  const refused = status === 'refunded' || status === 'rejected' || status === 'skipped';
  const paid = answer !== null;

  const hubLabel = (() => {
    switch (status) {
      case 'pending':
        return 'Bittensor settles the order';
      case 'settled':
        return 'Settled on Bittensor';
      case 'refunded':
        return 'Bittensor could not settle it: a refund is on its way';
      case 'rejected':
      case 'skipped':
        return 'Bittensor did not take the order';
      default: {
        const unknown: never = status;
        return unknown;
      }
    }
  })();

  const steps: {label: string; state: StepState; detail?: string}[] = [
    {label: 'Sent from your wallet', state: 'done'},
    {
      label: hubLabel,
      state: !hubDone ? 'active' : refused ? 'failed' : 'done',
      detail:
        status === 'settled' && progress.amountOut !== null && stays
          ? `${formatUnits9(progress.amountOut, 2)} ${stays}`
          : undefined,
    },
  ];
  if (!stays || status === 'refunded') {
    steps.push({
      label: answer?.frozen
        ? 'Frozen on Base: an AML oracle lists the recipient'
        : answer?.refund
          ? 'Refunded to your wallet'
          : paid
            ? 'Paid to your wallet'
            : status === 'refunded'
              ? 'The refund arrives'
              : 'The payment arrives',
      state: answer?.frozen ? 'failed' : paid ? 'done' : hubDone ? 'active' : 'waiting',
      detail: answer?.frozen
        ? 'nothing was paid; only the owner can release it'
        : answer?.refund
          ? 'exactly what you paid'
          : undefined,
    });
  }

  return (
    <section className={styles.tracker} aria-live='polite'>
      <div className={styles.trackerHead}>
        <span>Order {String(progress.sent.nonce)}</span>
        <span className={styles.trackerTime}>
          {elapsed}s
          {progress.finishedAt !== null && (
            <button type='button' className={styles.link} onClick={onClose}>
              Close
            </button>
          )}
        </span>
      </div>
      <ol className={styles.steps}>
        {steps.map((step) => (
          <li key={step.label} className={clsx(styles.step, styles[step.state])}>
            <StepMark state={step.state} className={styles.glyph} />
            <span className={styles.stepLabel}>{step.label}</span>
            {step.detail && <span className={styles.stepDetail}>{step.detail}</span>}
          </li>
        ))}
      </ol>
      {progress.finishedAt === null && (
        <p className={styles.line}>
          Messages between the chains take a minute or two. You can leave this page: the order
          completes on its own.
        </p>
      )}
      {watch && paid && !answer.refund && !answer.frozen && (
        <button type='button' className={styles.link} onClick={watch.run}>
          Show {watch.symbol} in your wallet
        </button>
      )}
    </section>
  );
}
