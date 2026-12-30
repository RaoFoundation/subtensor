import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V606 Upgrade',
  description: 'Runtime version 606 maintenance upgrade and signing guidance.',
  alternates: {canonical: '/releases/v606-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V606 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V606 raises <code>spec_version</code> from <strong>604</strong> to <strong>606</strong>{' '}
            (from <strong>605</strong> to <strong>606</strong> on devnet). The{' '}
            <code>transaction_version</code> stays at <strong>3</strong>. Proof-based post-quantum
            account migrations are disabled in this release; signed key bindings, already-bound
            accounts, and governance recovery continue working unchanged, and no new calls or
            storage migrations are added.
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
