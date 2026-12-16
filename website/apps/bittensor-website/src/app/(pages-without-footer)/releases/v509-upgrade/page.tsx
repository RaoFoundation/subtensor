import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V509 Upgrade',
  description:
    'Runtime version 509 and Python SDK 11.3.15 / bittensor-core 0.1.22: carries the V508 runtime forward with refreshed metadata and regenerated SDK catalogs.',
  alternates: {canonical: '/releases/v509-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V509 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V509 raises <code>spec_version</code> from <strong>508</strong> to <strong>509</strong>.
            The <code>transaction_version</code> stays at <strong>3</strong>.
          </p>
          <p>
            After activation, refresh runtime metadata. If you prepared a transaction for an earlier
            spec version, rebuild the signing payload and sign it again before submitting it.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v508-upgrade'>
              V508 release notes
            </Link>{' '}
            for the prior release.
          </p>
        </section>

        <section className={styles.section} id='sdk'>
          <h2 className={styles.subtitle}>SDK</h2>
          <p>
            Python SDK <strong>11.3.15</strong> and bittensor-core <strong>0.1.22</strong> are the
            paired releases for runtime 509. The TypeScript SDK intent and policy catalogs are
            regenerated from the Rust core so <code>open_short_with_root_stake</code> is a typed
            intent.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
