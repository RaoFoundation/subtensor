'use client';

import {useState} from 'react';
import type {RailsConfig} from '../config';
import type {CapsSnapshot} from '../rails/caps';
import styles from '../page.module.css';

const short = (address: string) => `${address.slice(0, 6)}…${address.slice(-4)}`;

function ExplorerLink({
  explorer,
  address,
  label,
}: {
  explorer: string | null;
  address: string;
  label: string;
}) {
  if (!explorer) {
    return (
      <span title={address}>
        {label}: {short(address)}
      </span>
    );
  }
  return (
    <a
      className={styles.link}
      href={`${explorer}/address/${address}`}
      target='_blank'
      rel='noreferrer'
      title={address}
    >
      {label}: {short(address)}
    </a>
  );
}

export function TrustPanel({config, caps}: {config: RailsConfig; caps: CapsSnapshot | null}) {
  const [open, setOpen] = useState(false);
  const contracts = config.contracts;
  const trust = config.trust;
  if (!contracts) return null;

  return (
    <section className={styles.panel}>
      <button type='button' className={styles.trustToggle} onClick={() => setOpen((v) => !v)}>
        <span className={styles.bar}>
          <span>Trust &amp; safety</span>
          <span className={styles.value}>{open ? 'Hide' : 'Show'}</span>
        </span>
      </button>
      {open && (
        <div className={styles.body}>
          <p className={styles.note}>
            Unofficial TEST deployment. Contracts are verified on Basescan where published.
            This bridge has <strong>not been audited</strong>. Caps are deliberately small.
          </p>
          <div className={styles.trustList}>
            <ExplorerLink explorer={config.spoke.explorer} address={contracts.portal} label='Portal' />
            <ExplorerLink explorer={config.spoke.explorer} address={contracts.vault} label='Vault' />
            <ExplorerLink explorer={config.spoke.explorer} address={contracts.stable} label='USDC' />
            {trust && (
              <>
                <ExplorerLink explorer={config.spoke.explorer} address={trust.mailbox} label='Mailbox' />
                <ExplorerLink
                  explorer={config.spoke.explorer}
                  address={trust.adminSafe}
                  label='Admin Safe'
                />
                <ExplorerLink
                  explorer={config.spoke.explorer}
                  address={trust.timelock}
                  label='Timelock (48h)'
                />
              </>
            )}
          </div>
          <p className={styles.row}>
            <span className={styles.label}>Signers</span>
            <span className={styles.value}>
              {config.signers.threshold} of {config.signers.count}
            </span>
          </p>
          <p className={styles.row}>
            <span className={styles.label}>Audit</span>
            <span className={styles.value}>Not audited</span>
          </p>
          {caps && (
            <>
              <p className={styles.row}>
                <span className={styles.label}>Escrow</span>
                <span className={styles.value}>
                  ${caps.escrowUsedUsd.toFixed(0)} / ${caps.escrowCapUsd}
                </span>
              </p>
              <p className={styles.row}>
                <span className={styles.label}>This hour</span>
                <span className={styles.value}>
                  {caps.hourlyUsedUsd === null
                    ? `$${caps.hourlyCapUsd} max`
                    : `$${caps.hourlyUsedUsd.toFixed(0)} / $${caps.hourlyCapUsd}`}
                </span>
              </p>
              <p className={styles.row}>
                <span className={styles.label}>Per order</span>
                <span className={styles.value}>${caps.messageCapUsd}</span>
              </p>
              <p className={styles.row}>
                <span className={styles.label}>Paused</span>
                <span className={styles.value}>{caps.paused ? 'Yes' : 'No'}</span>
              </p>
            </>
          )}
          <p className={styles.note}>
            Admin changes go through the Safe, then a 48-hour timelock. A guardian can pause.
            Each order carries a ~30-minute deadline the hub checks when it processes the
            message. A refund still needs signer quorum and delivery back to Base — it is not
            an automatic timeout if the message path is stuck.
          </p>
        </div>
      )}
    </section>
  );
}

export function CapsMeter({caps}: {caps: CapsSnapshot | null}) {
  if (!caps) return null;
  const escrowPct = Math.min(100, (caps.escrowUsedUsd / Math.max(1, caps.escrowCapUsd)) * 100);
  const hourPct =
    caps.hourlyUsedUsd === null
      ? null
      : Math.min(100, (caps.hourlyUsedUsd / Math.max(1, caps.hourlyCapUsd)) * 100);
  const usd = (value: number) => `$${Math.round(value).toLocaleString('en-US')}`;
  return (
    <div className={styles.capsMeter} aria-label='Bridge limits'>
      <div className={styles.capTitle}>Bridge limits, for everyone together</div>
      <div className={styles.capRow} title='All the money the bridge holds now, and the most it may hold'>
        <span>Held</span>
        <span className={styles.capTrack}>
          <span className={styles.capFill} style={{width: `${escrowPct}%`}} />
        </span>
        <span>
          {usd(caps.escrowUsedUsd)} of {usd(caps.escrowCapUsd)}
        </span>
      </div>
      <div className={styles.capRow} title='The most that all orders together may move in one hour'>
        <span>Per hour</span>
        {hourPct === null || caps.hourlyUsedUsd === null ? (
          <span className={styles.capWide}>up to {usd(caps.hourlyCapUsd)}</span>
        ) : (
          <>
            <span className={styles.capTrack}>
              <span className={styles.capFill} style={{width: `${hourPct}%`}} />
            </span>
            <span>
              {usd(caps.hourlyUsedUsd)} of {usd(caps.hourlyCapUsd)}
            </span>
          </>
        )}
      </div>
      <div className={styles.capRow} title='The most that one order may move'>
        <span>Per order</span>
        <span className={styles.capWide}>up to {usd(caps.messageCapUsd)}</span>
      </div>
    </div>
  );
}
