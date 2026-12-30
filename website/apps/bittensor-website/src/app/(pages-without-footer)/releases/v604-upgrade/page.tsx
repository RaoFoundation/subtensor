import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V604 Upgrade',
  description:
    'Runtime spec 604: coldkey swap destination consent, protocol account safeguards, and lending and staking maintenance.',
  alternates: {canonical: '/releases/v604-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V604 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V604 raises <code>spec_version</code> from <strong>603</strong> to <strong>604</strong>.
            The <code>transaction_version</code> stays at <strong>3</strong>.
          </p>
          <p>
            After activation, refresh runtime metadata. If you prepared a transaction for an earlier
            spec version, rebuild the signing payload and sign it again before submitting it.
          </p>
        </section>

        <section className={styles.section} id='coldkey-swaps'>
          <h2 className={styles.subtitle}>Coldkey swaps and account safeguards</h2>
          <p>
            Direct <code>swap_coldkey</code> into an already-existing account now requires one-shot
            consent from the destination via <code>SubtensorModule::allow_coldkey_swap_from</code>{' '}
            (call index 201), which is cleared when the swap commits. Fresh unused destinations,
            sponsor-registered blank hashed accounts, fresh pure-proxy migrations, and destinations
            controlled by the signing coldkey via an immediate <code>Any</code> proxy remain
            single-call.
          </p>
          <p>
            Protocol accounts are rejected as coldkey-swap, stake-transfer, and hotkey targets, non-
            <code>Any</code> proxies can no longer call <code>create_pure</code> or{' '}
            <code>create_safe_pure</code>, and coldkey swaps preserve exact share-pool balances
            without rounding loss.
          </p>
        </section>

        <section className={styles.section} id='maintenance'>
          <h2 className={styles.subtitle}>Lending, hotkey swaps, and staking maintenance</h2>
          <p>
            Buying-long defaults restore pool alpha before any refused-return fallback sale, and the
            lending slow cover price remains exact on flat pools.
          </p>
          <p>
            Hotkey swaps retain ownership whenever stake or locks remain on the prior hotkey and
            merge delegate take via the lower rate when moving third-party delegators. Crowdloans
            allow existing contributors to top up at the contributor cap. External unsigned{' '}
            <code>Drand::write_pulse</code> submissions are rejected at transaction validation.
          </p>
          <p>
            EVM execution fixes EIP-1153 transient storage subcall reverts and EIP-7702 delegated
            EOA handling, view precompiles meter variable storage reads, and node RPC restricts{' '}
            <code>state_getKeys</code> and <code>childstate_getKeys</code> to unsafe mode and caps{' '}
            <code>state_queryStorageAt</code>, read proofs, and storage subscriptions at 1,000 keys.
          </p>
          <p>
            Python SDK <code>11.3.19</code> and <code>bittensor-core 0.1.26</code> pair with spec
            604, update generated bindings, and chunk <code>state_queryStorageAt</code> batch reads
            at 1,000 keys pinned to one block hash (upgrade SDK clients that query more than 1,000
            keys in one batch).
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
