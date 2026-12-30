import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V607 Upgrade',
  description: 'Runtime version 607 maintenance upgrade and signing guidance.',
  alternates: {canonical: '/releases/v607-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V607 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V607 raises <code>spec_version</code> to <strong>607</strong> while keeping{' '}
            <code>transaction_version</code> at <strong>3</strong>. Proof-based post-quantum account
            migrations remain turned off, and a one-shot runtime migration clears the six invalid
            proof-based post-quantum bindings created at blocks 9,832,964 through 9,833,874 so those
            accounts regain classical signing access. Signed key bindings, legitimate post-quantum
            accounts, and governance recovery continue working unchanged, with no new calls or
            storage layout changes.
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
