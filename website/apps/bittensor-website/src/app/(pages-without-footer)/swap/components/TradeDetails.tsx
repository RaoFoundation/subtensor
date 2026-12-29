'use client';

import clsx from 'clsx';
import {DEFAULT_SLIPPAGE_BPS} from '../config';
import styles from '../page.module.css';
import {bridgeFee} from '../rails/orders';
import {formatUnits9, lessBps} from '../rails/units';
import {rateOf, type Trade} from '../trade';
import {Chevron} from './icons';

type Props = {
  trade: Trade;
  /** What the hub would deliver now, in its 9 decimals. */
  amountOut: bigint;
  open: boolean;
  onToggle: () => void;
  /** The least that the person accepts, as typed. Empty: the quote less the usual allowance. */
  minimumText: string;
  onMinimum: (text: string) => void;
  /** The typed minimum, read. `null` if the field is empty, or if it is not an amount. */
  minimum: bigint | null;
};

/**
 * One line with the price. Opened, it shows the least that the person accepts, the route
 * and the fee. A minimum above the price is how to see a refund.
 */
export function TradeDetails({
  trade,
  amountOut,
  open,
  onToggle,
  minimumText,
  onMinimum,
  minimum,
}: Props) {
  const usual = formatUnits9(lessBps(amountOut, DEFAULT_SLIPPAGE_BPS), trade.receiveDigits);
  const notAnAmount = minimumText.trim() !== '' && minimum === null;
  const aboveThePrice = minimum !== null && minimum > amountOut;

  return (
    <div className={styles.details}>
      <button type='button' className={styles.summary} onClick={onToggle} aria-expanded={open}>
        <span>
          1 {trade.payUnit} ≈ {formatUnits9(rateOf(trade, amountOut), 6)} {trade.receiveUnit}
        </span>
        <span className={styles.summaryMore}>
          Details
          <Chevron className={clsx(styles.chevron, open && styles.chevronUp)} />
        </span>
      </button>
      {open && (
        <>
          <dl className={styles.detailRows}>
            <div className={styles.detail}>
              <dt>
                <label htmlFor='swap-minimum'>Receive at least</label>
              </dt>
              <dd>
                <input
                  id='swap-minimum'
                  className={styles.minimum}
                  inputMode='decimal'
                  autoComplete='off'
                  placeholder={usual.replace(/,/g, '')}
                  value={minimumText}
                  onChange={(event) => onMinimum(event.target.value)}
                  aria-invalid={notAnAmount}
                />
                {trade.receiveUnit}
              </dd>
            </div>
            <div className={styles.detail}>
              <dt>Route</dt>
              <dd>{trade.route}</dd>
            </div>
            <div className={styles.detail}>
              <dt>Bridge fee</dt>
              <dd>{bridgeFee(trade.source, trade.target, trade.amountHub, amountOut)}</dd>
            </div>
          </dl>
          <p className={styles.line}>
            {aboveThePrice
              ? 'That is more than Bittensor would deliver now. It will undo the order and return exactly what you paid.'
              : 'If Bittensor cannot deliver this much, it undoes the order and returns exactly what you paid.'}
          </p>
        </>
      )}
    </div>
  );
}
