import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V609 Upgrade',
  description: 'Runtime version 609 upgrade: gamma revenue accounting, subnet-creation gamma burns, mining gamma burns, and max subnet emission share cap.',
  alternates: {canonical: '/releases/v609-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V609 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V609 raises <code>spec_version</code> from <strong>608</strong> to <strong>609</strong>{' '}
            while keeping <code>transaction_version</code> at <strong>3</strong>. It restores the
            release 605 changes on top of 608 (mining gamma burns for neuron registrations and
            commitments, plus the root-only <code>MaxSubnetEmissionShare</code> cap), counts subnet
            creation as a gamma burn credited to the new subnet (excluded from credited flow), and
            adds on-chain global, per-subnet, and trailing 365-day gamma revenue accumulators
            exposed via <code>GammaRuntimeApi</code> v4.
          </p>
          <p>
            After activation, refresh runtime metadata. If you prepared a transaction for an earlier
            spec version, rebuild the signing payload and sign it again before submitting it.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
