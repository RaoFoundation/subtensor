import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V505 Upgrade: Lending Updates',
  description: 'Runtime 505 updates Lending short limits, pricing, and scheduling.',
  alternates: {canonical: '/releases/v505-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V505 Upgrade</h1>
        </section>

        <section className={styles.section} id='lending'>
          <h2 className={styles.subtitle}>Lending updates</h2>
          <ul className={styles.list}>
            <li>
              A subnet's short limit counts both TAO lifted and sale proceeds. Closing a short frees
              room for new positions in the next block.
            </li>
            <li>The slow price used to calculate short cover has a 25-block half-life.</li>
            <li>
              Lending scheduling uses the previous block hash to choose positions' processing
              blocks.
            </li>
          </ul>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v503-upgrade/lending'>
              Lending guide
            </Link>{' '}
            for the position types and their settings.
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Compatibility</h2>
          <p>
            Classical coldkeys can own post-quantum hotkeys. The runtime <code>spec_version</code>{' '}
            is <strong>505</strong> and <code>transaction_version</code> stays at <strong>3</strong>
            . Refresh runtime metadata and rebuild pending signing payloads after activation.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
