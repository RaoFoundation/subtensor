import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V605 Upgrade — Mining gamma burns and max subnet emission share cap',
  description:
    'Neuron registration burns and commitment burns now route through TAO -> alpha -> gamma burns on the deterministic mining service account without blocking on oracle or gamma flags, and root gains a water-filling per-subnet maximum emission share cap.',
  alternates: {canonical: '/releases/v605-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V605 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Mining gamma burns and max subnet emission share cap · Proposed
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Overview</h2>
          <p>
            V605 advances the runtime from spec 604 to spec 605 while keeping transaction version 3.
            It builds on the{' '}
            <a className={styles.inline_link} href='/releases/v604-upgrade'>
              V604 upgrade
            </a>{' '}
            with two changes: subnet neuron registration burns and commitment burns now account as
            TAO → alpha → gamma burns on a deterministic protocol mining service account, and root
            gains a per-subnet maximum emission share cap using water-filling redistribution.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Registration and commitment burns as mining gamma</h2>
          <p>
            Mining is a service miners pay for. In <code>pay_registration_with_result</code> (shared
            by neuron registration burns and commitment burns), the burned alpha share now calls{' '}
            <code>burn_subnet_alpha</code> (incrementing <code>AlphaAssets::AlphaBurned</code>{' '}
            instead of decrementing <code>SubnetAlphaOut</code>), matching{' '}
            <code>buy_and_burn_alpha</code>.
          </p>
          <p>
            Before the pool swap, the runtime snapshots <code>gamma_mark(netuid)</code>. When the
            TAO/USD oracle is fresh and the valued gamma is positive, it credits{' '}
            <code>GammaSpent</code> on the deterministic protocol mining service account (derived
            from <code>SubtensorPalletId</code> with sub-account tag <code>b&quot;mining&quot;</code>
            ) and emits <code>GammaMinted</code> and <code>GammaSpent</code> alongside existing{' '}
            <code>NeuronRegistered</code>, <code>CommitmentBurned</code>, and{' '}
            <code>RAORecycledForRegistration</code> events. Gamma valuation ignores{' '}
            <code>GammaEnabled</code>, <code>SubnetGammaEnabled</code>, and{' '}
            <code>MIN_GAMMA_AMOUNT</code>, and never blocks registration or commitments when the
            oracle is stale or unavailable or computed gamma is zero. Credited flow accounting and
            registration collateral handling are unchanged.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Per-subnet maximum emission share cap</h2>
          <p>
            V605 adds <code>SubtensorModule::MaxSubnetEmissionShare</code> (<code>u16</code> in
            basis points, defaulting to <code>10_000</code> = 100% = bit-for-bit no-op), settable
            only by root via <code>AdminUtils::sudo_set_max_subnet_emission_share</code> (
            <code>call_index 165</code>) for values in <code>1..=10_000</code>.
          </p>
          <p>
            When set below <code>10_000</code>, any positive-share enabled subnet exceeding{' '}
            <code>cap / 10_000</code> of total emission is clamped to the cap and excess share is
            redistributed proportionally among uncapped positive-share subnets via iterative
            water-filling until no subnet exceeds the cap, preserving total emission across both
            live coinbase emission and <code>get_all_emission_gate_info</code>. If{' '}
            <code>cap × positive_subnets &lt; 10_000</code>, total emission is distributed equally
            among positive-share enabled subnets without losing emission.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>What to do</h2>
          <p>
            Refresh runtime metadata and sign with runtime spec 605 and transaction version 3.
            Indexers tracking registration and commitment burns will now see burned alpha reflected
            in <code>AlphaAssets::AlphaBurned</code> and mining service credit in{' '}
            <code>GammaSpent</code> / <code>GammaMinted</code> / <code>GammaSpent</code> events
            alongside existing registration and commitment events.
          </p>
          <p>
            The paired Python SDK release is <code>bittensor</code> <code>11.3.20</code> with{' '}
            <code>bittensor-core</code> <code>0.1.27</code>, adding generated bindings for{' '}
            <code>AdminUtils.sudo_set_max_subnet_emission_share</code> (<code>call_index 165</code>)
            and <code>SubtensorModule.MaxSubnetEmissionShare</code>.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
