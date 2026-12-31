import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V608 Upgrade',
  description: 'Runtime version 608 upgrade and signing guidance.',
  alternates: {canonical: '/releases/v608-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V608 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V608 raises <code>spec_version</code> to <strong>608</strong> while keeping{' '}
            <code>transaction_version</code> at <strong>3</strong>, with no new calls, storage
            migrations, or metadata layout changes. Wasm contract upload and instantiation are
            restricted to root across extrinsics and <code>ContractsApi</code> RPCs.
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
