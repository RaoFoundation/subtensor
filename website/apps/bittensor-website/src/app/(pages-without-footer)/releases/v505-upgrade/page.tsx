import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V505 Upgrade',
  description: 'Runtime 505 brings Lending, proxied MEV Shield, and sponsored proxy fees.',
  alternates: {canonical: '/releases/v505-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V505 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime and signing</h2>
          <p>
            The runtime <code>spec_version</code> is <strong>505</strong>. The{' '}
            <code>transaction_version</code> stays at <strong>3</strong>. Refresh runtime metadata
            and rebuild pending signing payloads after activation.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v503-upgrade/lending'>
              Lending guide
            </Link>{' '}
            for shorts, longs, and buying longs. Each position type starts disabled until root
            enables it.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
